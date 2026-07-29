use std::{
    error::Error,
    ffi::OsStr,
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::location::{Entry, EntryId, EntryKind, ExistingEntryPolicy, LocationSession, Mutation};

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

impl OperationEngine {
    pub fn new(config: OperationConfig) -> Result<Self, OperationError> {
        if config.buffer_size == 0 {
            return Err(OperationError::InvalidBufferSize);
        }
        Ok(Self { config })
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn copy<S, D, F>(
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
        let output = pending
            .commit(existing_entry_policy(conflict))
            .await
            .map_err(|source| OperationError::location("publish output", source))?;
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
