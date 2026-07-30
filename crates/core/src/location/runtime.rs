use std::{collections::HashMap, error::Error, ffi::OsStr, fmt, path::Path, sync::Arc};

use super::{
    Capabilities, Entry, EntryId, EntryMetadata, EntryReader, ExistingEntryPolicy, LocationId,
    LocationSession, PendingWrite, ProviderId, PublishOutcome, SessionFuture, local::LocalLocation,
};

pub trait LocationAdapter: Send + Sync + 'static {
    fn provider(&self) -> &ProviderId;
    fn resolve(&self, location: &LocationId) -> Result<RuntimeSession, RuntimeError>;
    fn open_entry(
        &self,
        location: &LocationId,
        entry: &EntryId,
    ) -> Result<RuntimeSession, RuntimeError>;
}

#[derive(Clone)]
pub struct LocationRuntime {
    adapters: HashMap<ProviderId, Arc<dyn LocationAdapter>>,
}

impl fmt::Debug for LocationRuntime {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LocationRuntime")
            .field("adapter_count", &self.adapters.len())
            .finish()
    }
}

impl Default for LocationRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl LocationRuntime {
    pub fn new() -> Self {
        let local = LocalAdapter;
        let mut adapters: HashMap<ProviderId, Arc<dyn LocationAdapter>> = HashMap::new();
        adapters.insert(local.provider().clone(), Arc::new(local));
        Self { adapters }
    }

    pub fn with_adapter<A>(mut self, adapter: A) -> Result<Self, RuntimeError>
    where
        A: LocationAdapter,
    {
        self.register(adapter)?;
        Ok(self)
    }

    pub fn register<A>(&mut self, adapter: A) -> Result<(), RuntimeError>
    where
        A: LocationAdapter,
    {
        let provider = adapter.provider().clone();
        if self.adapters.contains_key(&provider) {
            return Err(RuntimeError::DuplicateProvider {
                provider: provider.as_str().to_owned(),
            });
        }
        self.adapters.insert(provider, Arc::new(adapter));
        Ok(())
    }

    pub fn resolve(&self, location: &LocationId) -> Result<RuntimeSession, RuntimeError> {
        self.adapter(location.provider())?.resolve(location)
    }

    pub fn open_local(&self, path: impl AsRef<Path>) -> Result<RuntimeSession, RuntimeError> {
        let location = LocalLocation::new(path.as_ref())
            .map_err(|source| RuntimeError::adapter("local", "open location", source))?;
        self.resolve(location.identity())
    }

    pub fn open_entry(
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
        self.adapter(location.provider())?
            .open_entry(location, entry)
    }

    fn adapter(&self, provider: &ProviderId) -> Result<&dyn LocationAdapter, RuntimeError> {
        if let Some(adapter) = self.adapters.get(provider) {
            return Ok(adapter.as_ref());
        }
        if self
            .adapters
            .keys()
            .any(|registered| registered.as_str() == provider.as_str())
        {
            Err(RuntimeError::MismatchedProviderIdentity {
                provider: provider.as_str().to_owned(),
            })
        } else {
            Err(RuntimeError::UnknownProvider {
                provider: provider.as_str().to_owned(),
            })
        }
    }
}

#[derive(Debug)]
pub enum RuntimeError {
    UnknownProvider {
        provider: String,
    },
    DuplicateProvider {
        provider: String,
    },
    MismatchedProviderIdentity {
        provider: String,
    },
    MismatchedLocation {
        expected_provider: String,
        actual_provider: String,
    },
    Adapter {
        provider: String,
        operation: &'static str,
        source: Box<dyn Error + Send + Sync>,
    },
}

impl RuntimeError {
    pub fn adapter(
        provider: impl Into<String>,
        operation: &'static str,
        source: impl Error + Send + Sync + 'static,
    ) -> Self {
        Self::Adapter {
            provider: provider.into(),
            operation,
            source: Box::new(source),
        }
    }
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownProvider { provider } => {
                write!(
                    formatter,
                    "no location adapter is registered for provider '{provider}'"
                )
            }
            Self::DuplicateProvider { provider } => {
                write!(
                    formatter,
                    "a location adapter is already registered for '{provider}'"
                )
            }
            Self::MismatchedProviderIdentity { provider } => write!(
                formatter,
                "location provider identity does not match registered provider '{provider}'"
            ),
            Self::MismatchedLocation {
                expected_provider,
                actual_provider,
            } => write!(
                formatter,
                "entry belongs to provider '{actual_provider}', not '{expected_provider}'"
            ),
            Self::Adapter {
                provider,
                operation,
                ..
            } => write!(formatter, "provider '{provider}' could not {operation}"),
        }
    }
}

impl Error for RuntimeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Adapter { source, .. } => Some(source.as_ref()),
            _ => None,
        }
    }
}

pub struct RuntimeSession {
    inner: Box<dyn LocationSession<Error = RuntimeError> + Send + Sync>,
}

impl fmt::Debug for RuntimeSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RuntimeSession")
            .field("identity", self.identity())
            .field("display_name", &self.display_name())
            .finish()
    }
}

impl RuntimeSession {
    pub fn new<S>(session: S) -> Self
    where
        S: LocationSession + Send + Sync + 'static,
    {
        Self {
            inner: Box::new(ErasedSession(session)),
        }
    }
}

impl LocationSession for RuntimeSession {
    type Error = RuntimeError;

    fn identity(&self) -> &LocationId {
        self.inner.identity()
    }

    fn display_name(&self) -> &OsStr {
        self.inner.display_name()
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    fn list(&self) -> SessionFuture<'_, Vec<Entry>, Self::Error> {
        self.inner.list()
    }

    fn inspect<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, EntryMetadata, Self::Error> {
        self.inner.inspect(entry)
    }

    fn open_read<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, EntryReader, Self::Error> {
        self.inner.open_read(entry)
    }

    fn begin_write<'a>(
        &'a self,
        name: &'a OsStr,
    ) -> SessionFuture<'a, Box<dyn PendingWrite<Error = Self::Error>>, Self::Error> {
        self.inner.begin_write(name)
    }

    fn create_directory<'a>(&'a self, name: &'a OsStr) -> SessionFuture<'a, Entry, Self::Error> {
        self.inner.create_directory(name)
    }

    fn rename<'a>(
        &'a self,
        entry: &'a EntryId,
        new_name: &'a OsStr,
        existing: ExistingEntryPolicy,
    ) -> SessionFuture<'a, Entry, Self::Error> {
        self.inner.rename(entry, new_name, existing)
    }

    fn delete<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, (), Self::Error> {
        self.inner.delete(entry)
    }
}

struct ErasedSession<S>(S);

impl<S> LocationSession for ErasedSession<S>
where
    S: LocationSession + Send + Sync + 'static,
{
    type Error = RuntimeError;

    fn identity(&self) -> &LocationId {
        self.0.identity()
    }

    fn display_name(&self) -> &OsStr {
        self.0.display_name()
    }

    fn capabilities(&self) -> Capabilities {
        self.0.capabilities()
    }

    fn list(&self) -> SessionFuture<'_, Vec<Entry>, Self::Error> {
        let provider = self.0.identity().provider().as_str().to_owned();
        Box::pin(async move {
            self.0
                .list()
                .await
                .map_err(|source| RuntimeError::adapter(provider, "list location", source))
        })
    }

    fn inspect<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, EntryMetadata, Self::Error> {
        let provider = self.0.identity().provider().as_str().to_owned();
        Box::pin(async move {
            self.0
                .inspect(entry)
                .await
                .map_err(|source| RuntimeError::adapter(provider, "inspect entry", source))
        })
    }

    fn open_read<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, EntryReader, Self::Error> {
        let provider = self.0.identity().provider().as_str().to_owned();
        Box::pin(async move {
            self.0
                .open_read(entry)
                .await
                .map_err(|source| RuntimeError::adapter(provider, "open entry for reading", source))
        })
    }

    fn begin_write<'a>(
        &'a self,
        name: &'a OsStr,
    ) -> SessionFuture<'a, Box<dyn PendingWrite<Error = Self::Error>>, Self::Error> {
        let provider = self.0.identity().provider().as_str().to_owned();
        Box::pin(async move {
            let pending = self.0.begin_write(name).await.map_err(|source| {
                RuntimeError::adapter(provider.clone(), "begin writing", source)
            })?;
            Ok(Box::new(ErasedPendingWrite { pending, provider })
                as Box<dyn PendingWrite<Error = RuntimeError>>)
        })
    }

    fn create_directory<'a>(&'a self, name: &'a OsStr) -> SessionFuture<'a, Entry, Self::Error> {
        let provider = self.0.identity().provider().as_str().to_owned();
        Box::pin(async move {
            self.0
                .create_directory(name)
                .await
                .map_err(|source| RuntimeError::adapter(provider, "create directory", source))
        })
    }

    fn rename<'a>(
        &'a self,
        entry: &'a EntryId,
        new_name: &'a OsStr,
        existing: ExistingEntryPolicy,
    ) -> SessionFuture<'a, Entry, Self::Error> {
        let provider = self.0.identity().provider().as_str().to_owned();
        Box::pin(async move {
            self.0
                .rename(entry, new_name, existing)
                .await
                .map_err(|source| RuntimeError::adapter(provider, "rename entry", source))
        })
    }

    fn delete<'a>(&'a self, entry: &'a EntryId) -> SessionFuture<'a, (), Self::Error> {
        let provider = self.0.identity().provider().as_str().to_owned();
        Box::pin(async move {
            self.0
                .delete(entry)
                .await
                .map_err(|source| RuntimeError::adapter(provider, "delete entry", source))
        })
    }
}

struct ErasedPendingWrite<P>
where
    P: PendingWrite + ?Sized,
{
    pending: Box<P>,
    provider: String,
}

impl<P> PendingWrite for ErasedPendingWrite<P>
where
    P: PendingWrite + ?Sized + 'static,
{
    type Error = RuntimeError;

    fn writer(&mut self) -> std::pin::Pin<&mut (dyn tokio::io::AsyncWrite + Send)> {
        self.pending.writer()
    }

    fn commit(
        self: Box<Self>,
        existing: ExistingEntryPolicy,
    ) -> SessionFuture<'static, PublishOutcome<Self::Error>, Self::Error> {
        let Self { pending, provider } = *self;
        Box::pin(async move {
            let outcome = pending.commit(existing).await.map_err(|source| {
                RuntimeError::adapter(provider.clone(), "publish output", source)
            })?;
            Ok(match outcome {
                PublishOutcome::Published(entry) => PublishOutcome::Published(entry),
                PublishOutcome::Conflict { existing, pending } => PublishOutcome::Conflict {
                    existing,
                    pending: Box::new(ErasedPendingWrite { pending, provider }),
                },
            })
        })
    }

    fn abort(self: Box<Self>) -> SessionFuture<'static, (), Self::Error> {
        let Self { pending, provider } = *self;
        Box::pin(async move {
            pending
                .abort()
                .await
                .map_err(|source| RuntimeError::adapter(provider, "abort output", source))
        })
    }
}

#[derive(Clone, Copy)]
struct LocalAdapter;

impl LocationAdapter for LocalAdapter {
    fn provider(&self) -> &ProviderId {
        // The local provider has a stable namespace so identities remain
        // reconstructible across process-local runtime instances.
        static PROVIDER: std::sync::OnceLock<ProviderId> = std::sync::OnceLock::new();
        PROVIDER.get_or_init(|| super::IdentityFactory::local().provider().clone())
    }

    fn resolve(&self, location: &LocationId) -> Result<RuntimeSession, RuntimeError> {
        LocalLocation::from_identity(location)
            .map(RuntimeSession::new)
            .map_err(|source| RuntimeError::adapter("local", "resolve location", source))
    }

    fn open_entry(
        &self,
        location: &LocationId,
        entry: &EntryId,
    ) -> Result<RuntimeSession, RuntimeError> {
        let source = LocalLocation::from_identity(location)
            .map_err(|error| RuntimeError::adapter("local", "resolve location", error))?;
        source
            .open_entry(entry)
            .map(RuntimeSession::new)
            .map_err(|error| RuntimeError::adapter("local", "open entry", error))
    }
}
