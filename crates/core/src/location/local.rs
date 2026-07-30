use std::{
    error::Error,
    ffi::{OsStr, OsString},
    fmt, io,
    path::{Path, PathBuf},
    pin::Pin,
    sync::atomic::{AtomicU64, Ordering},
};

use tokio::{fs, io::AsyncWrite};

use super::{
    Capabilities, Entry, EntryId, EntryKind, EntryMetadata, EntryReader, ExistingEntryPolicy,
    IdentityFactory, LocationId, LocationSession, PendingWrite, PublishOutcome, SessionFuture,
};

#[derive(Clone, Debug)]
pub struct LocalLocation {
    root: PathBuf,
    identity: LocationId,
}

impl LocalLocation {
    pub fn new(root: impl AsRef<Path>) -> io::Result<Self> {
        let root = std::path::absolute(root)?;
        let identity = IdentityFactory::local().location_from_native(root.as_os_str());
        Ok(Self { root, identity })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn from_identity(identity: &LocationId) -> Result<Self, LocalLocationError> {
        if identity.provider() != IdentityFactory::local().provider() {
            return Err(LocalLocationError::ForeignLocation);
        }
        let path = PathBuf::from(super::native_os_string(&identity.key));
        Self::new(&path).map_err(|source| LocalLocationError::io("open", &path, source))
    }

    pub fn open_entry(&self, entry: &EntryId) -> Result<Self, LocalLocationError> {
        if entry.location() != &self.identity {
            return Err(LocalLocationError::ForeignEntry);
        }
        let path = PathBuf::from(entry.native_key());
        Self::new(&path).map_err(|source| LocalLocationError::io("open", &path, source))
    }
}

impl LocationSession for LocalLocation {
    type Error = LocalLocationError;

    fn identity(&self) -> &LocationId {
        &self.identity
    }

    fn display_name(&self) -> &OsStr {
        self.root
            .file_name()
            .unwrap_or_else(|| self.root.as_os_str())
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::LOCAL
    }

    fn list(&self) -> SessionFuture<'_, Vec<Entry>, Self::Error> {
        Box::pin(async move {
            let mut directory = fs::read_dir(&self.root)
                .await
                .map_err(|source| LocalLocationError::io("list", &self.root, source))?;
            let mut entries = Vec::new();

            while let Some(entry) = directory
                .next_entry()
                .await
                .map_err(|source| LocalLocationError::io("list", &self.root, source))?
            {
                let native_path = entry.path();
                let file_type = entry.file_type().await.map_err(|source| {
                    LocalLocationError::io("inspect while listing", &native_path, source)
                })?;
                entries.push(
                    IdentityFactory::local()
                        .entry_from_native(
                            &self.identity,
                            native_path.as_os_str(),
                            entry.file_name(),
                            entry_kind(&file_type),
                        )
                        .expect("local identity factory owns the local location"),
                );
            }

            Ok(entries)
        })
    }

    fn inspect<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, EntryMetadata, Self::Error> {
        Box::pin(async move {
            if entry.location != self.identity {
                return Err(LocalLocationError::ForeignEntry);
            }

            let native_path = PathBuf::from(entry.native_key());
            let metadata = fs::symlink_metadata(&native_path)
                .await
                .map_err(|source| LocalLocationError::io("inspect", &native_path, source))?;
            Ok(EntryMetadata::new(
                entry_kind(&metadata.file_type()),
                metadata.len(),
            ))
        })
    }

    fn open_read<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, EntryReader, Self::Error> {
        Box::pin(async move {
            let path = self.entry_path(entry)?;
            let file = fs::File::open(&path)
                .await
                .map_err(|source| LocalLocationError::io("read", &path, source))?;
            Ok(Box::pin(file) as EntryReader)
        })
    }

    fn begin_write<'a>(
        &'a self,
        name: &'a OsStr,
    ) -> SessionFuture<'a, Box<dyn PendingWrite<Error = Self::Error>>, Self::Error> {
        Box::pin(async move {
            let destination = self.child_path(name)?;
            static NEXT_TEMPORARY: AtomicU64 = AtomicU64::new(1);
            let temporary = self.root.join(format!(
                ".aardvark-transfer-{}-{}.tmp",
                std::process::id(),
                NEXT_TEMPORARY.fetch_add(1, Ordering::Relaxed)
            ));
            let file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
                .await
                .map_err(|source| {
                    LocalLocationError::io("create temporary output", &temporary, source)
                })?;
            Ok(Box::new(LocalPendingWrite {
                file: Some(file),
                temporary,
                destination,
                identity: self.identity.clone(),
            }) as Box<dyn PendingWrite<Error = Self::Error>>)
        })
    }

    fn create_directory<'a>(&'a self, name: &'a OsStr) -> SessionFuture<'a, Entry, Self::Error> {
        Box::pin(async move {
            let path = self.child_path(name)?;
            fs::create_dir(&path)
                .await
                .map_err(|source| LocalLocationError::io("create directory", &path, source))?;
            self.entry_for_path(path, EntryKind::Directory)
        })
    }

    fn rename<'a>(
        &'a self,
        entry: &'a EntryId,
        new_name: &'a OsStr,
        existing: ExistingEntryPolicy,
    ) -> SessionFuture<'a, Entry, Self::Error> {
        Box::pin(async move {
            let source = self.entry_path(entry)?;
            let destination = self.child_path(new_name)?;
            if existing == ExistingEntryPolicy::Fail
                && fs::try_exists(&destination).await.map_err(|error| {
                    LocalLocationError::io("check rename destination", &destination, error)
                })?
            {
                return Err(LocalLocationError::Conflict(destination));
            }
            if existing == ExistingEntryPolicy::Replace
                && cfg!(windows)
                && fs::try_exists(&destination).await.map_err(|error| {
                    LocalLocationError::io("check rename destination", &destination, error)
                })?
            {
                let metadata = fs::symlink_metadata(&destination).await.map_err(|error| {
                    LocalLocationError::io("inspect rename destination", &destination, error)
                })?;
                if metadata.is_dir() {
                    fs::remove_dir(&destination).await
                } else {
                    fs::remove_file(&destination).await
                }
                .map_err(|error| {
                    LocalLocationError::io("replace rename destination", &destination, error)
                })?;
            }
            fs::rename(&source, &destination)
                .await
                .map_err(|error| LocalLocationError::io("rename", &source, error))?;
            let metadata = fs::symlink_metadata(&destination).await.map_err(|source| {
                LocalLocationError::io("inspect renamed", &destination, source)
            })?;
            self.entry_for_path(destination, entry_kind(&metadata.file_type()))
        })
    }

    fn delete<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, (), Self::Error> {
        Box::pin(async move {
            let path = self.entry_path(entry)?;
            let metadata = fs::symlink_metadata(&path)
                .await
                .map_err(|source| LocalLocationError::io("inspect before delete", &path, source))?;
            let result = if metadata.is_dir() {
                fs::remove_dir_all(&path).await
            } else {
                fs::remove_file(&path).await
            };
            result.map_err(|source| LocalLocationError::io("delete", &path, source))
        })
    }
}

impl LocalLocation {
    fn child_path(&self, name: &OsStr) -> Result<PathBuf, LocalLocationError> {
        use std::path::Component;

        let path = Path::new(name);
        let mut components = path.components();
        if !matches!(
            (components.next(), components.next()),
            (Some(Component::Normal(_)), None)
        ) {
            return Err(LocalLocationError::InvalidName(name.to_owned()));
        }
        Ok(self.root.join(path))
    }

    fn entry_path(&self, entry: &EntryId) -> Result<PathBuf, LocalLocationError> {
        if entry.location() != &self.identity {
            return Err(LocalLocationError::ForeignEntry);
        }
        Ok(PathBuf::from(entry.native_key()))
    }

    fn entry_for_path(&self, path: PathBuf, kind: EntryKind) -> Result<Entry, LocalLocationError> {
        let name = path
            .file_name()
            .ok_or_else(|| LocalLocationError::InvalidName(OsString::new()))?
            .to_owned();
        IdentityFactory::local()
            .entry_from_native(&self.identity, path.as_os_str(), name, kind)
            .map_err(|_| LocalLocationError::ForeignLocation)
    }
}

struct LocalPendingWrite {
    file: Option<fs::File>,
    temporary: PathBuf,
    destination: PathBuf,
    identity: LocationId,
}

impl PendingWrite for LocalPendingWrite {
    type Error = LocalLocationError;

    fn writer(&mut self) -> Pin<&mut (dyn AsyncWrite + Send)> {
        let file = self
            .file
            .as_mut()
            .expect("pending local write has not been finalized");
        let pinned: Pin<&mut fs::File> = Pin::new(file);
        pinned
    }

    fn commit(
        mut self: Box<Self>,
        existing: ExistingEntryPolicy,
    ) -> SessionFuture<'static, PublishOutcome<Self::Error>, Self::Error> {
        Box::pin(async move {
            if let Some(mut file) = self.file.take() {
                tokio::io::AsyncWriteExt::flush(&mut file)
                    .await
                    .map_err(|source| {
                        LocalLocationError::io("flush temporary output", &self.temporary, source)
                    })?;
                file.sync_all().await.map_err(|source| {
                    LocalLocationError::io("sync temporary output", &self.temporary, source)
                })?;
                drop(file);
            }

            if existing == ExistingEntryPolicy::Fail {
                match fs::hard_link(&self.temporary, &self.destination).await {
                    Ok(()) => {
                        fs::remove_file(&self.temporary).await.map_err(|source| {
                            LocalLocationError::io(
                                "remove published temporary output",
                                &self.temporary,
                                source,
                            )
                        })?;
                    }
                    Err(source) if source.kind() == io::ErrorKind::AlreadyExists => {
                        let existing = self.conflict_entry().await?;
                        return Ok(PublishOutcome::Conflict {
                            existing,
                            pending: self,
                        });
                    }
                    Err(source) => {
                        return Err(LocalLocationError::io(
                            "publish temporary output",
                            &self.destination,
                            source,
                        ));
                    }
                }
            } else {
                if fs::try_exists(&self.destination).await.map_err(|source| {
                    LocalLocationError::io("check destination", &self.destination, source)
                })? {
                    let conflict = self.conflict_entry().await?;
                    if conflict.kind() != EntryKind::File {
                        return Ok(PublishOutcome::Conflict {
                            existing: conflict,
                            pending: self,
                        });
                    }
                    if cfg!(windows) {
                        fs::remove_file(&self.destination).await.map_err(|source| {
                            LocalLocationError::io("replace", &self.destination, source)
                        })?;
                    }
                }
                fs::rename(&self.temporary, &self.destination)
                    .await
                    .map_err(|source| {
                        LocalLocationError::io(
                            "publish temporary output",
                            &self.destination,
                            source,
                        )
                    })?;
            }
            let name = self
                .destination
                .file_name()
                .expect("child path has a name")
                .to_owned();
            IdentityFactory::local()
                .entry_from_native(
                    &self.identity,
                    self.destination.as_os_str(),
                    name,
                    EntryKind::File,
                )
                .map(PublishOutcome::Published)
                .map_err(|_| LocalLocationError::ForeignLocation)
        })
    }

    fn abort(mut self: Box<Self>) -> SessionFuture<'static, (), Self::Error> {
        Box::pin(async move {
            drop(self.file.take());
            match fs::remove_file(&self.temporary).await {
                Ok(()) => Ok(()),
                Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(source) => Err(LocalLocationError::io(
                    "clean up temporary output",
                    &self.temporary,
                    source,
                )),
            }
        })
    }
}

impl LocalPendingWrite {
    async fn conflict_entry(&self) -> Result<Entry, LocalLocationError> {
        let metadata = fs::symlink_metadata(&self.destination)
            .await
            .map_err(|source| {
                LocalLocationError::io("inspect destination conflict", &self.destination, source)
            })?;
        let name = self
            .destination
            .file_name()
            .expect("child path has a name")
            .to_owned();
        IdentityFactory::local()
            .entry_from_native(
                &self.identity,
                self.destination.as_os_str(),
                name,
                entry_kind(&metadata.file_type()),
            )
            .map_err(|_| LocalLocationError::ForeignLocation)
    }
}

impl Drop for LocalPendingWrite {
    fn drop(&mut self) {
        // Removing a successfully published path is a harmless NotFound. Keeping
        // this unconditional also covers failures after the file handle was taken
        // for flushing or conflict checks.
        let _ = std::fs::remove_file(&self.temporary);
    }
}

fn entry_kind(file_type: &std::fs::FileType) -> EntryKind {
    if file_type.is_file() {
        EntryKind::File
    } else if file_type.is_dir() {
        EntryKind::Directory
    } else if file_type.is_symlink() {
        EntryKind::Symlink
    } else {
        EntryKind::Other
    }
}

#[derive(Debug)]
pub enum LocalLocationError {
    Io {
        operation: &'static str,
        path: PathBuf,
        source: io::Error,
    },
    ForeignEntry,
    ForeignLocation,
    InvalidName(OsString),
    Conflict(PathBuf),
}

impl LocalLocationError {
    fn io(operation: &'static str, path: &Path, source: io::Error) -> Self {
        Self::Io {
            operation,
            path: path.to_owned(),
            source,
        }
    }
}

impl fmt::Display for LocalLocationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io {
                operation, path, ..
            } => write!(
                formatter,
                "failed to {operation} local entry {}",
                path.display()
            ),
            Self::ForeignEntry => {
                formatter.write_str("entry does not belong to this location session")
            }
            Self::ForeignLocation => {
                formatter.write_str("location does not belong to the local provider")
            }
            Self::InvalidName(name) => {
                write!(formatter, "invalid local entry name {:?}", name)
            }
            Self::Conflict(path) => {
                write!(formatter, "local entry already exists: {}", path.display())
            }
        }
    }
}

impl Error for LocalLocationError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::ForeignEntry
            | Self::ForeignLocation
            | Self::InvalidName(_)
            | Self::Conflict(_) => None,
        }
    }
}
