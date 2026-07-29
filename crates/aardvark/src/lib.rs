use std::path::Path;

use aardvark_core::{
    application::{
        Event, FileOperationKind, FileOperationRequest, LocationSnapshot, NavigationFailure,
        NavigationRequest, NavigationResult, NavigationTarget, OperationFailure,
        OperationFailureKind,
    },
    location::{LocationSession, local::LocalLocation},
    operation::{
        CancellationToken, Confirmation, ConfirmationPolicy, CopyOutcome, OperationConfig,
        OperationEngine, OperationError,
    },
};
use tokio::sync::mpsc;

pub mod scripting;
pub mod shell;

pub async fn load_local_snapshot(
    path: impl AsRef<Path>,
) -> Result<LocationSnapshot, NavigationFailure> {
    let location = LocalLocation::new(path.as_ref()).map_err(|source| {
        NavigationFailure::with_source(
            format!("could not open local location {}", path.as_ref().display()),
            source,
        )
    })?;
    snapshot(&location).await
}

pub async fn execute_local_navigation(request: NavigationRequest) -> Event {
    let result = navigate(&request).await;
    Event::NavigationCompleted {
        token: request.token(),
        result,
    }
}

async fn navigate(request: &NavigationRequest) -> NavigationResult {
    let source = match LocalLocation::from_identity(request.from()) {
        Ok(source) => source,
        Err(error) => {
            return NavigationResult::Failure(NavigationFailure::with_source(
                "could not restore the current local location",
                error,
            ));
        }
    };
    let target = match request.target() {
        NavigationTarget::Entry(entry) => source.open_entry(entry),
        NavigationTarget::Location(location) => LocalLocation::from_identity(location),
    };
    let target = match target {
        Ok(target) => target,
        Err(error) => {
            return NavigationResult::Failure(NavigationFailure::with_source(
                "could not open the requested local location",
                error,
            ));
        }
    };
    match snapshot(&target).await {
        Ok(snapshot) => NavigationResult::Success(snapshot),
        Err(error) => NavigationResult::Failure(error),
    }
}

async fn snapshot<S>(location: &S) -> Result<LocationSnapshot, NavigationFailure>
where
    S: LocationSession,
{
    let entries = location.list().await.map_err(|source| {
        NavigationFailure::with_source(
            format!(
                "could not list location {}",
                location.display_name().to_string_lossy()
            ),
            source,
        )
    })?;
    LocationSnapshot::new(
        location.identity().clone(),
        location.display_name().to_owned(),
        entries,
    )
    .map_err(|source| {
        NavigationFailure::with_source(
            format!(
                "location {} returned inconsistent entry identities",
                location.display_name().to_string_lossy()
            ),
            source,
        )
    })
}

pub async fn execute_local_file_operation(
    request: FileOperationRequest,
    cancellation: CancellationToken,
    sender: mpsc::UnboundedSender<Event>,
) {
    let source = match LocalLocation::from_identity(request.source()) {
        Ok(location) => location,
        Err(error) => {
            send_operation_failure(
                &sender,
                &request,
                OperationFailureKind::Io,
                format!("could not restore source location: {error}"),
                request.source_name(),
                request.destination_name(),
            );
            return;
        }
    };
    let destination = match LocalLocation::from_identity(request.destination()) {
        Ok(location) => location,
        Err(error) => {
            send_operation_failure(
                &sender,
                &request,
                OperationFailureKind::Io,
                format!("could not restore destination location: {error}"),
                request.source_name(),
                request.destination_name(),
            );
            return;
        }
    };
    execute_file_operation(&request, &source, &destination, &cancellation, &sender).await;
}

pub async fn execute_file_operation<S, D>(
    request: &FileOperationRequest,
    source: &S,
    destination: &D,
    cancellation: &CancellationToken,
    sender: &mpsc::UnboundedSender<Event>,
) where
    S: LocationSession,
    D: LocationSession,
{
    let token = request.token();
    let engine = OperationEngine::new(OperationConfig::new(64 * 1024, ConfirmationPolicy::Require))
        .expect("the built-in operation buffer is non-zero");
    let mut skipped = 0;
    for entry in request.entries() {
        let entry_id = entry.id().clone();
        let progress_sender = sender.clone();
        let result = match request.kind() {
            FileOperationKind::Copy => {
                engine
                    .copy(
                        source,
                        entry.id(),
                        destination,
                        entry.name(),
                        request.conflict(),
                        Confirmation::Confirmed,
                        cancellation,
                        move |progress| {
                            let _ = progress_sender.send(Event::OperationProgress {
                                token,
                                entry: entry_id.clone(),
                                progress,
                            });
                        },
                    )
                    .await
            }
            FileOperationKind::Move => {
                engine
                    .move_entry(
                        source,
                        entry.id(),
                        destination,
                        entry.name(),
                        request.conflict(),
                        Confirmation::Confirmed,
                        cancellation,
                        move |progress| {
                            let _ = progress_sender.send(Event::OperationProgress {
                                token,
                                entry: entry_id.clone(),
                                progress,
                            });
                        },
                    )
                    .await
            }
        };
        match result {
            Ok(CopyOutcome::Copied) => {}
            Ok(CopyOutcome::Skipped) => skipped += 1,
            Err(OperationError::Cancelled) => {
                let _ = sender.send(Event::OperationCancelled { token });
                return;
            }
            Err(error) => {
                let kind = operation_failure_kind(&error);
                let _ = sender.send(Event::OperationFailed {
                    token,
                    failure: OperationFailure::new(
                        kind,
                        format!(
                            "{} '{}' from '{}' to '{}': {error}",
                            match request.kind() {
                                FileOperationKind::Copy => "could not copy",
                                FileOperationKind::Move => "could not move",
                            },
                            entry.name().to_string_lossy(),
                            source.display_name().to_string_lossy(),
                            destination.display_name().to_string_lossy(),
                        ),
                        entry.id().clone(),
                        request.destination().clone(),
                        source.display_name().to_owned(),
                        destination.display_name().to_owned(),
                        entry.name().to_owned(),
                    ),
                });
                return;
            }
        }
    }
    if cancellation.is_cancelled() {
        let _ = sender.send(Event::OperationCancelled { token });
        return;
    }
    match (snapshot(source).await, snapshot(destination).await) {
        (Ok(source), Ok(destination)) => {
            let _ = sender.send(Event::OperationCompleted {
                token,
                source,
                destination,
                skipped,
            });
        }
        (source_snapshot, destination_snapshot) => {
            let summary = match (source_snapshot.err(), destination_snapshot.err()) {
                (Some(source), Some(destination)) => {
                    format!(
                        "operation completed, but both panels failed to refresh: {source}; {destination}"
                    )
                }
                (Some(source), None) => {
                    format!("operation completed, but the source panel failed to refresh: {source}")
                }
                (None, Some(destination)) => format!(
                    "operation completed, but the destination panel failed to refresh: {destination}"
                ),
                (None, None) => unreachable!(),
            };
            send_operation_failure(
                sender,
                request,
                OperationFailureKind::Io,
                summary,
                source.display_name(),
                destination.display_name(),
            );
        }
    }
}

fn operation_failure_kind(error: &OperationError) -> OperationFailureKind {
    match error {
        OperationError::Conflict | OperationError::ConfirmationRequired => {
            OperationFailureKind::Conflict
        }
        OperationError::Cancelled => OperationFailureKind::Cancelled,
        OperationError::UnsupportedCapability(_) | OperationError::UnsupportedEntryKind(_) => {
            OperationFailureKind::Unsupported
        }
        OperationError::VerificationFailed { .. } => OperationFailureKind::Verification,
        OperationError::InvalidBufferSize
        | OperationError::Io { .. }
        | OperationError::Location { .. }
        | OperationError::Cleanup { .. } => OperationFailureKind::Io,
    }
}

fn send_operation_failure(
    sender: &mpsc::UnboundedSender<Event>,
    request: &FileOperationRequest,
    kind: OperationFailureKind,
    summary: String,
    source_name: &std::ffi::OsStr,
    destination_name: &std::ffi::OsStr,
) {
    let Some(entry) = request.entries().first() else {
        return;
    };
    let _ = sender.send(Event::OperationFailed {
        token: request.token(),
        failure: OperationFailure::new(
            kind,
            summary,
            entry.id().clone(),
            request.destination().clone(),
            source_name.to_owned(),
            destination_name.to_owned(),
            entry.name().to_owned(),
        ),
    });
}
