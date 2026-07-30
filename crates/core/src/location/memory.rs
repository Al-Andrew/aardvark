use std::{
    collections::HashMap,
    error::Error,
    ffi::{OsStr, OsString},
    fmt, io,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll},
};

use tokio::io::{AsyncRead, AsyncWrite};

use super::{
    Capabilities, Entry, EntryId, EntryKind, EntryMetadata, EntryReader, ExistingEntryPolicy,
    IdentityError, IdentityFactory, LocationAdapter, LocationId, LocationSession, PendingWrite,
    ProviderId, PublishOutcome, RuntimeError, RuntimeSession, SessionFuture,
};

#[derive(Clone)]
pub struct MemoryLocationAdapter {
    factory: IdentityFactory,
    root: LocationId,
    state: Arc<Mutex<MemoryState>>,
}

impl fmt::Debug for MemoryLocationAdapter {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MemoryLocationAdapter")
            .field("provider", self.factory.provider())
            .field("root", &self.root)
            .finish()
    }
}

impl MemoryLocationAdapter {
    pub fn new(
        provider: impl Into<String>,
        display_name: impl Into<OsString>,
    ) -> Result<Self, IdentityError> {
        let factory = IdentityFactory::new(provider)?;
        let root = factory.location_from_bytes(b"/".to_vec());
        let mut directories = HashMap::new();
        directories.insert(
            root.clone(),
            MemoryDirectory {
                display_name: display_name.into(),
                entries: HashMap::new(),
            },
        );
        Ok(Self {
            factory,
            root,
            state: Arc::new(Mutex::new(MemoryState { directories })),
        })
    }

    pub fn root(&self) -> LocationId {
        self.root.clone()
    }

    pub fn create_file(
        &self,
        location: &LocationId,
        name: impl AsRef<OsStr>,
        contents: impl Into<Vec<u8>>,
    ) -> Result<Entry, MemoryLocationError> {
        let name = name.as_ref();
        validate_name(name)?;
        let entry = self.entry(location, name, EntryKind::File)?;
        let mut state = self.state.lock().expect("memory location mutex poisoned");
        let directory = directory_mut(&mut state, location)?;
        ensure_name_available(directory, name)?;
        directory.entries.insert(
            entry.id().clone(),
            MemoryNode {
                entry: entry.clone(),
                contents: Some(contents.into()),
                child: None,
            },
        );
        Ok(entry)
    }

    pub fn create_directory(
        &self,
        location: &LocationId,
        name: impl AsRef<OsStr>,
    ) -> Result<Entry, MemoryLocationError> {
        let name = name.as_ref();
        validate_name(name)?;
        let entry = self.entry(location, name, EntryKind::Directory)?;
        let child = self.next_location();
        let mut state = self.state.lock().expect("memory location mutex poisoned");
        {
            let directory = directory_mut(&mut state, location)?;
            ensure_name_available(directory, name)?;
            directory.entries.insert(
                entry.id().clone(),
                MemoryNode {
                    entry: entry.clone(),
                    contents: None,
                    child: Some(child.clone()),
                },
            );
        }
        state.directories.insert(
            child,
            MemoryDirectory {
                display_name: name.to_owned(),
                entries: HashMap::new(),
            },
        );
        Ok(entry)
    }

    fn entry(
        &self,
        location: &LocationId,
        name: &OsStr,
        kind: EntryKind,
    ) -> Result<Entry, MemoryLocationError> {
        static NEXT_ENTRY: AtomicU64 = AtomicU64::new(1);
        self.factory
            .entry_from_bytes(
                location,
                NEXT_ENTRY.fetch_add(1, Ordering::Relaxed).to_le_bytes(),
                name.to_owned(),
                kind,
            )
            .map_err(MemoryLocationError::Identity)
    }

    fn next_location(&self) -> LocationId {
        static NEXT_LOCATION: AtomicU64 = AtomicU64::new(1);
        self.factory
            .location_from_bytes(NEXT_LOCATION.fetch_add(1, Ordering::Relaxed).to_le_bytes())
    }

    fn session(&self, location: &LocationId) -> Result<MemorySession, MemoryLocationError> {
        if location.provider() != self.factory.provider() {
            return Err(MemoryLocationError::ForeignLocation);
        }
        let display_name = self
            .state
            .lock()
            .expect("memory location mutex poisoned")
            .directories
            .get(location)
            .ok_or(MemoryLocationError::MissingLocation)?
            .display_name
            .clone();
        Ok(MemorySession {
            adapter: self.clone(),
            identity: location.clone(),
            display_name,
        })
    }
}

impl LocationAdapter for MemoryLocationAdapter {
    fn provider(&self) -> &ProviderId {
        self.factory.provider()
    }

    fn resolve(&self, location: &LocationId) -> Result<RuntimeSession, RuntimeError> {
        self.session(location)
            .map(RuntimeSession::new)
            .map_err(|source| {
                RuntimeError::adapter(self.provider().as_str(), "resolve location", source)
            })
    }

    fn open_entry(
        &self,
        location: &LocationId,
        entry: &EntryId,
    ) -> Result<RuntimeSession, RuntimeError> {
        if entry.location() != location {
            return Err(RuntimeError::MismatchedLocation {
                expected_provider: location.provider().as_str().to_owned(),
                actual_provider: entry.location().provider().as_str().to_owned(),
            });
        }
        let state = self.state.lock().expect("memory location mutex poisoned");
        let child = state
            .directories
            .get(location)
            .and_then(|directory| directory.entries.get(entry))
            .and_then(|node| node.child.clone())
            .ok_or(MemoryLocationError::NotDirectory);
        drop(state);
        child
            .and_then(|child| self.session(&child))
            .map(RuntimeSession::new)
            .map_err(|source| RuntimeError::adapter(self.provider().as_str(), "open entry", source))
    }
}

#[derive(Default)]
struct MemoryState {
    directories: HashMap<LocationId, MemoryDirectory>,
}

struct MemoryDirectory {
    display_name: OsString,
    entries: HashMap<EntryId, MemoryNode>,
}

struct MemoryNode {
    entry: Entry,
    contents: Option<Vec<u8>>,
    child: Option<LocationId>,
}

#[derive(Clone)]
struct MemorySession {
    adapter: MemoryLocationAdapter,
    identity: LocationId,
    display_name: OsString,
}

impl LocationSession for MemorySession {
    type Error = MemoryLocationError;

    fn identity(&self) -> &LocationId {
        &self.identity
    }

    fn display_name(&self) -> &OsStr {
        &self.display_name
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::LOCAL
    }

    fn list(&self) -> SessionFuture<'_, Vec<Entry>, Self::Error> {
        Box::pin(async move {
            let state = self
                .adapter
                .state
                .lock()
                .expect("memory location mutex poisoned");
            let mut entries: Vec<_> = directory(&state, &self.identity)?
                .entries
                .values()
                .map(|node| node.entry.clone())
                .collect();
            entries.sort_by(|left, right| left.name().cmp(right.name()));
            Ok(entries)
        })
    }

    fn inspect<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, EntryMetadata, Self::Error> {
        Box::pin(async move {
            let state = self
                .adapter
                .state
                .lock()
                .expect("memory location mutex poisoned");
            let node = node(&state, &self.identity, entry)?;
            Ok(EntryMetadata::new(
                node.entry.kind(),
                node.contents.as_ref().map_or(0, Vec::len) as u64,
            ))
        })
    }

    fn open_read<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, EntryReader, Self::Error> {
        Box::pin(async move {
            let state = self
                .adapter
                .state
                .lock()
                .expect("memory location mutex poisoned");
            let contents = node(&state, &self.identity, entry)?
                .contents
                .clone()
                .ok_or(MemoryLocationError::NotFile)?;
            Ok(Box::pin(MemoryReader {
                contents,
                offset: 0,
            }) as EntryReader)
        })
    }

    fn begin_write<'a>(
        &'a self,
        name: &'a OsStr,
    ) -> SessionFuture<'a, Box<dyn PendingWrite<Error = Self::Error>>, Self::Error> {
        Box::pin(async move {
            validate_name(name)?;
            Ok(Box::new(MemoryPendingWrite {
                writer: MemoryWriter::default(),
                adapter: self.adapter.clone(),
                location: self.identity.clone(),
                name: name.to_owned(),
            })
                as Box<dyn PendingWrite<Error = MemoryLocationError>>)
        })
    }

    fn create_directory<'a>(&'a self, name: &'a OsStr) -> SessionFuture<'a, Entry, Self::Error> {
        Box::pin(async move { self.adapter.create_directory(&self.identity, name) })
    }

    fn rename<'a>(
        &'a self,
        entry: &'a EntryId,
        new_name: &'a OsStr,
        existing: ExistingEntryPolicy,
    ) -> SessionFuture<'a, Entry, Self::Error> {
        Box::pin(async move {
            validate_name(new_name)?;
            let mut state = self
                .adapter
                .state
                .lock()
                .expect("memory location mutex poisoned");
            let directory = directory_mut(&mut state, &self.identity)?;
            let conflict = directory
                .entries
                .iter()
                .find(|(id, node)| *id != entry && node.entry.name() == new_name)
                .map(|(id, _)| id.clone());
            if let Some(conflict) = conflict {
                if existing == ExistingEntryPolicy::Fail {
                    return Err(MemoryLocationError::Conflict(new_name.to_owned()));
                }
                directory.entries.remove(&conflict);
            }
            let mut node = directory
                .entries
                .remove(entry)
                .ok_or(MemoryLocationError::MissingEntry)?;
            node.entry = self
                .adapter
                .entry(&self.identity, new_name, node.entry.kind())?;
            let renamed = node.entry.clone();
            directory.entries.insert(renamed.id().clone(), node);
            Ok(renamed)
        })
    }

    fn delete<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, (), Self::Error> {
        Box::pin(async move {
            let mut state = self
                .adapter
                .state
                .lock()
                .expect("memory location mutex poisoned");
            let removed = directory_mut(&mut state, &self.identity)?
                .entries
                .remove(entry)
                .ok_or(MemoryLocationError::MissingEntry)?;
            if let Some(child) = removed.child {
                state.directories.remove(&child);
            }
            Ok(())
        })
    }
}

fn directory<'a>(
    state: &'a MemoryState,
    location: &LocationId,
) -> Result<&'a MemoryDirectory, MemoryLocationError> {
    state
        .directories
        .get(location)
        .ok_or(MemoryLocationError::MissingLocation)
}

fn directory_mut<'a>(
    state: &'a mut MemoryState,
    location: &LocationId,
) -> Result<&'a mut MemoryDirectory, MemoryLocationError> {
    state
        .directories
        .get_mut(location)
        .ok_or(MemoryLocationError::MissingLocation)
}

fn node<'a>(
    state: &'a MemoryState,
    location: &LocationId,
    entry: &EntryId,
) -> Result<&'a MemoryNode, MemoryLocationError> {
    if entry.location() != location {
        return Err(MemoryLocationError::ForeignEntry);
    }
    directory(state, location)?
        .entries
        .get(entry)
        .ok_or(MemoryLocationError::MissingEntry)
}

fn ensure_name_available(
    directory: &MemoryDirectory,
    name: &OsStr,
) -> Result<(), MemoryLocationError> {
    if directory
        .entries
        .values()
        .any(|node| node.entry.name() == name)
    {
        Err(MemoryLocationError::Conflict(name.to_owned()))
    } else {
        Ok(())
    }
}

fn validate_name(name: &OsStr) -> Result<(), MemoryLocationError> {
    if name.is_empty() {
        Err(MemoryLocationError::InvalidName(name.to_owned()))
    } else {
        Ok(())
    }
}

#[derive(Debug)]
pub enum MemoryLocationError {
    Identity(IdentityError),
    ForeignLocation,
    ForeignEntry,
    MissingLocation,
    MissingEntry,
    NotDirectory,
    NotFile,
    InvalidName(OsString),
    Conflict(OsString),
}

impl fmt::Display for MemoryLocationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Identity(_) => formatter.write_str("could not create in-memory identity"),
            Self::ForeignLocation => formatter.write_str("location belongs to another provider"),
            Self::ForeignEntry => formatter.write_str("entry belongs to another location"),
            Self::MissingLocation => formatter.write_str("location does not exist"),
            Self::MissingEntry => formatter.write_str("entry does not exist"),
            Self::NotDirectory => formatter.write_str("entry is not a directory"),
            Self::NotFile => formatter.write_str("entry is not a file"),
            Self::InvalidName(name) => write!(formatter, "invalid entry name {:?}", name),
            Self::Conflict(name) => write!(formatter, "entry {:?} already exists", name),
        }
    }
}

impl Error for MemoryLocationError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Identity(source) => Some(source),
            _ => None,
        }
    }
}

struct MemoryReader {
    contents: Vec<u8>,
    offset: usize,
}

impl AsyncRead for MemoryReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _context: &mut Context<'_>,
        buffer: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let count = (self.contents.len() - self.offset).min(buffer.remaining());
        buffer.put_slice(&self.contents[self.offset..self.offset + count]);
        self.offset += count;
        Poll::Ready(Ok(()))
    }
}

#[derive(Default)]
struct MemoryWriter {
    contents: Vec<u8>,
}

impl AsyncWrite for MemoryWriter {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _context: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.contents.extend_from_slice(buffer);
        Poll::Ready(Ok(buffer.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

struct MemoryPendingWrite {
    writer: MemoryWriter,
    adapter: MemoryLocationAdapter,
    location: LocationId,
    name: OsString,
}

impl PendingWrite for MemoryPendingWrite {
    type Error = MemoryLocationError;

    fn writer(&mut self) -> Pin<&mut (dyn AsyncWrite + Send)> {
        let writer: Pin<&mut MemoryWriter> = Pin::new(&mut self.writer);
        writer
    }

    fn commit(
        self: Box<Self>,
        existing: ExistingEntryPolicy,
    ) -> SessionFuture<'static, PublishOutcome<Self::Error>, Self::Error> {
        Box::pin(async move {
            let mut state = self
                .adapter
                .state
                .lock()
                .expect("memory location mutex poisoned");
            let directory = directory_mut(&mut state, &self.location)?;
            let conflict = directory
                .entries
                .iter()
                .find(|(_, node)| node.entry.name() == self.name)
                .map(|(id, _)| id.clone());
            if let Some(conflict) = conflict {
                let existing_entry = directory
                    .entries
                    .get(&conflict)
                    .expect("conflicting entry was found in this directory")
                    .entry
                    .clone();
                if existing == ExistingEntryPolicy::Fail || existing_entry.kind() != EntryKind::File
                {
                    drop(state);
                    return Ok(PublishOutcome::Conflict {
                        existing: existing_entry,
                        pending: self,
                    });
                }
                directory.entries.remove(&conflict);
            }
            let entry = self
                .adapter
                .entry(&self.location, &self.name, EntryKind::File)?;
            directory.entries.insert(
                entry.id().clone(),
                MemoryNode {
                    entry: entry.clone(),
                    contents: Some(self.writer.contents),
                    child: None,
                },
            );
            Ok(PublishOutcome::Published(entry))
        })
    }

    fn abort(self: Box<Self>) -> SessionFuture<'static, (), Self::Error> {
        Box::pin(async { Ok(()) })
    }
}
