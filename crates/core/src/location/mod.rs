use std::{
    error::Error,
    ffi::{OsStr, OsString},
    fmt,
    future::Future,
    path::PathBuf,
    pin::Pin,
};

pub mod local;

pub type SessionFuture<'a, T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'a>>;

#[derive(Clone, Eq, Hash, PartialEq)]
pub struct LocationId(PathBuf);

impl LocationId {
    pub(super) fn local(path: PathBuf) -> Self {
        Self(path)
    }
}

impl fmt::Debug for LocationId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_tuple("LocationId").field(&"..").finish()
    }
}

#[derive(Clone, Eq, Hash, PartialEq)]
pub struct EntryId {
    location: LocationId,
    native_path: PathBuf,
}

impl EntryId {
    pub(super) fn local(location: LocationId, native_path: PathBuf) -> Self {
        Self {
            location,
            native_path,
        }
    }
}

impl fmt::Debug for EntryId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_tuple("EntryId").field(&"..").finish()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryKind {
    File,
    Directory,
    Symlink,
    Other,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    id: EntryId,
    name: OsString,
    kind: EntryKind,
}

impl Entry {
    pub(super) fn new(id: EntryId, name: OsString, kind: EntryKind) -> Self {
        Self { id, name, kind }
    }

    pub fn id(&self) -> &EntryId {
        &self.id
    }

    pub fn name(&self) -> &OsStr {
        &self.name
    }

    pub fn kind(&self) -> EntryKind {
        self.kind
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EntryMetadata {
    kind: EntryKind,
    len: u64,
}

impl EntryMetadata {
    pub(super) fn new(kind: EntryKind, len: u64) -> Self {
        Self { kind, len }
    }

    pub fn kind(self) -> EntryKind {
        self.kind
    }

    pub fn len(self) -> u64 {
        self.len
    }

    pub fn is_empty(self) -> bool {
        self.len == 0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mutation {
    CreateDirectory,
    WriteFile,
    Rename,
    Delete,
    ServerSideCopy,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Capabilities(u8);

impl Capabilities {
    const CREATE_DIRECTORY: u8 = 1 << 0;
    const WRITE_FILE: u8 = 1 << 1;
    const RENAME: u8 = 1 << 2;
    const DELETE: u8 = 1 << 3;
    const SERVER_SIDE_COPY: u8 = 1 << 4;

    pub const READ_ONLY: Self = Self(0);

    pub const LOCAL: Self = Self(
        Self::CREATE_DIRECTORY
            | Self::WRITE_FILE
            | Self::RENAME
            | Self::DELETE
            | Self::SERVER_SIDE_COPY,
    );

    pub const fn none() -> Self {
        Self::READ_ONLY
    }

    pub const fn with(self, mutation: Mutation) -> Self {
        Self(self.0 | mutation_flag(mutation))
    }

    pub const fn supports(self, mutation: Mutation) -> bool {
        self.0 & mutation_flag(mutation) != 0
    }
}

const fn mutation_flag(mutation: Mutation) -> u8 {
    match mutation {
        Mutation::CreateDirectory => Capabilities::CREATE_DIRECTORY,
        Mutation::WriteFile => Capabilities::WRITE_FILE,
        Mutation::Rename => Capabilities::RENAME,
        Mutation::Delete => Capabilities::DELETE,
        Mutation::ServerSideCopy => Capabilities::SERVER_SIDE_COPY,
    }
}

pub trait LocationSession {
    type Error: Error + Send + Sync + 'static;

    fn identity(&self) -> &LocationId;
    fn display_name(&self) -> &OsStr;
    fn capabilities(&self) -> Capabilities;
    fn list(&self) -> SessionFuture<'_, Vec<Entry>, Self::Error>;
    fn inspect<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, EntryMetadata, Self::Error>;
}
