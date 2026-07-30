use std::{
    error::Error,
    ffi::{OsStr, OsString},
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::location::{
    Entry, EntryId, EntryKind, ExistingEntryPolicy, LocationId, LocationRuntime, LocationSession,
    Mutation, PublishOutcome, RuntimeSession,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConflictPolicy {
    Fail,
    Skip,
    Replace,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfirmationPolicy {
    Require,
    NotRequired,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Confirmation {
    Confirmed,
    NotConfirmed,
}

#[derive(Clone, Copy, Debug)]
pub struct OperationConfig {
    pub buffer_size: usize,
    pub destructive_confirmation: ConfirmationPolicy,
}

impl OperationConfig {
    pub fn new(buffer_size: usize, destructive_confirmation: ConfirmationPolicy) -> Self {
        Self {
            buffer_size,
            destructive_confirmation,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct CancellationToken(Arc<AtomicBool>);

impl CancellationToken {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Progress {
    pub bytes_transferred: u64,
    pub total_bytes: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OperationEvent {
    Completed,
}

#[derive(Clone, Debug)]
pub struct OperationEngine {
    config: OperationConfig,
}

#[derive(Clone, Debug)]
pub struct CopyRequest {
    entry: EntryId,
    destination: LocationId,
    destination_name: OsString,
    conflict: ConflictPolicy,
    confirmation: Confirmation,
}

impl CopyRequest {
    pub fn new(
        entry: EntryId,
        destination: LocationId,
        destination_name: impl Into<OsString>,
        conflict: ConflictPolicy,
        confirmation: Confirmation,
    ) -> Self {
        Self {
            entry,
            destination,
            destination_name: destination_name.into(),
            conflict,
            confirmation,
        }
    }

    pub fn entry(&self) -> &EntryId {
        &self.entry
    }

    pub fn destination(&self) -> &LocationId {
        &self.destination
    }

    pub fn destination_name(&self) -> &OsStr {
        &self.destination_name
    }

    pub fn conflict(&self) -> ConflictPolicy {
        self.conflict
    }

    pub fn confirmation(&self) -> Confirmation {
        self.confirmation
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CopyDisposition {
    Copied,
    Skipped,
}

#[derive(Clone, Debug)]
pub struct LocationRefresh {
    id: LocationId,
    display_name: OsString,
    entries: Vec<Entry>,
}

impl LocationRefresh {
    pub fn id(&self) -> &LocationId {
        &self.id
    }

    pub fn display_name(&self) -> &OsStr {
        &self.display_name
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }
}

#[derive(Clone, Debug)]
pub struct FileCopyOutcome {
    disposition: CopyDisposition,
    source: LocationRefresh,
    destination: LocationRefresh,
}

impl FileCopyOutcome {
    pub fn disposition(&self) -> CopyDisposition {
        self.disposition
    }

    pub fn source(&self) -> &LocationRefresh {
        &self.source
    }

    pub fn destination(&self) -> &LocationRefresh {
        &self.destination
    }
}

#[derive(Debug)]
pub struct FileCopyFailure {
    operation_error: Option<OperationError>,
    transfer_completed: bool,
    source: Option<LocationRefresh>,
    source_refresh_error: Option<OperationError>,
    destination: Option<LocationRefresh>,
    destination_refresh_error: Option<OperationError>,
}

impl FileCopyFailure {
    pub fn error(&self) -> &OperationError {
        self.operation_error
            .as_ref()
            .or(self.source_refresh_error.as_ref())
            .or(self.destination_refresh_error.as_ref())
            .expect("a copy failure retains at least one cause")
    }

    pub fn transfer_completed(&self) -> bool {
        self.transfer_completed
    }

    pub fn source(&self) -> Option<&LocationRefresh> {
        self.source.as_ref()
    }

    pub fn destination(&self) -> Option<&LocationRefresh> {
        self.destination.as_ref()
    }

    pub fn source_refresh_error(&self) -> Option<&OperationError> {
        self.source_refresh_error.as_ref()
    }

    pub fn destination_refresh_error(&self) -> Option<&OperationError> {
        self.destination_refresh_error.as_ref()
    }

    pub fn into_error(mut self) -> OperationError {
        self.operation_error
            .take()
            .or_else(|| self.source_refresh_error.take())
            .or_else(|| self.destination_refresh_error.take())
            .expect("a copy failure retains at least one cause")
    }
}

impl fmt::Display for FileCopyFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error().fmt(formatter)
    }
}

impl Error for FileCopyFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.error())
    }
}

#[derive(Clone, Debug)]
pub struct FileOperation {
    runtime: LocationRuntime,
    engine: OperationEngine,
}

impl FileOperation {
    pub fn new(runtime: LocationRuntime, config: OperationConfig) -> Result<Self, OperationError> {
        Ok(Self {
            runtime,
            engine: OperationEngine::new(config)?,
        })
    }

    pub async fn copy<F>(
        &self,
        request: &CopyRequest,
        cancellation: &CancellationToken,
        progress: F,
    ) -> Result<FileCopyOutcome, FileCopyFailure>
    where
        F: FnMut(Progress),
    {
        let source = self
            .runtime
            .resolve(request.entry.location())
            .map_err(|source| FileCopyFailure {
                operation_error: Some(OperationError::location("resolve source location", source)),
                transfer_completed: false,
                source: None,
                source_refresh_error: None,
                destination: None,
                destination_refresh_error: None,
            })?;
        let destination = self
            .runtime
            .resolve(&request.destination)
            .map_err(|error| FileCopyFailure {
                operation_error: Some(OperationError::location(
                    "resolve destination location",
                    error,
                )),
                transfer_completed: false,
                source: None,
                source_refresh_error: None,
                destination: None,
                destination_refresh_error: None,
            })?;
        let transfer = self
            .engine
            .copy(
                &source,
                &request.entry,
                &destination,
                &request.destination_name,
                request.conflict,
                request.confirmation,
                cancellation,
                progress,
            )
            .await;
        let source_refresh = refresh(&source).await;
        let destination_refresh = refresh(&destination).await;
        match (transfer, source_refresh, destination_refresh) {
            (Ok(outcome), Ok(source), Ok(destination)) => Ok(FileCopyOutcome {
                disposition: match outcome {
                    CopyOutcome::Copied => CopyDisposition::Copied,
                    CopyOutcome::Skipped => CopyDisposition::Skipped,
                },
                source,
                destination,
            }),
            (Err(error), source, destination) => {
                let (source, source_refresh_error) = refresh_observation(source);
                let (destination, destination_refresh_error) = refresh_observation(destination);
                Err(FileCopyFailure {
                    operation_error: Some(error),
                    transfer_completed: false,
                    source,
                    source_refresh_error,
                    destination,
                    destination_refresh_error,
                })
            }
            (Ok(_), source, destination) => {
                let (source, source_refresh_error) = refresh_observation(source);
                let (destination, destination_refresh_error) = refresh_observation(destination);
                Err(FileCopyFailure {
                    operation_error: None,
                    transfer_completed: true,
                    source,
                    source_refresh_error,
                    destination,
                    destination_refresh_error,
                })
            }
        }
    }
}

fn refresh_observation(
    refresh: Result<LocationRefresh, OperationError>,
) -> (Option<LocationRefresh>, Option<OperationError>) {
    match refresh {
        Ok(refresh) => (Some(refresh), None),
        Err(error) => (None, Some(error)),
    }
}

async fn refresh(session: &RuntimeSession) -> Result<LocationRefresh, OperationError> {
    let entries = session
        .list()
        .await
        .map_err(|source| OperationError::location("refresh location", source))?;
    Ok(LocationRefresh {
        id: session.identity().clone(),
        display_name: session.display_name().to_owned(),
        entries,
    })
}

impl OperationEngine {
    pub fn new(config: OperationConfig) -> Result<Self, OperationError> {
        if config.buffer_size == 0 {
            return Err(OperationError::InvalidBufferSize);
        }
        Ok(Self { config })
    }

    #[allow(clippy::too_many_arguments)]
    async fn copy<S, D, F>(
        &self,
        source: &S,
        entry: &EntryId,
        destination: &D,
        name: &OsStr,
        conflict: ConflictPolicy,
        confirmation: Confirmation,
        cancellation: &CancellationToken,
        progress: F,
    ) -> Result<CopyOutcome, OperationError>
    where
        S: LocationSession,
        D: LocationSession,
        F: FnMut(Progress),
    {
        self.copy_inner(
            source,
            entry,
            destination,
            name,
            conflict,
            confirmation,
            cancellation,
            progress,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn move_entry<S, D, F>(
        &self,
        source: &S,
        entry: &EntryId,
        destination: &D,
        name: &OsStr,
        conflict: ConflictPolicy,
        confirmation: Confirmation,
        cancellation: &CancellationToken,
        progress: F,
    ) -> Result<CopyOutcome, OperationError>
    where
        S: LocationSession,
        D: LocationSession,
        F: FnMut(Progress),
    {
        self.require_confirmation(confirmation)?;
        self.require_capability(source, Mutation::Delete)?;
        let outcome = self
            .copy_inner(
                source,
                entry,
                destination,
                name,
                conflict,
                confirmation,
                cancellation,
                progress,
            )
            .await?;
        if outcome == CopyOutcome::Copied {
            source
                .delete(entry)
                .await
                .map_err(|source| OperationError::location("delete source after copy", source))?;
        }
        Ok(outcome)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn rename<S, F>(
        &self,
        session: &S,
        entry: &EntryId,
        new_name: &OsStr,
        conflict: ConflictPolicy,
        confirmation: Confirmation,
        cancellation: &CancellationToken,
        mut progress: F,
    ) -> Result<RenameOutcome, OperationError>
    where
        S: LocationSession,
        F: FnMut(OperationEvent),
    {
        self.require_capability(session, Mutation::Rename)?;
        if let Some(existing) = session
            .list()
            .await
            .map_err(|source| OperationError::location("check rename conflict", source))?
            .into_iter()
            .find(|candidate| candidate.name() == new_name)
        {
            if existing.id() == entry {
                progress(OperationEvent::Completed);
                return Ok(RenameOutcome::Renamed(existing));
            }
            match conflict {
                ConflictPolicy::Fail => return Err(OperationError::Conflict),
                ConflictPolicy::Skip => return Ok(RenameOutcome::Skipped),
                ConflictPolicy::Replace => self.require_confirmation(confirmation)?,
            }
        }
        self.require_not_cancelled(cancellation)?;
        let renamed = session
            .rename(entry, new_name, existing_entry_policy(conflict))
            .await
            .map_err(|source| OperationError::location("rename", source))?;
        progress(OperationEvent::Completed);
        Ok(RenameOutcome::Renamed(renamed))
    }

    pub async fn create_directory<S, F>(
        &self,
        session: &S,
        name: &OsStr,
        cancellation: &CancellationToken,
        mut progress: F,
    ) -> Result<Entry, OperationError>
    where
        S: LocationSession,
        F: FnMut(OperationEvent),
    {
        self.require_capability(session, Mutation::CreateDirectory)?;
        self.require_not_cancelled(cancellation)?;
        let created = session
            .create_directory(name)
            .await
            .map_err(|source| OperationError::location("create directory", source))?;
        progress(OperationEvent::Completed);
        Ok(created)
    }

    pub async fn delete<S, F>(
        &self,
        session: &S,
        entry: &EntryId,
        confirmation: Confirmation,
        cancellation: &CancellationToken,
        mut progress: F,
    ) -> Result<(), OperationError>
    where
        S: LocationSession,
        F: FnMut(OperationEvent),
    {
        self.require_confirmation(confirmation)?;
        self.require_capability(session, Mutation::Delete)?;
        self.require_not_cancelled(cancellation)?;
        session
            .delete(entry)
            .await
            .map_err(|source| OperationError::location("delete", source))?;
        progress(OperationEvent::Completed);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn copy_inner<S, D, F>(
        &self,
        source: &S,
        entry: &EntryId,
        destination: &D,
        name: &OsStr,
        conflict: ConflictPolicy,
        confirmation: Confirmation,
        cancellation: &CancellationToken,
        mut progress: F,
    ) -> Result<CopyOutcome, OperationError>
    where
        S: LocationSession,
        D: LocationSession,
        F: FnMut(Progress),
    {
        self.require_capability(destination, Mutation::WriteFile)?;
        let metadata = source
            .inspect(entry)
            .await
            .map_err(|source| OperationError::location("inspect source", source))?;
        if metadata.kind() != EntryKind::File {
            return Err(OperationError::UnsupportedEntryKind(metadata.kind()));
        }

        if let Some(existing) = destination
            .list()
            .await
            .map_err(|source| OperationError::location("check destination conflict", source))?
            .into_iter()
            .find(|entry| entry.name() == name)
        {
            match conflict {
                ConflictPolicy::Fail => return Err(OperationError::Conflict),
                ConflictPolicy::Skip => return Ok(CopyOutcome::Skipped),
                ConflictPolicy::Replace => {
                    if existing.kind() != EntryKind::File {
                        return Err(OperationError::Conflict);
                    }
                    self.require_confirmation(confirmation)?;
                }
            }
        }

        self.require_not_cancelled(cancellation)?;
        let mut reader = source
            .open_read(entry)
            .await
            .map_err(|source| OperationError::location("open source", source))?;
        let mut pending = destination
            .begin_write(name)
            .await
            .map_err(|source| OperationError::location("create temporary output", source))?;
        let transfer = async {
            let mut buffer = vec![0; self.config.buffer_size];
            let mut transferred = 0_u64;
            loop {
                if cancellation.is_cancelled() {
                    return Err(OperationError::Cancelled);
                }
                let read = reader
                    .read(&mut buffer)
                    .await
                    .map_err(|source| OperationError::io("read source", source))?;
                if read == 0 {
                    break;
                }
                pending
                    .writer()
                    .write_all(&buffer[..read])
                    .await
                    .map_err(|source| OperationError::io("write temporary output", source))?;
                transferred += read as u64;
                progress(Progress {
                    bytes_transferred: transferred,
                    total_bytes: metadata.len(),
                });
            }
            if transferred != metadata.len() {
                return Err(OperationError::VerificationFailed {
                    expected: metadata.len(),
                    actual: transferred,
                });
            }
            Ok(transferred)
        }
        .await;

        let transferred = match transfer {
            Ok(transferred) => transferred,
            Err(error) => {
                return match pending.abort().await {
                    Ok(()) => Err(error),
                    Err(cleanup) => Err(OperationError::Cleanup {
                        operation: Box::new(error),
                        cleanup: Box::new(cleanup),
                    }),
                };
            }
        };
        let publish_policy = match conflict {
            ConflictPolicy::Replace
                if self.config.destructive_confirmation == ConfirmationPolicy::NotRequired
                    || confirmation == Confirmation::Confirmed =>
            {
                ExistingEntryPolicy::Replace
            }
            ConflictPolicy::Fail | ConflictPolicy::Skip | ConflictPolicy::Replace => {
                ExistingEntryPolicy::Fail
            }
        };
        let publish = pending
            .commit(publish_policy)
            .await
            .map_err(|source| OperationError::location("publish output", source))?;
        let output = match publish {
            PublishOutcome::Published(output) => output,
            PublishOutcome::Conflict(existing) => {
                return match conflict {
                    ConflictPolicy::Fail => Err(OperationError::Conflict),
                    ConflictPolicy::Skip => Ok(CopyOutcome::Skipped),
                    ConflictPolicy::Replace if existing.kind() != EntryKind::File => {
                        Err(OperationError::Conflict)
                    }
                    ConflictPolicy::Replace => {
                        self.require_confirmation(confirmation)?;
                        unreachable!("confirmed replacement publishes through the replace policy")
                    }
                };
            }
        };
        let output_metadata = match destination.inspect(output.id()).await {
            Ok(metadata) => metadata,
            Err(source) => {
                let error = OperationError::location("verify output", source);
                return Err(clean_up_committed_output(destination, output.id(), error).await);
            }
        };
        if output_metadata.len() != transferred {
            let verification = OperationError::VerificationFailed {
                expected: transferred,
                actual: output_metadata.len(),
            };
            return Err(clean_up_committed_output(destination, output.id(), verification).await);
        }
        Ok(CopyOutcome::Copied)
    }

    fn require_confirmation(&self, confirmation: Confirmation) -> Result<(), OperationError> {
        if self.config.destructive_confirmation == ConfirmationPolicy::Require
            && confirmation != Confirmation::Confirmed
        {
            return Err(OperationError::ConfirmationRequired);
        }
        Ok(())
    }

    fn require_capability<S: LocationSession>(
        &self,
        session: &S,
        mutation: Mutation,
    ) -> Result<(), OperationError> {
        if !session.capabilities().supports(mutation) {
            return Err(OperationError::UnsupportedCapability(mutation));
        }
        Ok(())
    }

    fn require_not_cancelled(
        &self,
        cancellation: &CancellationToken,
    ) -> Result<(), OperationError> {
        if cancellation.is_cancelled() {
            return Err(OperationError::Cancelled);
        }
        Ok(())
    }
}

fn existing_entry_policy(conflict: ConflictPolicy) -> ExistingEntryPolicy {
    match conflict {
        ConflictPolicy::Replace => ExistingEntryPolicy::Replace,
        ConflictPolicy::Fail | ConflictPolicy::Skip => ExistingEntryPolicy::Fail,
    }
}

async fn clean_up_committed_output<D: LocationSession>(
    destination: &D,
    output: &EntryId,
    operation: OperationError,
) -> OperationError {
    match destination.delete(output).await {
        Ok(()) => operation,
        Err(cleanup) => OperationError::Cleanup {
            operation: Box::new(operation),
            cleanup: Box::new(cleanup),
        },
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CopyOutcome {
    Copied,
    Skipped,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RenameOutcome {
    Renamed(Entry),
    Skipped,
}

#[derive(Debug)]
pub enum OperationError {
    InvalidBufferSize,
    UnsupportedCapability(Mutation),
    UnsupportedEntryKind(EntryKind),
    ConfirmationRequired,
    Conflict,
    Cancelled,
    VerificationFailed {
        expected: u64,
        actual: u64,
    },
    Io {
        operation: &'static str,
        source: std::io::Error,
    },
    Location {
        operation: &'static str,
        source: Box<dyn Error + Send + Sync>,
    },
    Cleanup {
        operation: Box<OperationError>,
        cleanup: Box<dyn Error + Send + Sync>,
    },
}

impl OperationError {
    fn io(operation: &'static str, source: std::io::Error) -> Self {
        Self::Io { operation, source }
    }

    fn location(operation: &'static str, source: impl Error + Send + Sync + 'static) -> Self {
        Self::Location {
            operation,
            source: Box::new(source),
        }
    }
}

impl fmt::Display for OperationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBufferSize => {
                formatter.write_str("operation buffer size must be non-zero")
            }
            Self::UnsupportedCapability(mutation) => {
                write!(formatter, "location does not support {mutation:?}")
            }
            Self::UnsupportedEntryKind(kind) => {
                write!(formatter, "copying {kind:?} entries is not supported")
            }
            Self::ConfirmationRequired => {
                formatter.write_str("destructive operation requires confirmation")
            }
            Self::Conflict => formatter.write_str("destination entry already exists"),
            Self::Cancelled => formatter.write_str("file operation was cancelled"),
            Self::VerificationFailed { expected, actual } => {
                write!(
                    formatter,
                    "copy verification failed: expected {expected} bytes, found {actual}"
                )
            }
            Self::Io { operation, .. } | Self::Location { operation, .. } => {
                write!(formatter, "failed to {operation}")
            }
            Self::Cleanup { operation, cleanup } => {
                write!(
                    formatter,
                    "{operation}; output cleanup also failed: {cleanup}"
                )
            }
        }
    }
}

impl Error for OperationError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Location { source, .. } => Some(source.as_ref()),
            Self::Cleanup { operation, .. } => Some(operation.as_ref()),
            _ => None,
        }
    }
}
