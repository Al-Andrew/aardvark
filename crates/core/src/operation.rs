use std::{
    error::Error,
    ffi::{OsStr, OsString},
    fmt,
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::location::{
    Entry, EntryId, EntryKind, ExistingEntryPolicy, LocationId, LocationRuntime, LocationSession,
    Mutation, PendingWrite, PublishOutcome, RuntimeError, RuntimeSession, TransferContext,
    TransferProgress,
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileOperationKind {
    Copy,
    Move,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileOperationEntry {
    id: EntryId,
    name: OsString,
}

impl FileOperationEntry {
    pub fn new(id: EntryId, name: impl Into<OsString>) -> Self {
        Self {
            id,
            name: name.into(),
        }
    }

    pub fn id(&self) -> &EntryId {
        &self.id
    }

    pub fn name(&self) -> &OsStr {
        &self.name
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileOperationRequest {
    kind: FileOperationKind,
    destination: LocationId,
    entries: Vec<FileOperationEntry>,
}

impl FileOperationRequest {
    pub fn new(
        kind: FileOperationKind,
        entries: Vec<FileOperationEntry>,
        destination: LocationId,
    ) -> Self {
        Self {
            kind,
            destination,
            entries,
        }
    }

    pub fn kind(&self) -> FileOperationKind {
        self.kind
    }

    pub fn destination(&self) -> &LocationId {
        &self.destination
    }

    pub fn entries(&self) -> &[FileOperationEntry] {
        &self.entries
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FileOperationPrompt {
    ConfirmMove { entries: usize },
    ResolveConflict { name: OsString },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileOperationDecision {
    Confirm,
    Skip,
    Cancel,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileOperationFailureKind {
    Conflict,
    Cancelled,
    Unsupported,
    Verification,
    UnknownProvider,
    MismatchedProviderIdentity,
    Io,
}

#[derive(Clone, Debug)]
pub struct FileOperationFailure {
    kind: FileOperationFailureKind,
    summary: String,
    entry: FileOperationEntry,
    destination: LocationId,
    source_name: OsString,
    destination_name: OsString,
    error: Arc<OperationError>,
    source_refresh_error: Option<Arc<OperationError>>,
    destination_refresh_error: Option<Arc<OperationError>>,
}

impl FileOperationFailure {
    pub fn kind(&self) -> FileOperationFailureKind {
        self.kind
    }

    pub fn summary(&self) -> &str {
        &self.summary
    }

    pub fn entry(&self) -> &FileOperationEntry {
        &self.entry
    }

    pub fn destination(&self) -> &LocationId {
        &self.destination
    }

    pub fn source_name(&self) -> &OsStr {
        &self.source_name
    }

    pub fn source_location_name(&self) -> &OsStr {
        self.source_name()
    }

    pub fn destination_name(&self) -> &OsStr {
        &self.destination_name
    }

    pub fn destination_location_name(&self) -> &OsStr {
        self.destination_name()
    }

    pub fn destination_entry_name(&self) -> &OsStr {
        self.entry.name()
    }

    pub fn error(&self) -> &OperationError {
        &self.error
    }

    pub fn source_refresh_error(&self) -> Option<&OperationError> {
        self.source_refresh_error.as_deref()
    }

    pub fn destination_refresh_error(&self) -> Option<&OperationError> {
        self.destination_refresh_error.as_deref()
    }
}

impl fmt::Display for FileOperationFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.summary)
    }
}

impl Error for FileOperationFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.error.as_ref())
    }
}

#[derive(Clone, Debug)]
pub enum FileOperationUpdate {
    Prompt(FileOperationPrompt),
    Progress {
        entry: EntryId,
        progress: Progress,
    },
    Completed {
        source: LocationRefresh,
        destination: LocationRefresh,
        skipped: usize,
    },
    Failed(FileOperationFailure),
    Cancelled,
}

pub trait FileOperationInteraction {
    fn update(&mut self, update: FileOperationUpdate);

    fn decide<'a>(
        &'a mut self,
        prompt: &'a FileOperationPrompt,
    ) -> Pin<Box<dyn Future<Output = FileOperationDecision> + Send + 'a>>;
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
pub struct MoveEntry {
    entry: EntryId,
    destination_name: OsString,
}

impl MoveEntry {
    pub fn new(entry: EntryId, destination_name: impl Into<OsString>) -> Self {
        Self {
            entry,
            destination_name: destination_name.into(),
        }
    }

    pub fn entry(&self) -> &EntryId {
        &self.entry
    }

    pub fn destination_name(&self) -> &OsStr {
        &self.destination_name
    }
}

#[derive(Clone, Debug)]
pub struct MoveRequest {
    entries: Vec<MoveEntry>,
    destination: LocationId,
    confirmation: Confirmation,
}

impl MoveRequest {
    pub fn new(
        entries: Vec<MoveEntry>,
        destination: LocationId,
        confirmation: Confirmation,
    ) -> Self {
        Self {
            entries,
            destination,
            confirmation,
        }
    }

    pub fn entries(&self) -> &[MoveEntry] {
        &self.entries
    }

    pub fn destination(&self) -> &LocationId {
        &self.destination
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MoveProgress {
    entry: EntryId,
    progress: Progress,
}

impl MoveProgress {
    pub fn entry(&self) -> &EntryId {
        &self.entry
    }

    pub fn progress(&self) -> Progress {
        self.progress
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MoveConflictDecision {
    Skip,
    Replace,
}

#[derive(Clone, Debug)]
pub struct MoveCompletion {
    completed_entries: usize,
    skipped_entries: usize,
    source: LocationRefresh,
    destination: LocationRefresh,
}

impl MoveCompletion {
    pub fn completed_entries(&self) -> usize {
        self.completed_entries
    }

    pub fn skipped_entries(&self) -> usize {
        self.skipped_entries
    }

    pub fn source(&self) -> &LocationRefresh {
        &self.source
    }

    pub fn destination(&self) -> &LocationRefresh {
        &self.destination
    }
}

#[derive(Debug)]
pub enum MoveStep {
    Completed(MoveCompletion),
    Paused(MovePause),
}

#[derive(Debug)]
pub struct MovePause {
    workflow: MoveWorkflow,
    source: LocationRefresh,
    destination: LocationRefresh,
}

impl MovePause {
    pub fn entry(&self) -> &MoveEntry {
        &self.workflow.request.entries[self.workflow.next_entry]
    }

    pub fn completed_entries(&self) -> usize {
        self.workflow.completed_entries
    }

    pub fn skipped_entries(&self) -> usize {
        self.workflow.skipped_entries
    }

    pub fn source(&self) -> &LocationRefresh {
        &self.source
    }

    pub fn destination(&self) -> &LocationRefresh {
        &self.destination
    }

    pub async fn resume<F>(
        self,
        decision: MoveConflictDecision,
        cancellation: &CancellationToken,
        progress: F,
    ) -> Result<MoveStep, MoveFailure>
    where
        F: FnMut(MoveProgress),
    {
        self.workflow
            .advance(Some(decision), cancellation, progress)
            .await
    }
}

#[derive(Debug)]
pub struct MoveFailure {
    operation_error: Option<OperationError>,
    completed_entries: usize,
    skipped_entries: usize,
    entry: Option<MoveEntry>,
    source: Option<LocationRefresh>,
    source_refresh_error: Option<OperationError>,
    destination: Option<LocationRefresh>,
    destination_refresh_error: Option<OperationError>,
}

impl MoveFailure {
    pub fn error(&self) -> &OperationError {
        self.operation_error
            .as_ref()
            .or(self.source_refresh_error.as_ref())
            .or(self.destination_refresh_error.as_ref())
            .expect("a move failure retains at least one cause")
    }

    pub fn completed_entries(&self) -> usize {
        self.completed_entries
    }

    pub fn skipped_entries(&self) -> usize {
        self.skipped_entries
    }

    pub fn entry(&self) -> Option<&MoveEntry> {
        self.entry.as_ref()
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
}

impl fmt::Display for MoveFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error().fmt(formatter)
    }
}

impl Error for MoveFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.error())
    }
}

#[derive(Debug)]
struct MoveWorkflow {
    operation: FileOperation,
    request: MoveRequest,
    next_entry: usize,
    completed_entries: usize,
    skipped_entries: usize,
    prepared: Option<PreparedMove>,
}

struct PreparedMove {
    pending: Box<dyn PendingWrite<Error = RuntimeError>>,
    transferred: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ConflictResolution {
    Replace,
    Skip,
    Cancel,
}

struct LifecycleFailureDetails {
    operation_error: Option<OperationError>,
    source: Option<LocationRefresh>,
    destination: Option<LocationRefresh>,
    source_refresh_error: Option<OperationError>,
    destination_refresh_error: Option<OperationError>,
    transfer_completed: bool,
}

impl fmt::Debug for PreparedMove {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PreparedMove")
            .field("transferred", &self.transferred)
            .finish_non_exhaustive()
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

    /// Runs a complete user-facing file-operation lifecycle.
    ///
    /// Confirmation, conflict resolution, and resumption remain inside this
    /// module. Callers only present updates and return the user's decision.
    pub async fn run<I>(
        &self,
        request: &FileOperationRequest,
        cancellation: &CancellationToken,
        interaction: &mut I,
    ) where
        I: FileOperationInteraction,
    {
        if request.entries.is_empty()
            || request
                .entries
                .iter()
                .any(|entry| entry.id.location() != request.entries[0].id.location())
        {
            let Some(entry) = request.entries.first().cloned() else {
                return;
            };
            interaction.update(FileOperationUpdate::Failed(self.lifecycle_failure(
                request,
                entry,
                LifecycleFailureDetails {
                    operation_error: Some(OperationError::InvalidMoveRequest),
                    source: None,
                    destination: None,
                    source_refresh_error: None,
                    destination_refresh_error: None,
                    transfer_completed: false,
                },
            )));
            return;
        }

        if request.entries[0].id.location() == &request.destination {
            interaction.update(FileOperationUpdate::Failed(self.lifecycle_failure(
                request,
                request.entries[0].clone(),
                LifecycleFailureDetails {
                    operation_error: Some(OperationError::Conflict),
                    source: None,
                    destination: None,
                    source_refresh_error: None,
                    destination_refresh_error: None,
                    transfer_completed: false,
                },
            )));
            return;
        }

        if request.kind == FileOperationKind::Move
            && self.engine.config.destructive_confirmation == ConfirmationPolicy::Require
        {
            let prompt = FileOperationPrompt::ConfirmMove {
                entries: request.entries.len(),
            };
            interaction.update(FileOperationUpdate::Prompt(prompt.clone()));
            if interaction.decide(&prompt).await != FileOperationDecision::Confirm {
                interaction.update(FileOperationUpdate::Cancelled);
                return;
            }
        }

        match request.kind {
            FileOperationKind::Copy => {
                self.run_copy_lifecycle(request, cancellation, interaction)
                    .await;
            }
            FileOperationKind::Move => {
                self.run_move_lifecycle(request, cancellation, interaction)
                    .await;
            }
        }
    }

    async fn run_copy_lifecycle<I>(
        &self,
        request: &FileOperationRequest,
        cancellation: &CancellationToken,
        interaction: &mut I,
    ) where
        I: FileOperationInteraction,
    {
        let mut skipped = 0;
        let mut latest_refresh = None;
        for entry in &request.entries {
            let mut conflict = ConflictPolicy::Fail;
            loop {
                let progress_entry = entry.id.clone();
                let copy = CopyRequest::new(
                    entry.id.clone(),
                    request.destination.clone(),
                    &entry.name,
                    conflict,
                    if conflict == ConflictPolicy::Replace {
                        Confirmation::Confirmed
                    } else {
                        Confirmation::NotConfirmed
                    },
                );
                match self
                    .copy(&copy, cancellation, |progress| {
                        interaction.update(FileOperationUpdate::Progress {
                            entry: progress_entry.clone(),
                            progress,
                        });
                    })
                    .await
                {
                    Ok(outcome) => {
                        if outcome.disposition == CopyDisposition::Skipped {
                            skipped += 1;
                        }
                        latest_refresh = Some((outcome.source, outcome.destination));
                        break;
                    }
                    Err(failure)
                        if matches!(
                            failure.error(),
                            OperationError::Conflict
                                | OperationError::UnsupportedCapability(
                                    Mutation::WriteFileNoReplace
                                )
                        ) && conflict == ConflictPolicy::Fail =>
                    {
                        let no_replace_is_unsupported = matches!(
                            failure.error(),
                            OperationError::UnsupportedCapability(Mutation::WriteFileNoReplace)
                        );
                        conflict = match Self::resolve_conflict(&entry.name, interaction).await {
                            ConflictResolution::Replace => ConflictPolicy::Replace,
                            ConflictResolution::Skip if no_replace_is_unsupported => {
                                if let (Some(source), Some(destination)) =
                                    (failure.source.clone(), failure.destination.clone())
                                {
                                    latest_refresh = Some((source, destination));
                                }
                                skipped += 1;
                                break;
                            }
                            ConflictResolution::Skip => ConflictPolicy::Skip,
                            ConflictResolution::Cancel => {
                                interaction.update(FileOperationUpdate::Cancelled);
                                return;
                            }
                        };
                    }
                    Err(failure) if matches!(failure.error(), OperationError::Cancelled) => {
                        interaction.update(FileOperationUpdate::Cancelled);
                        return;
                    }
                    Err(failure) => {
                        let source = failure.source.clone();
                        let destination = failure.destination.clone();
                        let transfer_completed = failure.transfer_completed;
                        let FileCopyFailure {
                            operation_error,
                            source_refresh_error,
                            destination_refresh_error,
                            ..
                        } = failure;
                        interaction.update(FileOperationUpdate::Failed(self.lifecycle_failure(
                            request,
                            entry.clone(),
                            LifecycleFailureDetails {
                                operation_error,
                                source,
                                destination,
                                source_refresh_error,
                                destination_refresh_error,
                                transfer_completed,
                            },
                        )));
                        return;
                    }
                }
            }
        }
        if cancellation.is_cancelled() {
            interaction.update(FileOperationUpdate::Cancelled);
        } else if let Some((source, destination)) = latest_refresh {
            interaction.update(FileOperationUpdate::Completed {
                source,
                destination,
                skipped,
            });
        }
    }

    async fn run_move_lifecycle<I>(
        &self,
        request: &FileOperationRequest,
        cancellation: &CancellationToken,
        interaction: &mut I,
    ) where
        I: FileOperationInteraction,
    {
        let move_request = MoveRequest::new(
            request
                .entries
                .iter()
                .map(|entry| MoveEntry::new(entry.id.clone(), &entry.name))
                .collect(),
            request.destination.clone(),
            Confirmation::Confirmed,
        );
        let mut step = self
            .move_entries(&move_request, cancellation, |update| {
                interaction.update(FileOperationUpdate::Progress {
                    entry: update.entry,
                    progress: update.progress,
                });
            })
            .await;
        loop {
            match step {
                Ok(MoveStep::Completed(completion)) => {
                    interaction.update(FileOperationUpdate::Completed {
                        source: completion.source,
                        destination: completion.destination,
                        skipped: completion.skipped_entries,
                    });
                    return;
                }
                Ok(MoveStep::Paused(pause)) => {
                    let decision =
                        match Self::resolve_conflict(&pause.entry().destination_name, interaction)
                            .await
                        {
                            ConflictResolution::Replace => MoveConflictDecision::Replace,
                            ConflictResolution::Skip => MoveConflictDecision::Skip,
                            ConflictResolution::Cancel => {
                                interaction.update(FileOperationUpdate::Cancelled);
                                return;
                            }
                        };
                    step = pause
                        .resume(decision, cancellation, |update| {
                            interaction.update(FileOperationUpdate::Progress {
                                entry: update.entry,
                                progress: update.progress,
                            });
                        })
                        .await;
                }
                Err(failure) if matches!(failure.error(), OperationError::Cancelled) => {
                    interaction.update(FileOperationUpdate::Cancelled);
                    return;
                }
                Err(failure) => {
                    let transfer_completed = failure.operation_error.is_none();
                    let entry = failure
                        .entry
                        .as_ref()
                        .and_then(|failed| {
                            request
                                .entries
                                .iter()
                                .find(|entry| entry.id == failed.entry)
                        })
                        .cloned()
                        .unwrap_or_else(|| request.entries[0].clone());
                    let MoveFailure {
                        operation_error,
                        source_refresh_error,
                        destination_refresh_error,
                        source,
                        destination,
                        ..
                    } = failure;
                    interaction.update(FileOperationUpdate::Failed(self.lifecycle_failure(
                        request,
                        entry,
                        LifecycleFailureDetails {
                            operation_error,
                            source,
                            destination,
                            source_refresh_error,
                            destination_refresh_error,
                            transfer_completed,
                        },
                    )));
                    return;
                }
            }
        }
    }

    fn lifecycle_failure(
        &self,
        request: &FileOperationRequest,
        entry: FileOperationEntry,
        details: LifecycleFailureDetails,
    ) -> FileOperationFailure {
        let LifecycleFailureDetails {
            operation_error,
            source,
            destination,
            source_refresh_error,
            destination_refresh_error,
            transfer_completed,
        } = details;
        let source_refreshed = source.is_some();
        let destination_refreshed = destination.is_some();
        let source_name = source.map_or_else(
            || {
                self.runtime
                    .resolve(request.entries[0].id.location())
                    .map_or_else(
                        |_| OsString::from(request.entries[0].id.location().provider().as_str()),
                        |session| session.display_name().to_owned(),
                    )
            },
            |refresh| refresh.display_name,
        );
        let destination_name = destination.map_or_else(
            || {
                self.runtime.resolve(&request.destination).map_or_else(
                    |_| OsString::from(request.destination.provider().as_str()),
                    |session| session.display_name().to_owned(),
                )
            },
            |refresh| refresh.display_name,
        );
        let summary = if request.entries[0].id.location() == &request.destination {
            "source and destination panels show the same location".to_owned()
        } else if transfer_completed {
            match (source_refreshed, destination_refreshed) {
                (false, false) => {
                    "operation completed, but both panels failed to refresh".to_owned()
                }
                (false, true) => {
                    "operation completed, but the source panel failed to refresh".to_owned()
                }
                (true, false) => {
                    "operation completed, but the destination panel failed to refresh".to_owned()
                }
                (true, true) => unreachable!("a refresh failure left both observations"),
            }
        } else {
            format!(
                "could not {} '{}' from '{}' to '{}'",
                match request.kind {
                    FileOperationKind::Copy => "copy",
                    FileOperationKind::Move => "move",
                },
                entry.name.to_string_lossy(),
                source_name.to_string_lossy(),
                destination_name.to_string_lossy(),
            )
        };
        let operation_error = operation_error.map(Arc::new);
        let source_refresh_error = source_refresh_error.map(Arc::new);
        let destination_refresh_error = destination_refresh_error.map(Arc::new);
        let error = operation_error
            .as_ref()
            .or(source_refresh_error.as_ref())
            .or(destination_refresh_error.as_ref())
            .expect("a lifecycle failure retains at least one cause")
            .clone();
        FileOperationFailure {
            kind: file_operation_failure_kind(&error),
            summary,
            entry,
            destination: request.destination.clone(),
            source_name,
            destination_name,
            error,
            source_refresh_error,
            destination_refresh_error,
        }
    }

    async fn resolve_conflict<I>(name: &OsStr, interaction: &mut I) -> ConflictResolution
    where
        I: FileOperationInteraction,
    {
        let prompt = FileOperationPrompt::ResolveConflict {
            name: name.to_owned(),
        };
        interaction.update(FileOperationUpdate::Prompt(prompt.clone()));
        match interaction.decide(&prompt).await {
            FileOperationDecision::Confirm => ConflictResolution::Replace,
            FileOperationDecision::Skip => ConflictResolution::Skip,
            FileOperationDecision::Cancel => ConflictResolution::Cancel,
        }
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

    pub async fn move_entries<F>(
        &self,
        request: &MoveRequest,
        cancellation: &CancellationToken,
        progress: F,
    ) -> Result<MoveStep, MoveFailure>
    where
        F: FnMut(MoveProgress),
    {
        if request.entries.is_empty()
            || request
                .entries
                .iter()
                .any(|entry| entry.entry.location() != request.entries[0].entry.location())
        {
            return Err(MoveFailure {
                operation_error: Some(OperationError::InvalidMoveRequest),
                completed_entries: 0,
                skipped_entries: 0,
                entry: request.entries.first().cloned(),
                source: None,
                source_refresh_error: None,
                destination: None,
                destination_refresh_error: None,
            });
        }
        if let Err(error) = self.engine.require_confirmation(request.confirmation) {
            return Err(MoveFailure {
                operation_error: Some(error),
                completed_entries: 0,
                skipped_entries: 0,
                entry: request.entries.first().cloned(),
                source: None,
                source_refresh_error: None,
                destination: None,
                destination_refresh_error: None,
            });
        }
        MoveWorkflow {
            operation: self.clone(),
            request: request.clone(),
            next_entry: 0,
            completed_entries: 0,
            skipped_entries: 0,
            prepared: None,
        }
        .advance(None, cancellation, progress)
        .await
    }
}

fn file_operation_failure_kind(error: &OperationError) -> FileOperationFailureKind {
    match error {
        OperationError::Conflict | OperationError::ConfirmationRequired => {
            FileOperationFailureKind::Conflict
        }
        OperationError::Cancelled => FileOperationFailureKind::Cancelled,
        OperationError::UnsupportedCapability(_) | OperationError::UnsupportedEntryKind(_) => {
            FileOperationFailureKind::Unsupported
        }
        OperationError::VerificationFailed { .. } => FileOperationFailureKind::Verification,
        OperationError::Location { source, .. }
            if source.downcast_ref::<RuntimeError>().is_some_and(|error| {
                matches!(
                    error,
                    RuntimeError::UnknownProvider { .. }
                        | RuntimeError::MismatchedProviderIdentity { .. }
                )
            }) =>
        {
            match source
                .downcast_ref::<RuntimeError>()
                .expect("guard checked the runtime error")
            {
                RuntimeError::UnknownProvider { .. } => FileOperationFailureKind::UnknownProvider,
                RuntimeError::MismatchedProviderIdentity { .. } => {
                    FileOperationFailureKind::MismatchedProviderIdentity
                }
                _ => FileOperationFailureKind::Io,
            }
        }
        OperationError::InvalidBufferSize
        | OperationError::InvalidMoveRequest
        | OperationError::Io { .. }
        | OperationError::Location { .. }
        | OperationError::Cleanup { .. } => FileOperationFailureKind::Io,
    }
}

impl MoveWorkflow {
    async fn advance<F>(
        mut self,
        decision: Option<MoveConflictDecision>,
        cancellation: &CancellationToken,
        mut progress: F,
    ) -> Result<MoveStep, MoveFailure>
    where
        F: FnMut(MoveProgress),
    {
        let source = self
            .operation
            .runtime
            .resolve(self.request.entries[0].entry.location())
            .map_err(|error| {
                self.failure(
                    OperationError::location("resolve source", error),
                    None,
                    None,
                )
            })?;
        let destination = self
            .operation
            .runtime
            .resolve(&self.request.destination)
            .map_err(|error| {
                self.failure(
                    OperationError::location("resolve destination", error),
                    None,
                    None,
                )
            })?;
        self.operation
            .engine
            .require_capability(&source, Mutation::Delete)
            .map_err(|error| self.failure(error, None, None))?;

        if let Some(decision) = decision {
            if cancellation.is_cancelled() {
                let cancellation = OperationError::Cancelled;
                let error = match self.prepared.take() {
                    Some(prepared) => match prepared.pending.abort().await {
                        Ok(()) => cancellation,
                        Err(cleanup) => OperationError::Cleanup {
                            operation: Box::new(cancellation),
                            cleanup: Box::new(cleanup),
                        },
                    },
                    None => cancellation,
                };
                return Err(self.observed_failure(error, &source, &destination).await);
            }
            match decision {
                MoveConflictDecision::Skip => {
                    if let Some(prepared) = self.prepared.take()
                        && let Err(error) = prepared.pending.abort().await
                    {
                        let error = OperationError::location("discard prepared move", error);
                        return Err(self.observed_failure(error, &source, &destination).await);
                    }
                    self.skipped_entries += 1;
                    self.next_entry += 1;
                }
                MoveConflictDecision::Replace => {
                    if let Some(prepared) = self.prepared.take() {
                        self.publish_prepared(
                            &source,
                            &destination,
                            prepared,
                            ExistingEntryPolicy::Replace,
                        )
                        .await?;
                    } else {
                        self.move_current(
                            &source,
                            &destination,
                            ConflictPolicy::Replace,
                            cancellation,
                            &mut progress,
                        )
                        .await?;
                    }
                }
            }
        }

        while self.next_entry < self.request.entries.len() {
            if source.identity() == destination.identity() {
                let entry = &self.request.entries[self.next_entry];
                let entries = match source.list().await {
                    Ok(entries) => entries,
                    Err(error) => {
                        let error = OperationError::location("check move identity", error);
                        return Err(self.observed_failure(error, &source, &destination).await);
                    }
                };
                if entries.iter().any(|candidate| {
                    candidate.id() == &entry.entry && candidate.name() == entry.destination_name
                }) {
                    self.completed_entries += 1;
                    self.next_entry += 1;
                    continue;
                }
            }
            match self
                .move_current(
                    &source,
                    &destination,
                    ConflictPolicy::Fail,
                    cancellation,
                    &mut progress,
                )
                .await
            {
                Ok(()) => {}
                Err(failure) if matches!(failure.error(), OperationError::Conflict) => {
                    let source_refresh = refresh(&source).await;
                    let destination_refresh = refresh(&destination).await;
                    return match (source_refresh, destination_refresh) {
                        (Ok(source), Ok(destination)) => Ok(MoveStep::Paused(MovePause {
                            workflow: self,
                            source,
                            destination,
                        })),
                        (source, destination) => {
                            let (source, source_error) = refresh_observation(source);
                            let (destination, destination_error) = refresh_observation(destination);
                            Err(self.failure_with_observations(
                                None,
                                source,
                                source_error,
                                destination,
                                destination_error,
                            ))
                        }
                    };
                }
                Err(failure) => return Err(failure),
            }
        }

        let source = refresh(&source).await;
        let destination = refresh(&destination).await;
        let (source, source_error) = refresh_observation(source);
        let (destination, destination_error) = refresh_observation(destination);
        if source_error.is_some() || destination_error.is_some() {
            return Err(self.failure_with_observations(
                None,
                source,
                source_error,
                destination,
                destination_error,
            ));
        }
        Ok(MoveStep::Completed(MoveCompletion {
            completed_entries: self.completed_entries,
            skipped_entries: self.skipped_entries,
            source: source.expect("successful source refresh"),
            destination: destination.expect("successful destination refresh"),
        }))
    }

    async fn move_current<F>(
        &mut self,
        source: &RuntimeSession,
        destination: &RuntimeSession,
        conflict: ConflictPolicy,
        cancellation: &CancellationToken,
        progress: &mut F,
    ) -> Result<(), MoveFailure>
    where
        F: FnMut(MoveProgress),
    {
        if conflict == ConflictPolicy::Fail {
            return self
                .move_current_preserving_transfer(source, destination, cancellation, progress)
                .await;
        }
        let entry = self.request.entries[self.next_entry].clone();
        let progress_entry = entry.entry.clone();
        let outcome = self
            .operation
            .engine
            .move_entry(
                source,
                &entry.entry,
                destination,
                &entry.destination_name,
                conflict,
                self.request.confirmation,
                cancellation,
                |update| {
                    progress(MoveProgress {
                        entry: progress_entry.clone(),
                        progress: update,
                    });
                },
            )
            .await;
        match outcome {
            Ok(CopyOutcome::Copied) => {
                self.completed_entries += 1;
                self.next_entry += 1;
                Ok(())
            }
            Ok(CopyOutcome::Skipped) => {
                self.skipped_entries += 1;
                self.next_entry += 1;
                Ok(())
            }
            Err(error) => {
                if matches!(error, OperationError::Conflict) {
                    return Err(self.failure(error, None, None));
                }
                let source_refresh = refresh(source).await;
                let destination_refresh = refresh(destination).await;
                let (source, source_error) = refresh_observation(source_refresh);
                let (destination, destination_error) = refresh_observation(destination_refresh);
                Err(self.failure_with_observations(
                    Some(error),
                    source,
                    source_error,
                    destination,
                    destination_error,
                ))
            }
        }
    }

    async fn move_current_preserving_transfer<F>(
        &mut self,
        source: &RuntimeSession,
        destination: &RuntimeSession,
        cancellation: &CancellationToken,
        progress: &mut F,
    ) -> Result<(), MoveFailure>
    where
        F: FnMut(MoveProgress),
    {
        let entry = self.request.entries[self.next_entry].clone();
        if let Err(error) = self
            .operation
            .engine
            .require_capability(destination, Mutation::WriteFile)
        {
            return Err(self.observed_failure(error, source, destination).await);
        }
        let metadata = match source.inspect(&entry.entry).await {
            Ok(metadata) => metadata,
            Err(error) => {
                let error = OperationError::location("inspect source", error);
                return Err(self.observed_failure(error, source, destination).await);
            }
        };
        if metadata.kind() != EntryKind::File {
            let error = OperationError::UnsupportedEntryKind(metadata.kind());
            return Err(self.observed_failure(error, source, destination).await);
        }
        let destination_entries = match destination.list().await {
            Ok(entries) => entries,
            Err(error) => {
                let error = OperationError::location("check destination conflict", error);
                return Err(self.observed_failure(error, source, destination).await);
            }
        };
        if destination_entries
            .iter()
            .any(|candidate| candidate.name() == entry.destination_name)
        {
            return Err(self.failure(OperationError::Conflict, None, None));
        }
        if let Err(error) = self
            .operation
            .engine
            .require_capability(destination, Mutation::WriteFileNoReplace)
        {
            return Err(self.observed_failure(error, source, destination).await);
        }
        if let Err(error) = self.operation.engine.require_not_cancelled(cancellation) {
            return Err(self.observed_failure(error, source, destination).await);
        }
        let mut reader = match source.open_read(&entry.entry).await {
            Ok(reader) => reader,
            Err(error) => {
                let error = OperationError::location("open source", error);
                return Err(self.observed_failure(error, source, destination).await);
            }
        };
        let mut pending = match destination.begin_write(&entry.destination_name).await {
            Ok(pending) => pending,
            Err(error) => {
                let error = OperationError::location("create temporary output", error);
                return Err(self.observed_failure(error, source, destination).await);
            }
        };
        let progress_entry = entry.entry.clone();
        let transfer = async {
            let mut buffer = vec![0; self.operation.engine.config.buffer_size];
            let mut transferred = 0_u64;
            loop {
                if cancellation.is_cancelled() {
                    return Err(OperationError::Cancelled);
                }
                let read = reader
                    .read(&mut buffer)
                    .await
                    .map_err(|error| OperationError::io("read source", error))?;
                if read == 0 {
                    break;
                }
                pending
                    .writer()
                    .write_all(&buffer[..read])
                    .await
                    .map_err(|error| OperationError::io("write temporary output", error))?;
                transferred += read as u64;
                progress(MoveProgress {
                    entry: progress_entry.clone(),
                    progress: Progress {
                        bytes_transferred: transferred,
                        total_bytes: metadata.len(),
                    },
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
                let error = match pending.abort().await {
                    Ok(()) => error,
                    Err(cleanup) => OperationError::Cleanup {
                        operation: Box::new(error),
                        cleanup: Box::new(cleanup),
                    },
                };
                return Err(self.observed_failure(error, source, destination).await);
            }
        };
        let prepared = PreparedMove {
            pending,
            transferred,
        };
        self.publish_prepared(source, destination, prepared, ExistingEntryPolicy::Fail)
            .await
    }

    async fn publish_prepared(
        &mut self,
        source: &RuntimeSession,
        destination: &RuntimeSession,
        prepared: PreparedMove,
        policy: ExistingEntryPolicy,
    ) -> Result<(), MoveFailure> {
        let transferred = prepared.transferred;
        let publish = match prepared.pending.commit(policy).await {
            Ok(publish) => publish,
            Err(error) => {
                let error = OperationError::location("publish output", error);
                return Err(self.observed_failure(error, source, destination).await);
            }
        };
        let output = match publish {
            PublishOutcome::Published(output) => output,
            PublishOutcome::Conflict { pending, .. } => {
                self.prepared = Some(PreparedMove {
                    pending,
                    transferred,
                });
                return Err(self.failure(OperationError::Conflict, None, None));
            }
        };
        let output_metadata = destination
            .inspect(output.id())
            .await
            .map_err(|error| OperationError::location("verify output", error));
        let output_metadata = match output_metadata {
            Ok(metadata) => metadata,
            Err(error) => {
                let error = clean_up_committed_output(destination, output.id(), error).await;
                return Err(self.observed_failure(error, source, destination).await);
            }
        };
        if output_metadata.len() != transferred {
            let verification = OperationError::VerificationFailed {
                expected: transferred,
                actual: output_metadata.len(),
            };
            let error = clean_up_committed_output(destination, output.id(), verification).await;
            return Err(self.observed_failure(error, source, destination).await);
        }
        let entry = self.request.entries[self.next_entry].clone();
        if let Err(error) = source.delete(&entry.entry).await {
            let error = OperationError::location("delete source after copy", error);
            return Err(self.observed_failure(error, source, destination).await);
        }
        self.completed_entries += 1;
        self.next_entry += 1;
        Ok(())
    }

    async fn observed_failure(
        &mut self,
        error: OperationError,
        source: &RuntimeSession,
        destination: &RuntimeSession,
    ) -> MoveFailure {
        let source_refresh = refresh(source).await;
        let destination_refresh = refresh(destination).await;
        let (source, source_error) = refresh_observation(source_refresh);
        let (destination, destination_error) = refresh_observation(destination_refresh);
        self.failure_with_observations(
            Some(error),
            source,
            source_error,
            destination,
            destination_error,
        )
    }

    fn failure(
        &self,
        error: OperationError,
        source: Option<LocationRefresh>,
        destination: Option<LocationRefresh>,
    ) -> MoveFailure {
        self.failure_with_observations(Some(error), source, None, destination, None)
    }

    fn failure_with_observations(
        &self,
        operation_error: Option<OperationError>,
        source: Option<LocationRefresh>,
        source_refresh_error: Option<OperationError>,
        destination: Option<LocationRefresh>,
        destination_refresh_error: Option<OperationError>,
    ) -> MoveFailure {
        MoveFailure {
            operation_error,
            completed_entries: self.completed_entries,
            skipped_entries: self.skipped_entries,
            entry: self.request.entries.get(self.next_entry).cloned(),
            source,
            source_refresh_error,
            destination,
            destination_refresh_error,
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
        if publish_policy == ExistingEntryPolicy::Fail {
            self.require_capability(destination, Mutation::WriteFileNoReplace)?;
        }

        self.require_not_cancelled(cancellation)?;
        let source_reports_progress = source.reports_read_progress();
        let destination_reports_progress = destination.reports_write_progress();
        let (source_context, source_progress) = transfer_context(cancellation);
        let mut reader = observe_transfer(
            source.open_read_controlled(entry, source_context),
            source_progress,
            &mut progress,
            metadata.len(),
        )
        .await
        .map_err(|source| {
            if cancellation.is_cancelled() {
                OperationError::Cancelled
            } else {
                OperationError::location("open source", source)
            }
        })?;
        let (destination_context, destination_progress) = transfer_context(cancellation);
        let mut pending = destination
            .begin_write_controlled(name, destination_context)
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
                if !source_reports_progress && !destination_reports_progress {
                    progress(Progress {
                        bytes_transferred: transferred,
                        total_bytes: metadata.len(),
                    });
                }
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
        let publish = observe_transfer(
            pending.commit(publish_policy),
            destination_progress,
            &mut progress,
            metadata.len(),
        )
        .await
        .map_err(|source| {
            if cancellation.is_cancelled() {
                OperationError::Cancelled
            } else {
                OperationError::location("publish output", source)
            }
        })?;
        let output = match publish {
            PublishOutcome::Published(output) => output,
            PublishOutcome::Conflict { existing, pending } => {
                return match conflict {
                    ConflictPolicy::Fail => {
                        Err(abort_conflicting_output(pending, OperationError::Conflict).await)
                    }
                    ConflictPolicy::Skip => {
                        pending.abort().await.map_err(|source| {
                            OperationError::location("discard conflicting output", source)
                        })?;
                        Ok(CopyOutcome::Skipped)
                    }
                    ConflictPolicy::Replace if existing.kind() != EntryKind::File => {
                        Err(abort_conflicting_output(pending, OperationError::Conflict).await)
                    }
                    ConflictPolicy::Replace => {
                        let operation = self
                            .require_confirmation(confirmation)
                            .err()
                            .unwrap_or(OperationError::Conflict);
                        Err(abort_conflicting_output(pending, operation).await)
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

fn transfer_context(
    cancellation: &CancellationToken,
) -> (
    TransferContext,
    tokio::sync::mpsc::UnboundedReceiver<TransferProgress>,
) {
    let cancellation = cancellation.clone();
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    (
        TransferContext::new(move || cancellation.is_cancelled(), sender),
        receiver,
    )
}

async fn observe_transfer<T, E, Fut, F>(
    future: Fut,
    mut updates: tokio::sync::mpsc::UnboundedReceiver<TransferProgress>,
    progress: &mut F,
    fallback_total: u64,
) -> Result<T, E>
where
    Fut: Future<Output = Result<T, E>>,
    F: FnMut(Progress),
{
    tokio::pin!(future);
    loop {
        tokio::select! {
            biased;
            Some(update) = updates.recv() => {
                progress(Progress {
                    bytes_transferred: update.bytes_transferred,
                    total_bytes: update.total_bytes.unwrap_or(fallback_total),
                });
            }
            result = &mut future => {
                while let Ok(update) = updates.try_recv() {
                    progress(Progress {
                        bytes_transferred: update.bytes_transferred,
                        total_bytes: update.total_bytes.unwrap_or(fallback_total),
                    });
                }
                return result;
            }
        }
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

async fn abort_conflicting_output<E>(
    pending: Box<dyn PendingWrite<Error = E>>,
    operation: OperationError,
) -> OperationError
where
    E: Error + Send + Sync + 'static,
{
    match pending.abort().await {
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
    InvalidMoveRequest,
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
            Self::InvalidMoveRequest => {
                formatter.write_str("move requires entries from exactly one source location")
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
