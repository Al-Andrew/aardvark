//! Ordinary native ABI plugin for ZIP, TAR, TAR.GZ, and 7z archives.
//!
//! Archive paths are untrusted. Extraction rejects absolute/traversing names,
//! links, pre-existing symlink ancestors, and configured resource excesses.

use std::{
    error::Error,
    ffi::{OsStr, OsString},
    fmt,
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Component, Path, PathBuf},
    sync::OnceLock,
};

use aardvark_plugin_api::{HostApi, OperationKind, PluginApi, ProgressUnit, Status, capability};
use aardvark_plugin_sdk::{
    AbiAdapter, CancellationToken, Plugin, PluginError, Reporter, Request, wire,
};
use cap_primitives::fs::FollowSymlinks;
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions},
};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use sevenz_rust2::{Archive as SevenArchive, ArchiveEntry as SevenEntry, ArchiveWriter};
use tar::{Archive as TarArchive, Builder as TarBuilder, EntryType, Header};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

pub const PLUGIN_ID: &str = "org.aardvark.archive";
pub const CAPABILITIES: u64 = capability::LOCATION_BROWSE
    | capability::ARCHIVE_BROWSE
    | capability::ARCHIVE_EXTRACT
    | capability::ARCHIVE_CREATE;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArchiveFormat {
    Zip,
    Tar,
    TarGz,
    SevenZip,
}

impl ArchiveFormat {
    pub fn from_path(path: &Path) -> Result<Self, ArchiveError> {
        let name = path
            .file_name()
            .and_then(OsStr::to_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
            Ok(Self::TarGz)
        } else if name.ends_with(".tar") {
            Ok(Self::Tar)
        } else if name.ends_with(".zip") {
            Ok(Self::Zip)
        } else if name.ends_with(".7z") {
            Ok(Self::SevenZip)
        } else {
            Err(ArchiveError::UnsupportedFormat)
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ResourceLimits {
    pub max_entries: u64,
    pub max_entry_bytes: u64,
    pub max_total_bytes: u64,
    pub max_path_depth: usize,
    pub max_compression_ratio: u64,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            max_entries: 100_000,
            max_entry_bytes: 4 * 1024 * 1024 * 1024,
            max_total_bytes: 16 * 1024 * 1024 * 1024,
            max_path_depth: 128,
            max_compression_ratio: 10_000,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryKind {
    File,
    Directory,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArchiveEntry {
    pub path: PathBuf,
    pub kind: EntryKind,
    pub size: u64,
}

#[derive(Debug)]
pub enum ArchiveError {
    UnsupportedFormat,
    UnsafePath(String),
    LinkNotAllowed(String),
    ResourceLimit(&'static str),
    Cancelled,
    Corrupt(String),
    Io(io::Error),
}

impl ArchiveError {
    fn status(&self) -> Status {
        match self {
            Self::UnsupportedFormat => Status::UNSUPPORTED,
            Self::UnsafePath(_) | Self::LinkNotAllowed(_) => Status::CORRUPT_DATA,
            Self::ResourceLimit(_) => Status::RESOURCE_LIMIT,
            Self::Cancelled => Status::CANCELLED,
            Self::Corrupt(_) => Status::CORRUPT_DATA,
            Self::Io(_) => Status::IO,
        }
    }
}

impl fmt::Display for ArchiveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedFormat => formatter.write_str("unsupported archive format"),
            Self::UnsafePath(path) => write!(formatter, "unsafe archive path {path:?}"),
            Self::LinkNotAllowed(path) => {
                write!(formatter, "archive links are not extracted: {path:?}")
            }
            Self::ResourceLimit(limit) => write!(formatter, "archive exceeds {limit}"),
            Self::Cancelled => formatter.write_str("archive operation was cancelled"),
            Self::Corrupt(message) => write!(formatter, "corrupt archive: {message}"),
            Self::Io(source) => write!(formatter, "archive I/O: {source}"),
        }
    }
}

impl Error for ArchiveError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(source) => Some(source),
            _ => None,
        }
    }
}

impl From<io::Error> for ArchiveError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

#[derive(Clone, Debug)]
pub struct ArchiveService {
    limits: ResourceLimits,
}

impl Default for ArchiveService {
    fn default() -> Self {
        Self::new(ResourceLimits::default())
    }
}

impl ArchiveService {
    pub const fn new(limits: ResourceLimits) -> Self {
        Self { limits }
    }

    pub fn browse(
        &self,
        archive: &Path,
        cancellation: &CancellationToken,
    ) -> Result<Vec<ArchiveEntry>, ArchiveError> {
        cancellation_check(cancellation)?;
        match ArchiveFormat::from_path(archive)? {
            ArchiveFormat::Zip => self.browse_zip(archive, cancellation),
            ArchiveFormat::Tar => {
                let file = File::open(archive)?;
                self.browse_tar(TarArchive::new(BufReader::new(file)), cancellation)
            }
            ArchiveFormat::TarGz => {
                let file = File::open(archive)?;
                let compressed = file.metadata()?.len();
                let entries = self.browse_tar(
                    TarArchive::new(GzDecoder::new(BufReader::new(file))),
                    cancellation,
                )?;
                self.check_aggregate_ratio(&entries, compressed)?;
                Ok(entries)
            }
            ArchiveFormat::SevenZip => self.browse_7z(archive, cancellation),
        }
    }

    pub fn extract(
        &self,
        archive: &Path,
        destination: &Path,
        cancellation: &CancellationToken,
        reporter: &Reporter,
    ) -> Result<(), ArchiveError> {
        cancellation_check(cancellation)?;
        let destination_root = ExtractionRoot::open_or_create(destination)?;
        match ArchiveFormat::from_path(archive)? {
            ArchiveFormat::Zip => {
                self.extract_zip(archive, &destination_root, cancellation, reporter)
            }
            ArchiveFormat::Tar => {
                let file = File::open(archive)?;
                self.extract_tar(
                    TarArchive::new(BufReader::new(file)),
                    &destination_root,
                    cancellation,
                    reporter,
                )
            }
            ArchiveFormat::TarGz => {
                self.browse(archive, cancellation)?;
                let file = File::open(archive)?;
                self.extract_tar(
                    TarArchive::new(GzDecoder::new(BufReader::new(file))),
                    &destination_root,
                    cancellation,
                    reporter,
                )
            }
            ArchiveFormat::SevenZip => {
                self.extract_7z(archive, &destination_root, cancellation, reporter)
            }
        }
    }

    pub fn create(
        &self,
        source: &Path,
        archive: &Path,
        cancellation: &CancellationToken,
        reporter: &Reporter,
    ) -> Result<(), ArchiveError> {
        cancellation_check(cancellation)?;
        let source = Dir::open_ambient_dir(source, ambient_authority())?;
        if !source.dir_metadata()?.is_dir() {
            return Err(ArchiveError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "archive source must be a directory",
            )));
        }
        let entries = self.collect_source(&source, cancellation)?;
        if let Some(parent) = archive.parent() {
            fs::create_dir_all(parent)?;
        }
        let temporary = TemporaryArchive::new(archive)?;
        let result = match ArchiveFormat::from_path(archive)? {
            ArchiveFormat::Zip => {
                self.create_zip(temporary.file()?, &entries, cancellation, reporter)
            }
            ArchiveFormat::Tar => {
                let file = temporary.file()?;
                let mut writer = self.create_tar(
                    TarBuilder::new(BufWriter::new(file)),
                    &entries,
                    cancellation,
                    reporter,
                )?;
                writer.flush()?;
                Ok(())
            }
            ArchiveFormat::TarGz => {
                let file = temporary.file()?;
                let encoder = GzEncoder::new(BufWriter::new(file), Compression::default());
                let encoder =
                    self.create_tar(TarBuilder::new(encoder), &entries, cancellation, reporter)?;
                let mut writer = encoder.finish()?;
                writer.flush()?;
                Ok(())
            }
            ArchiveFormat::SevenZip => {
                self.create_7z(temporary.file()?, &entries, cancellation, reporter)
            }
        };
        if let Err(error) = result {
            if cancellation.is_cancelled() {
                return Err(ArchiveError::Cancelled);
            }
            return Err(error);
        }
        cancellation_check(cancellation)?;
        if archive.exists() {
            return Err(ArchiveError::Io(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "archive destination already exists",
            )));
        }
        temporary.persist(archive)?;
        Ok(())
    }

    fn browse_zip(
        &self,
        archive: &Path,
        cancellation: &CancellationToken,
    ) -> Result<Vec<ArchiveEntry>, ArchiveError> {
        let file = File::open(archive)?;
        let mut zip =
            ZipArchive::new(BufReader::new(file)).map_err(|error| corrupt(error.to_string()))?;
        let entry_count = zip.len();
        self.check_count(entry_count as u64)?;
        let mut entries = Vec::with_capacity(zip.len());
        let mut total = 0;
        for index in 0..zip.len() {
            cancellation_check(cancellation)?;
            let file = zip
                .by_index(index)
                .map_err(|error| corrupt(error.to_string()))?;
            let path = validated_path(file.name(), self.limits.max_path_depth)?;
            if is_zip_symlink(file.unix_mode()) {
                return Err(ArchiveError::LinkNotAllowed(file.name().into()));
            }
            self.account(file.size(), &mut total)?;
            self.check_ratio(file.size(), file.compressed_size())?;
            entries.push(ArchiveEntry {
                path,
                kind: if file.is_dir() {
                    EntryKind::Directory
                } else {
                    EntryKind::File
                },
                size: file.size(),
            });
        }
        Ok(entries)
    }

    fn browse_tar<R: Read>(
        &self,
        mut tar: TarArchive<R>,
        cancellation: &CancellationToken,
    ) -> Result<Vec<ArchiveEntry>, ArchiveError> {
        let mut entries = Vec::new();
        let mut total = 0;
        for entry in tar.entries().map_err(|error| corrupt(error.to_string()))? {
            cancellation_check(cancellation)?;
            self.check_count(entries.len() as u64 + 1)?;
            let entry = entry.map_err(|error| corrupt(error.to_string()))?;
            let path = entry
                .path()
                .map_err(|error| corrupt(error.to_string()))?
                .into_owned();
            let path = validated_native_path(&path, self.limits.max_path_depth)?;
            let kind = tar_kind(entry.header().entry_type(), &path)?;
            let size = entry.size();
            self.account(size, &mut total)?;
            entries.push(ArchiveEntry { path, kind, size });
        }
        Ok(entries)
    }

    fn browse_7z(
        &self,
        archive: &Path,
        cancellation: &CancellationToken,
    ) -> Result<Vec<ArchiveEntry>, ArchiveError> {
        let seven = SevenArchive::open(archive).map_err(|error| corrupt(error.to_string()))?;
        self.check_count(seven.files.len() as u64)?;
        let mut total = 0;
        let mut entries = Vec::with_capacity(seven.files.len());
        for file in seven.files {
            cancellation_check(cancellation)?;
            let path = validated_path(&file.name, self.limits.max_path_depth)?;
            self.account(file.size, &mut total)?;
            self.check_ratio(file.size, file.compressed_size)?;
            entries.push(ArchiveEntry {
                path,
                kind: if file.is_directory {
                    EntryKind::Directory
                } else {
                    EntryKind::File
                },
                size: file.size,
            });
        }
        Ok(entries)
    }

    fn extract_zip(
        &self,
        archive: &Path,
        destination: &ExtractionRoot,
        cancellation: &CancellationToken,
        reporter: &Reporter,
    ) -> Result<(), ArchiveError> {
        let file = File::open(archive)?;
        let mut zip =
            ZipArchive::new(BufReader::new(file)).map_err(|error| corrupt(error.to_string()))?;
        let entry_count = zip.len();
        self.check_count(entry_count as u64)?;
        let mut total = 0;
        for index in 0..zip.len() {
            cancellation_check(cancellation)?;
            let mut entry = zip
                .by_index(index)
                .map_err(|error| corrupt(error.to_string()))?;
            let relative = validated_path(entry.name(), self.limits.max_path_depth)?;
            if is_zip_symlink(entry.unix_mode()) {
                return Err(ArchiveError::LinkNotAllowed(entry.name().into()));
            }
            let entry_size = entry.size();
            self.account(entry_size, &mut total)?;
            self.check_ratio(entry_size, entry.compressed_size())?;
            if entry.is_dir() {
                destination.create_directory(&relative)?;
            } else {
                let mut writer = BufWriter::new(destination.create_file(&relative)?);
                let mut extracted_total = 0;
                copy_bounded(
                    &mut entry,
                    &mut writer,
                    entry_size,
                    &mut extracted_total,
                    self.limits,
                    cancellation,
                )?;
                writer.flush()?;
            }
            reporter.progress(
                index as u64 + 1,
                Some(entry_count as u64),
                ProgressUnit::ENTRIES,
            );
        }
        Ok(())
    }

    fn extract_tar<R: Read>(
        &self,
        mut tar: TarArchive<R>,
        destination: &ExtractionRoot,
        cancellation: &CancellationToken,
        reporter: &Reporter,
    ) -> Result<(), ArchiveError> {
        let mut count = 0;
        let mut total = 0;
        for entry in tar.entries().map_err(|error| corrupt(error.to_string()))? {
            cancellation_check(cancellation)?;
            count += 1;
            self.check_count(count)?;
            let mut entry = entry.map_err(|error| corrupt(error.to_string()))?;
            let path = entry
                .path()
                .map_err(|error| corrupt(error.to_string()))?
                .into_owned();
            let relative = validated_native_path(&path, self.limits.max_path_depth)?;
            let kind = tar_kind(entry.header().entry_type(), &relative)?;
            let size = entry.size();
            self.account(size, &mut total)?;
            match kind {
                EntryKind::Directory => destination.create_directory(&relative)?,
                EntryKind::File => {
                    let mut writer = BufWriter::new(destination.create_file(&relative)?);
                    let mut copied_total = 0;
                    copy_bounded(
                        &mut entry,
                        &mut writer,
                        size,
                        &mut copied_total,
                        self.limits,
                        cancellation,
                    )?;
                    writer.flush()?;
                }
            }
            reporter.progress(count, None, ProgressUnit::ENTRIES);
        }
        Ok(())
    }

    fn extract_7z(
        &self,
        archive: &Path,
        destination: &ExtractionRoot,
        cancellation: &CancellationToken,
        reporter: &Reporter,
    ) -> Result<(), ArchiveError> {
        // Validate every name and declared size before decoding can create its
        // first output.
        self.browse_7z(archive, cancellation)?;
        let file = File::open(archive)?;
        let mut count = 0;
        let mut total = 0;
        let mut captured = None;
        let result = sevenz_rust2::decompress_with_extract_fn(
            BufReader::new(file),
            destination.path(),
            |entry, reader, _output| {
                let operation = (|| -> Result<(), ArchiveError> {
                    cancellation_check(cancellation)?;
                    count += 1;
                    self.check_count(count)?;
                    let relative = validated_path(entry.name(), self.limits.max_path_depth)?;
                    self.account(entry.size(), &mut total)?;
                    if entry.is_directory() {
                        destination.create_directory(&relative)?;
                    } else {
                        let mut writer = BufWriter::new(destination.create_file(&relative)?);
                        let mut extracted_total = 0;
                        copy_bounded(
                            reader,
                            &mut writer,
                            entry.size(),
                            &mut extracted_total,
                            self.limits,
                            cancellation,
                        )?;
                        writer.flush()?;
                    }
                    reporter.progress(count, None, ProgressUnit::ENTRIES);
                    Ok(())
                })();
                match operation {
                    Ok(()) => Ok(true),
                    Err(error) => {
                        captured = Some(error);
                        Err(io::Error::other("archive extraction rejected").into())
                    }
                }
            },
        );
        if let Some(error) = captured {
            return Err(error);
        }
        result.map_err(|error| corrupt(error.to_string()))
    }

    fn collect_source(
        &self,
        source: &Dir,
        cancellation: &CancellationToken,
    ) -> Result<Vec<SourceEntry>, ArchiveError> {
        let mut pending = vec![(source.try_clone()?, PathBuf::new())];
        let mut entries = Vec::new();
        let mut total = 0;
        while let Some((directory, relative_parent)) = pending.pop() {
            cancellation_check(cancellation)?;
            for child in directory.entries()? {
                cancellation_check(cancellation)?;
                let child = child?;
                let file_type = child.file_type()?;
                let relative = relative_parent.join(child.file_name());
                validated_native_path(&relative, self.limits.max_path_depth)?;
                if file_type.is_symlink() {
                    return Err(ArchiveError::LinkNotAllowed(relative.display().to_string()));
                }
                self.check_count(entries.len() as u64 + 1)?;
                if file_type.is_dir() {
                    let child_dir = nofollow_open_dir(&directory, &child.file_name())?;
                    pending.push((child_dir, relative.clone()));
                    entries.push(SourceEntry {
                        relative,
                        kind: EntryKind::Directory,
                        size: 0,
                        file: None,
                    });
                } else if file_type.is_file() {
                    let file = nofollow_open_file(&directory, &child.file_name())?;
                    let metadata = file.metadata()?;
                    if !metadata.is_file() {
                        return Err(ArchiveError::LinkNotAllowed(relative.display().to_string()));
                    }
                    let size = metadata.len();
                    self.account(size, &mut total)?;
                    entries.push(SourceEntry {
                        relative,
                        kind: EntryKind::File,
                        size,
                        file: Some(file),
                    });
                }
            }
        }
        entries.sort_by(|left, right| left.relative.cmp(&right.relative));
        Ok(entries)
    }

    fn create_zip(
        &self,
        file: File,
        entries: &[SourceEntry],
        cancellation: &CancellationToken,
        reporter: &Reporter,
    ) -> Result<(), ArchiveError> {
        let mut zip = ZipWriter::new(BufWriter::new(file));
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (index, entry) in entries.iter().enumerate() {
            cancellation_check(cancellation)?;
            let name = portable_name(&entry.relative)?;
            match entry.kind {
                EntryKind::Directory => zip
                    .add_directory(format!("{name}/"), options)
                    .map_err(|error| corrupt(error.to_string()))?,
                EntryKind::File => {
                    zip.start_file(name, options)
                        .map_err(|error| corrupt(error.to_string()))?;
                    let mut reader = entry.reader(cancellation)?;
                    io::copy(&mut reader, &mut zip)?;
                }
            }
            reporter.progress(
                index as u64 + 1,
                Some(entries.len() as u64),
                ProgressUnit::ENTRIES,
            );
        }
        let mut writer = zip.finish().map_err(|error| corrupt(error.to_string()))?;
        writer.flush()?;
        Ok(())
    }

    fn create_tar<W: Write>(
        &self,
        mut tar: TarBuilder<W>,
        entries: &[SourceEntry],
        cancellation: &CancellationToken,
        reporter: &Reporter,
    ) -> Result<W, ArchiveError> {
        for (index, entry) in entries.iter().enumerate() {
            cancellation_check(cancellation)?;
            match entry.kind {
                EntryKind::Directory => {
                    let mut header = Header::new_gnu();
                    header.set_entry_type(EntryType::Directory);
                    header.set_size(0);
                    header.set_mode(0o755);
                    header.set_cksum();
                    tar.append_data(&mut header, &entry.relative, io::empty())?;
                }
                EntryKind::File => {
                    let mut header = Header::new_gnu();
                    header.set_entry_type(EntryType::Regular);
                    header.set_size(entry.size);
                    header.set_mode(0o644);
                    header.set_cksum();
                    tar.append_data(&mut header, &entry.relative, entry.reader(cancellation)?)?;
                }
            }
            reporter.progress(
                index as u64 + 1,
                Some(entries.len() as u64),
                ProgressUnit::ENTRIES,
            );
        }
        Ok(tar.into_inner()?)
    }

    fn create_7z(
        &self,
        file: File,
        entries: &[SourceEntry],
        cancellation: &CancellationToken,
        reporter: &Reporter,
    ) -> Result<(), ArchiveError> {
        let mut writer = ArchiveWriter::new(file).map_err(|error| corrupt(error.to_string()))?;
        for (index, entry) in entries.iter().enumerate() {
            cancellation_check(cancellation)?;
            let name = portable_name(&entry.relative)?;
            let seven_entry = match entry.kind {
                EntryKind::Directory => SevenEntry::new_directory(&name),
                EntryKind::File => SevenEntry::new_file(&name),
            };
            if entry.kind == EntryKind::Directory {
                writer
                    .push_archive_entry::<&[u8]>(seven_entry, None)
                    .map_err(|error| corrupt(error.to_string()))?;
            } else {
                writer
                    .push_archive_entry(seven_entry, Some(entry.reader(cancellation)?))
                    .map_err(|error| corrupt(error.to_string()))?;
            }
            reporter.progress(
                index as u64 + 1,
                Some(entries.len() as u64),
                ProgressUnit::ENTRIES,
            );
        }
        writer
            .finish()
            .map_err(|error| corrupt(error.to_string()))?;
        Ok(())
    }

    fn check_count(&self, count: u64) -> Result<(), ArchiveError> {
        if count > self.limits.max_entries {
            Err(ArchiveError::ResourceLimit("entry-count limit"))
        } else {
            Ok(())
        }
    }

    fn account(&self, size: u64, total: &mut u64) -> Result<(), ArchiveError> {
        if size > self.limits.max_entry_bytes {
            return Err(ArchiveError::ResourceLimit("per-entry size limit"));
        }
        *total = total
            .checked_add(size)
            .ok_or(ArchiveError::ResourceLimit("total size limit"))?;
        if *total > self.limits.max_total_bytes {
            return Err(ArchiveError::ResourceLimit("total size limit"));
        }
        Ok(())
    }

    fn check_ratio(&self, size: u64, compressed: u64) -> Result<(), ArchiveError> {
        if size > 0
            && (compressed == 0 || size / compressed.max(1) > self.limits.max_compression_ratio)
        {
            return Err(ArchiveError::ResourceLimit("compression-ratio limit"));
        }
        Ok(())
    }

    fn check_aggregate_ratio(
        &self,
        entries: &[ArchiveEntry],
        compressed: u64,
    ) -> Result<(), ArchiveError> {
        let total = entries.iter().try_fold(0_u64, |total, entry| {
            total
                .checked_add(entry.size)
                .ok_or(ArchiveError::ResourceLimit("total size limit"))
        })?;
        self.check_ratio(total, compressed)
    }
}

#[derive(Debug)]
struct SourceEntry {
    relative: PathBuf,
    kind: EntryKind,
    size: u64,
    file: Option<cap_std::fs::File>,
}

impl SourceEntry {
    fn reader<'a>(
        &self,
        cancellation: &'a CancellationToken,
    ) -> Result<ExactSourceReader<'a>, ArchiveError> {
        let file = self.file.as_ref().ok_or_else(|| {
            ArchiveError::Corrupt(format!("missing source handle for {:?}", self.relative))
        })?;
        Ok(ExactSourceReader {
            inner: BufReader::new(file.try_clone()?),
            cancellation,
            expected: self.size,
            copied: 0,
            finished: false,
        })
    }
}

fn corrupt(message: String) -> ArchiveError {
    ArchiveError::Corrupt(message)
}

fn cancellation_check(token: &CancellationToken) -> Result<(), ArchiveError> {
    if token.is_cancelled() {
        Err(ArchiveError::Cancelled)
    } else {
        Ok(())
    }
}

fn validated_path(value: &str, max_depth: usize) -> Result<PathBuf, ArchiveError> {
    validated_native_path(Path::new(&value.replace('\\', "/")), max_depth)
}

fn validated_native_path(value: &Path, max_depth: usize) -> Result<PathBuf, ArchiveError> {
    let mut clean = PathBuf::new();
    let mut depth = 0;
    for component in value.components() {
        match component {
            Component::Normal(part) if !part.is_empty() => {
                depth += 1;
                if depth > max_depth {
                    return Err(ArchiveError::ResourceLimit("path-depth limit"));
                }
                clean.push(part);
            }
            Component::CurDir => {}
            Component::Normal(_) => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ArchiveError::UnsafePath(value.display().to_string()));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(ArchiveError::UnsafePath(value.display().to_string()));
    }
    Ok(clean)
}

fn tar_kind(entry_type: EntryType, path: &Path) -> Result<EntryKind, ArchiveError> {
    if entry_type.is_dir() {
        Ok(EntryKind::Directory)
    } else if entry_type.is_file() {
        Ok(EntryKind::File)
    } else if entry_type.is_symlink() || entry_type.is_hard_link() {
        Err(ArchiveError::LinkNotAllowed(path.display().to_string()))
    } else {
        Err(ArchiveError::Corrupt(format!(
            "unsupported TAR entry type for {:?}",
            path
        )))
    }
}

fn is_zip_symlink(mode: Option<u32>) -> bool {
    mode.is_some_and(|mode| mode & 0o170000 == 0o120000)
}

struct ExtractionRoot {
    dir: Dir,
    path: PathBuf,
}

impl ExtractionRoot {
    fn open_or_create(path: &Path) -> Result<Self, ArchiveError> {
        let absolute = absolute_lexical(path)?;
        let (anchor, components) = extraction_anchor_and_components(&absolute)?;
        let mut current = Dir::open_ambient_dir(anchor, ambient_authority())?;
        for component in components {
            current = open_or_create_child_directory(&current, &component)?;
        }
        Ok(Self {
            dir: current,
            path: absolute,
        })
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn create_directory(&self, relative: &Path) -> Result<(), ArchiveError> {
        let relative = validated_native_path(relative, usize::MAX)?;
        let mut current = self.dir.try_clone()?;
        for component in relative.components() {
            let Component::Normal(name) = component else {
                unreachable!("validated paths only contain normal components");
            };
            current = open_or_create_child_directory(&current, name)?;
        }
        Ok(())
    }

    fn create_file(&self, relative: &Path) -> Result<cap_std::fs::File, ArchiveError> {
        let relative = validated_native_path(relative, usize::MAX)?;
        let name = relative
            .file_name()
            .ok_or_else(|| ArchiveError::UnsafePath(relative.display().to_string()))?;
        let mut parent = self.dir.try_clone()?;
        if let Some(parent_path) = relative.parent() {
            for component in parent_path.components() {
                let Component::Normal(part) = component else {
                    unreachable!("validated paths only contain normal components");
                };
                parent = open_or_create_child_directory(&parent, part)?;
            }
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        Ok(parent.open_with(name, &options)?)
    }
}

fn open_or_create_child_directory(parent: &Dir, name: &OsStr) -> Result<Dir, ArchiveError> {
    match parent.symlink_metadata(name) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(ArchiveError::LinkNotAllowed(
                Path::new(name).display().to_string(),
            ));
        }
        Ok(metadata) if !metadata.is_dir() => {
            return Err(ArchiveError::Io(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "non-directory blocks extraction at {}",
                    Path::new(name).display()
                ),
            )));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => match parent.create_dir(name) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        },
        Err(error) => return Err(error.into()),
    }
    nofollow_open_dir(parent, name)
}

fn absolute_lexical(path: &Path) -> Result<PathBuf, ArchiveError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(Path::new(std::path::MAIN_SEPARATOR_STR)),
            Component::Normal(part) => normalized.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    return Err(ArchiveError::UnsafePath(path.display().to_string()));
                }
            }
        }
    }
    Ok(normalized)
}

#[cfg(unix)]
fn extraction_anchor_and_components(path: &Path) -> Result<(PathBuf, Vec<OsString>), ArchiveError> {
    if !path.is_absolute() {
        return Err(ArchiveError::UnsafePath(path.display().to_string()));
    }
    Ok((
        PathBuf::from("/"),
        path.components()
            .filter_map(|component| match component {
                Component::Normal(part) => Some(part.to_os_string()),
                _ => None,
            })
            .collect(),
    ))
}

#[cfg(windows)]
fn extraction_anchor_and_components(path: &Path) -> Result<(PathBuf, Vec<OsString>), ArchiveError> {
    let mut components = path.components();
    let prefix = match components.next() {
        Some(Component::Prefix(prefix)) => prefix.as_os_str(),
        _ => return Err(ArchiveError::UnsafePath(path.display().to_string())),
    };
    if !matches!(components.next(), Some(Component::RootDir)) {
        return Err(ArchiveError::UnsafePath(path.display().to_string()));
    }
    let mut anchor = PathBuf::from(prefix);
    anchor.push(Path::new(std::path::MAIN_SEPARATOR_STR));
    Ok((
        anchor,
        components
            .filter_map(|component| match component {
                Component::Normal(part) => Some(part.to_os_string()),
                _ => None,
            })
            .collect(),
    ))
}

fn copy_bounded(
    reader: &mut dyn Read,
    writer: &mut dyn Write,
    expected: u64,
    total: &mut u64,
    limits: ResourceLimits,
    cancellation: &CancellationToken,
) -> Result<(), ArchiveError> {
    let mut copied = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        cancellation_check(cancellation)?;
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        copied = copied
            .checked_add(read as u64)
            .ok_or(ArchiveError::ResourceLimit("per-entry size limit"))?;
        if copied > expected || copied > limits.max_entry_bytes {
            return Err(ArchiveError::ResourceLimit("per-entry size limit"));
        }
        *total = total
            .checked_add(read as u64)
            .ok_or(ArchiveError::ResourceLimit("total size limit"))?;
        if *total > limits.max_total_bytes {
            return Err(ArchiveError::ResourceLimit("total size limit"));
        }
        writer.write_all(&buffer[..read])?;
    }
    if copied != expected {
        return Err(ArchiveError::Corrupt(format!(
            "entry declared {expected} bytes but produced {copied}"
        )));
    }
    Ok(())
}

struct ExactSourceReader<'a> {
    inner: BufReader<cap_std::fs::File>,
    cancellation: &'a CancellationToken,
    expected: u64,
    copied: u64,
    finished: bool,
}

impl Read for ExactSourceReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.cancellation.is_cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "archive creation cancelled",
            ));
        }
        if self.finished {
            return Ok(0);
        }
        let remaining = self.expected.saturating_sub(self.copied);
        if remaining == 0 {
            let mut extra = [0_u8; 1];
            if self.inner.read(&mut extra)? != 0 {
                return Err(io::Error::other(
                    "source file grew after its handle was validated",
                ));
            }
            self.finished = true;
            return Ok(0);
        }
        let limit = usize::try_from(remaining.min(buffer.len() as u64)).unwrap_or(buffer.len());
        let read = self.inner.read(&mut buffer[..limit])?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "source file shrank after its handle was validated",
            ));
        }
        self.copied += read as u64;
        Ok(read)
    }
}

fn nofollow_open_dir(parent: &Dir, name: &OsStr) -> Result<Dir, ArchiveError> {
    let parent_file = parent.try_clone()?.into_std_file();
    let opened = cap_primitives::fs::open_dir_nofollow(&parent_file, Path::new(name))?;
    Ok(Dir::from_std_file(opened))
}

fn nofollow_open_file(parent: &Dir, name: &OsStr) -> Result<cap_std::fs::File, ArchiveError> {
    let parent_file = parent.try_clone()?.into_std_file();
    let mut options = OpenOptions::new();
    options.read(true)._cap_fs_ext_follow(FollowSymlinks::No);
    let opened = cap_primitives::fs::open(&parent_file, Path::new(name), &options)?;
    Ok(cap_std::fs::File::from_std(opened))
}

fn portable_name(path: &Path) -> Result<String, ArchiveError> {
    let name = path
        .to_str()
        .ok_or_else(|| ArchiveError::UnsafePath("non-UTF-8 archive entry name".into()))?;
    Ok(name.replace('\\', "/"))
}

fn temporary_archive_path(archive: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMPORARY: AtomicU64 = AtomicU64::new(1);
    let mut name = archive
        .file_name()
        .unwrap_or_else(|| OsStr::new("archive"))
        .to_os_string();
    name.push(format!(
        ".aardvark-{}-{}.tmp",
        std::process::id(),
        NEXT_TEMPORARY.fetch_add(1, Ordering::Relaxed)
    ));
    archive.with_file_name(name)
}

struct TemporaryArchive {
    path: PathBuf,
    file: File,
    persisted: bool,
}

impl TemporaryArchive {
    fn new(archive: &Path) -> Result<Self, ArchiveError> {
        let path = temporary_archive_path(archive);
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        Ok(Self {
            path,
            file,
            persisted: false,
        })
    }

    fn file(&self) -> Result<File, ArchiveError> {
        Ok(self.file.try_clone()?)
    }

    fn persist(mut self, archive: &Path) -> Result<(), ArchiveError> {
        // The temporary lives beside the destination, so linking it into
        // place gives us an atomic no-replace commit on supported filesystems.
        fs::hard_link(&self.path, archive)?;
        let _ = fs::remove_file(&self.path);
        self.persisted = true;
        Ok(())
    }
}

impl Drop for TemporaryArchive {
    fn drop(&mut self) {
        if !self.persisted {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(unix)]
pub fn encode_native_path(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(unix)]
fn decode_native_path(bytes: &[u8]) -> Result<PathBuf, PluginError> {
    use std::os::unix::ffi::OsStringExt;
    Ok(PathBuf::from(OsString::from_vec(bytes.to_vec())))
}

#[cfg(windows)]
pub fn encode_native_path(path: &Path) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect()
}

#[cfg(windows)]
fn decode_native_path(bytes: &[u8]) -> Result<PathBuf, PluginError> {
    use std::os::windows::ffi::OsStringExt;
    if !bytes.len().is_multiple_of(2) {
        return Err(PluginError::invalid("native Windows path has odd length"));
    }
    let wide = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect::<Vec<_>>();
    Ok(PathBuf::from(OsString::from_wide(&wide)))
}

#[derive(Default)]
pub struct ArchivePlugin {
    service: ArchiveService,
}

impl Plugin for ArchivePlugin {
    fn run(
        &self,
        request: Request,
        cancellation: CancellationToken,
        reporter: Reporter,
    ) -> Result<Vec<u8>, PluginError> {
        if request.payload_version != 0 {
            return Err(PluginError::new(
                Status::UNSUPPORTED,
                "unsupported archive request payload version",
            ));
        }
        let fields = wire::decode(&request.payload)?;
        let result = if request.kind == OperationKind::ARCHIVE_BROWSE {
            require_fields(&fields, 1)?;
            let archive = decode_native_path(fields[0])?;
            self.service
                .browse(&archive, &cancellation)
                .and_then(|entries| {
                    encode_entries(&entries).map_err(|error| {
                        ArchiveError::Corrupt(format!("cannot encode browse result: {error}"))
                    })
                })
        } else if request.kind == OperationKind::ARCHIVE_EXTRACT {
            require_fields(&fields, 2)?;
            let archive = decode_native_path(fields[0])?;
            let destination = decode_native_path(fields[1])?;
            self.service
                .extract(&archive, &destination, &cancellation, &reporter)
                .map(|()| Vec::new())
        } else if request.kind == OperationKind::ARCHIVE_CREATE {
            require_fields(&fields, 2)?;
            let source = decode_native_path(fields[0])?;
            let archive = decode_native_path(fields[1])?;
            self.service
                .create(&source, &archive, &cancellation, &reporter)
                .map(|()| Vec::new())
        } else {
            return Err(PluginError::new(
                Status::UNSUPPORTED,
                "unsupported archive operation",
            ));
        };
        result.map_err(|error| PluginError::new(error.status(), error.to_string()))
    }
}

fn require_fields(fields: &[&[u8]], expected: usize) -> Result<(), PluginError> {
    if fields.len() == expected {
        Ok(())
    } else {
        Err(PluginError::invalid(format!(
            "archive request requires {expected} fields"
        )))
    }
}

fn encode_entries(entries: &[ArchiveEntry]) -> Result<Vec<u8>, PluginError> {
    let mut owned = Vec::with_capacity(entries.len() * 3);
    for entry in entries {
        owned.push(encode_native_path(&entry.path));
        owned.push(vec![match entry.kind {
            EntryKind::File => 0,
            EntryKind::Directory => 1,
        }]);
        owned.push(entry.size.to_le_bytes().to_vec());
    }
    let fields = owned.iter().map(Vec::as_slice).collect::<Vec<_>>();
    wire::encode(&fields)
}

/// Versioned native plugin entry point. Only the host header is negotiated:
/// ABI v0 grants the archive plugin no privileged service.
///
/// # Safety
///
/// `host` must point to a readable [`HostApi`] prefix for the duration of this
/// call. The returned table has process lifetime.
#[unsafe(no_mangle)]
#[allow(unsafe_code)]
pub unsafe extern "C" fn aardvark_plugin_entry_v0(host: *const HostApi) -> *const PluginApi {
    static API: OnceLock<usize> = OnceLock::new();
    if host.is_null() {
        return std::ptr::null();
    }
    // SAFETY: The caller supplies a readable host header for this entry call.
    if !unsafe {
        (*host)
            .header
            .supports(core::mem::size_of::<HostApi>() as u32)
    } {
        return std::ptr::null();
    }
    std::panic::catch_unwind(|| {
        *API.get_or_init(|| {
            AbiAdapter::export(PLUGIN_ID, CAPABILITIES, ArchivePlugin::default()) as usize
        }) as *const PluginApi
    })
    .unwrap_or(std::ptr::null())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[cfg(unix)]
    #[test]
    fn collected_source_handle_survives_path_symlink_substitution() {
        use std::os::unix::fs::symlink;

        let temp = tempdir().unwrap();
        let source_path = temp.path().join("source");
        fs::create_dir(&source_path).unwrap();
        fs::write(source_path.join("file"), b"original").unwrap();
        let source = Dir::open_ambient_dir(&source_path, ambient_authority()).unwrap();
        let service = ArchiveService::default();
        let cancellation = CancellationToken::default();
        let entries = service.collect_source(&source, &cancellation).unwrap();

        fs::rename(source_path.join("file"), source_path.join("original")).unwrap();
        fs::write(source_path.join("replacement"), b"attacker!").unwrap();
        symlink("replacement", source_path.join("file")).unwrap();

        let archive = temp.path().join("retained.zip");
        service
            .create_zip(
                fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .open(&archive)
                    .unwrap(),
                &entries,
                &cancellation,
                &Reporter::noop(),
            )
            .unwrap();
        let extracted = temp.path().join("extracted");
        service
            .extract(&archive, &extracted, &cancellation, &Reporter::noop())
            .unwrap();
        assert_eq!(fs::read(extracted.join("file")).unwrap(), b"original");
    }

    #[test]
    fn validated_source_growth_is_bounded() {
        let temp = tempdir().unwrap();
        let source_path = temp.path().join("source");
        fs::create_dir(&source_path).unwrap();
        let path = source_path.join("file");
        fs::write(&path, b"small").unwrap();
        let source = Dir::open_ambient_dir(&source_path, ambient_authority()).unwrap();
        let service = ArchiveService::default();
        let cancellation = CancellationToken::default();
        let entries = service.collect_source(&source, &cancellation).unwrap();
        fs::OpenOptions::new()
            .append(true)
            .open(path)
            .unwrap()
            .write_all(b" growth")
            .unwrap();

        let archive = temp.path().join("grown.zip");
        let error = service
            .create_zip(
                fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .open(archive)
                    .unwrap(),
                &entries,
                &cancellation,
                &Reporter::noop(),
            )
            .unwrap_err();
        assert!(matches!(error, ArchiveError::Io(_)));
    }

    #[test]
    fn source_reader_observes_mid_stream_cancellation() {
        let temp = tempdir().unwrap();
        let source_path = temp.path().join("source");
        fs::create_dir(&source_path).unwrap();
        fs::write(source_path.join("file"), vec![1; 128 * 1024]).unwrap();
        let source = Dir::open_ambient_dir(&source_path, ambient_authority()).unwrap();
        let service = ArchiveService::default();
        let cancellation = CancellationToken::default();
        let entries = service.collect_source(&source, &cancellation).unwrap();
        let mut reader = entries[0].reader(&cancellation).unwrap();
        let mut buffer = [0_u8; 1024];
        assert_eq!(reader.read(&mut buffer).unwrap(), buffer.len());
        cancellation.cancel();
        assert_eq!(
            reader.read(&mut buffer).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
    }

    #[cfg(unix)]
    #[test]
    fn extraction_root_survives_destination_path_substitution() {
        use std::os::unix::fs::symlink;

        let temp = tempdir().unwrap();
        let destination = temp.path().join("destination");
        let root = ExtractionRoot::open_or_create(&destination).unwrap();
        let anchored = temp.path().join("anchored");
        fs::rename(&destination, &anchored).unwrap();
        let outside = temp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        symlink(&outside, &destination).unwrap();

        root.create_file(Path::new("file"))
            .unwrap()
            .write_all(b"safe")
            .unwrap();
        assert_eq!(fs::read(anchored.join("file")).unwrap(), b"safe");
        assert!(!outside.join("file").exists());
    }
}
