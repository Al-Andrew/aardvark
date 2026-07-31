use std::{
    error::Error,
    ffi::{OsStr, OsString},
    fmt,
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;

pub mod local;
pub mod memory;
mod runtime;

pub use runtime::{
    AdapterFailureKind, ExternalEntry, LocationAdapter, LocationRuntime, RuntimeError,
    RuntimeSession,
};

pub type SessionFuture<'a, T, E> = Pin<Box<dyn Future<Output = Result<T, E>> + Send + 'a>>;
pub type EntryReader = Pin<Box<dyn AsyncRead + Send>>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TransferProgress {
    pub bytes_transferred: u64,
    pub total_bytes: Option<u64>,
}

#[derive(Clone)]
pub struct TransferContext {
    cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    progress: mpsc::UnboundedSender<TransferProgress>,
}

impl TransferContext {
    pub fn new(
        cancelled: impl Fn() -> bool + Send + Sync + 'static,
        progress: mpsc::UnboundedSender<TransferProgress>,
    ) -> Self {
        Self {
            cancelled: Arc::new(cancelled),
            progress,
        }
    }

    pub fn is_cancelled(&self) -> bool {
        (self.cancelled)()
    }

    pub fn report(&self, progress: TransferProgress) {
        let _ = self.progress.send(progress);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExistingEntryPolicy {
    Fail,
    Replace,
}

pub enum PublishOutcome<E>
where
    E: Error + Send + Sync + 'static,
{
    Published(Entry),
    Conflict {
        existing: Entry,
        pending: Box<dyn PendingWrite<Error = E>>,
    },
}

/// A staged output that owns its unpublished resources.
///
/// Implementations must discard unpublished resources when dropped. [`PendingWrite::abort`]
/// additionally reports cleanup failures when the caller can await them.
pub trait PendingWrite: Send {
    type Error: Error + Send + Sync + 'static;

    fn writer(&mut self) -> Pin<&mut (dyn AsyncWrite + Send)>;
    fn commit(
        self: Box<Self>,
        existing: ExistingEntryPolicy,
    ) -> SessionFuture<'static, PublishOutcome<Self::Error>, Self::Error>;
    fn abort(self: Box<Self>) -> SessionFuture<'static, (), Self::Error>;
}

#[derive(Clone, Eq, Hash, PartialEq)]
pub struct ProviderId {
    name: Arc<str>,
    namespace: u64,
}

impl ProviderId {
    pub fn as_str(&self) -> &str {
        &self.name
    }
}

impl fmt::Debug for ProviderId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("ProviderId")
            .field(&self.name)
            .finish()
    }
}

#[derive(Clone, Eq, Hash, PartialEq)]
enum OpaqueKey {
    Bytes(Vec<u8>),
    #[cfg(windows)]
    WindowsWide(Vec<u16>),
}

#[derive(Clone, Eq, Hash, PartialEq)]
pub struct LocationId {
    provider: ProviderId,
    key: OpaqueKey,
}

impl LocationId {
    pub fn provider(&self) -> &ProviderId {
        &self.provider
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
    key: OpaqueKey,
}

impl EntryId {
    pub fn location(&self) -> &LocationId {
        &self.location
    }

    pub(super) fn native_key(&self) -> OsString {
        native_os_string(&self.key)
    }
}

impl fmt::Debug for EntryId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_tuple("EntryId").field(&"..").finish()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IdentityError {
    EmptyProvider,
    ForeignLocation,
}

impl fmt::Display for IdentityError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyProvider => formatter.write_str("provider identity cannot be empty"),
            Self::ForeignLocation => {
                formatter.write_str("location identity belongs to a different provider")
            }
        }
    }
}

impl Error for IdentityError {}

#[derive(Clone, Debug)]
pub struct IdentityFactory {
    provider: ProviderId,
}

impl IdentityFactory {
    pub fn new(provider: impl Into<String>) -> Result<Self, IdentityError> {
        static NEXT_NAMESPACE: AtomicU64 = AtomicU64::new(1);

        let provider = provider.into();
        if provider.is_empty() {
            return Err(IdentityError::EmptyProvider);
        }
        Ok(Self {
            provider: ProviderId {
                name: Arc::from(provider),
                namespace: NEXT_NAMESPACE.fetch_add(1, Ordering::Relaxed),
            },
        })
    }

    pub fn provider(&self) -> &ProviderId {
        &self.provider
    }

    pub fn location_from_bytes(&self, key: impl Into<Vec<u8>>) -> LocationId {
        self.location(OpaqueKey::Bytes(key.into()))
    }

    pub fn location_from_native(&self, key: &OsStr) -> LocationId {
        self.location(native_key(key))
    }

    pub fn entry_from_bytes(
        &self,
        location: &LocationId,
        key: impl Into<Vec<u8>>,
        name: OsString,
        kind: EntryKind,
    ) -> Result<Entry, IdentityError> {
        self.entry(location, OpaqueKey::Bytes(key.into()), name, kind)
    }

    pub fn entry_from_native(
        &self,
        location: &LocationId,
        key: &OsStr,
        name: OsString,
        kind: EntryKind,
    ) -> Result<Entry, IdentityError> {
        self.entry(location, native_key(key), name, kind)
    }

    fn location(&self, key: OpaqueKey) -> LocationId {
        LocationId {
            provider: self.provider.clone(),
            key,
        }
    }

    fn entry(
        &self,
        location: &LocationId,
        key: OpaqueKey,
        name: OsString,
        kind: EntryKind,
    ) -> Result<Entry, IdentityError> {
        if location.provider != self.provider {
            return Err(IdentityError::ForeignLocation);
        }
        Ok(Entry {
            id: EntryId {
                location: location.clone(),
                key,
            },
            name,
            kind,
            browsable: kind == EntryKind::Directory,
        })
    }

    pub(super) fn local() -> Self {
        Self {
            provider: ProviderId {
                name: Arc::from("local"),
                namespace: 0,
            },
        }
    }
}

#[cfg(unix)]
fn native_key(value: &OsStr) -> OpaqueKey {
    use std::os::unix::ffi::OsStrExt;

    OpaqueKey::Bytes(value.as_bytes().to_vec())
}

#[cfg(windows)]
fn native_key(value: &OsStr) -> OpaqueKey {
    use std::os::windows::ffi::OsStrExt;

    OpaqueKey::WindowsWide(value.encode_wide().collect())
}

#[cfg(unix)]
fn native_os_string(key: &OpaqueKey) -> OsString {
    use std::os::unix::ffi::OsStringExt;

    match key {
        OpaqueKey::Bytes(bytes) => OsString::from_vec(bytes.clone()),
    }
}

#[cfg(windows)]
fn native_os_string(key: &OpaqueKey) -> OsString {
    use std::os::windows::ffi::OsStringExt;

    match key {
        OpaqueKey::WindowsWide(wide) => OsString::from_wide(wide),
        OpaqueKey::Bytes(_) => {
            unreachable!("byte identity used by a Windows local provider")
        }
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
    browsable: bool,
}

impl Entry {
    pub fn id(&self) -> &EntryId {
        &self.id
    }

    pub fn name(&self) -> &OsStr {
        &self.name
    }

    pub fn kind(&self) -> EntryKind {
        self.kind
    }

    pub fn is_browsable(&self) -> bool {
        self.browsable
    }

    pub(super) fn mark_browsable(&mut self) {
        self.browsable = true;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EntryMetadata {
    kind: EntryKind,
    len: u64,
}

impl EntryMetadata {
    pub fn new(kind: EntryKind, len: u64) -> Self {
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
    /// Publish a staged file without replacing an entry created concurrently.
    WriteFileNoReplace,
    Rename,
    Delete,
    ServerSideCopy,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Capabilities(u8);

impl Capabilities {
    const CREATE_DIRECTORY: u8 = 1 << 0;
    const WRITE_FILE: u8 = 1 << 1;
    const WRITE_FILE_NO_REPLACE: u8 = 1 << 2;
    const RENAME: u8 = 1 << 3;
    const DELETE: u8 = 1 << 4;
    const SERVER_SIDE_COPY: u8 = 1 << 5;

    pub const READ_ONLY: Self = Self(0);

    pub const LOCAL: Self = Self(
        Self::CREATE_DIRECTORY
            | Self::WRITE_FILE
            | Self::WRITE_FILE_NO_REPLACE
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
        Mutation::WriteFileNoReplace => Capabilities::WRITE_FILE_NO_REPLACE,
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
    fn open_read<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, EntryReader, Self::Error>;
    fn open_read_controlled<'a>(
        &'a self,
        entry: &'a EntryId,
        _context: TransferContext,
    ) -> SessionFuture<'a, EntryReader, Self::Error> {
        self.open_read(entry)
    }
    fn begin_write<'a>(
        &'a self,
        name: &'a OsStr,
    ) -> SessionFuture<'a, Box<dyn PendingWrite<Error = Self::Error>>, Self::Error>;
    fn begin_write_controlled<'a>(
        &'a self,
        name: &'a OsStr,
        _context: TransferContext,
    ) -> SessionFuture<'a, Box<dyn PendingWrite<Error = Self::Error>>, Self::Error> {
        self.begin_write(name)
    }
    fn reports_read_progress(&self) -> bool {
        false
    }
    fn reports_write_progress(&self) -> bool {
        false
    }
    fn create_directory<'a>(&'a self, name: &'a OsStr) -> SessionFuture<'a, Entry, Self::Error>;
    fn rename<'a>(
        &'a self,
        entry: &'a EntryId,
        new_name: &'a OsStr,
        existing: ExistingEntryPolicy,
    ) -> SessionFuture<'a, Entry, Self::Error>;
    fn delete<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, (), Self::Error>;
}
