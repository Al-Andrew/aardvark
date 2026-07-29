use std::{
    error::Error,
    ffi::OsStr,
    fmt, io,
    path::{Path, PathBuf},
};

use tokio::fs;

use super::{
    Capabilities, Entry, EntryId, EntryKind, EntryMetadata, LocationId, LocationSession,
    SessionFuture,
};

#[derive(Clone, Debug)]
pub struct LocalLocation {
    root: PathBuf,
    identity: LocationId,
}

impl LocalLocation {
    pub fn new(root: impl AsRef<Path>) -> io::Result<Self> {
        let root = std::path::absolute(root)?;
        let identity = LocationId::local(root.clone());
        Ok(Self { root, identity })
    }

    pub fn root(&self) -> &Path {
        &self.root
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
                entries.push(Entry::new(
                    EntryId::local(self.identity.clone(), native_path),
                    entry.file_name(),
                    entry_kind(&file_type),
                ));
            }

            Ok(entries)
        })
    }

    fn inspect<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, EntryMetadata, Self::Error> {
        Box::pin(async move {
            if entry.location != self.identity {
                return Err(LocalLocationError::ForeignEntry);
            }

            let metadata = fs::symlink_metadata(&entry.native_path)
                .await
                .map_err(|source| LocalLocationError::io("inspect", &entry.native_path, source))?;
            Ok(EntryMetadata::new(
                entry_kind(&metadata.file_type()),
                metadata.len(),
            ))
        })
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
        }
    }
}

impl Error for LocalLocationError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::ForeignEntry => None,
        }
    }
}
