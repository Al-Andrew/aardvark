use std::{
    error::Error,
    ffi::OsStr,
    fmt, io,
    path::{Path, PathBuf},
};

use tokio::fs;

use super::{
    Capabilities, Entry, EntryId, EntryKind, EntryMetadata, IdentityFactory, LocationId,
    LocationSession, SessionFuture,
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
        }
    }
}

impl Error for LocalLocationError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::ForeignEntry | Self::ForeignLocation => None,
        }
    }
}
