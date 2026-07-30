use std::path::Path;

use aardvark_core::{
    application::{
        Event, FileOperationKind, FileOperationRequest, LocationSnapshot, NavigationFailure,
        NavigationRequest, NavigationResult, NavigationTarget, OperationFailure,
        OperationFailureKind,
    },
    location::{LocationRuntime, LocationSession, RuntimeError},
    operation::{
        CancellationToken, Confirmation, ConfirmationPolicy, CopyDisposition, CopyOutcome,
        CopyRequest, FileOperation, LocationRefresh, OperationConfig, OperationEngine,
        OperationError,
    },
};
use tokio::sync::mpsc;

pub mod scripting;
pub mod shell;

pub async fn load_local_snapshot(
    runtime: &LocationRuntime,
    path: impl AsRef<Path>,
) -> Result<LocationSnapshot, NavigationFailure> {
    let location = runtime.open_local(path.as_ref()).map_err(|source| {
        NavigationFailure::with_source(
            format!("could not open local location {}", path.as_ref().display()),
            source,
        )
    })?;
    snapshot(&location).await
}

pub async fn load_location_snapshot(
    runtime: &LocationRuntime,
    location: &aardvark_core::location::LocationId,
) -> Result<LocationSnapshot, NavigationFailure> {
    let session = runtime
        .resolve(location)
        .map_err(|source| NavigationFailure::with_source("could not resolve location", source))?;
    snapshot(&session).await
}

pub async fn execute_navigation(runtime: &LocationRuntime, request: NavigationRequest) -> Event {
    let result = navigate(runtime, &request).await;
    Event::NavigationCompleted {
        token: request.token(),
        result,
    }
}

async fn navigate(runtime: &LocationRuntime, request: &NavigationRequest) -> NavigationResult {
    let target = match request.target() {
        NavigationTarget::Entry(entry) => runtime.open_entry(request.from(), entry),
        NavigationTarget::Location(location) => runtime.resolve(location),
    };
    let target = match target {
        Ok(target) => target,
        Err(error) => {
            return NavigationResult::Failure(NavigationFailure::with_source(
                "could not open the requested location",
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

pub async fn execute_file_operation(
    runtime: &LocationRuntime,
    request: FileOperationRequest,
    cancellation: CancellationToken,
    sender: mpsc::UnboundedSender<Event>,
) {
    if request.kind() == FileOperationKind::Copy {
        execute_copy_file_operation(runtime, &request, &cancellation, &sender).await;
        return;
    }
    let source = match runtime.resolve(request.source()) {
        Ok(location) => location,
        Err(error) => {
            send_operation_failure_with_source(
                &sender,
                &request,
                runtime_failure_kind(&error),
                "could not resolve source location",
                request.source_name(),
                request.destination_name(),
                error,
            );
            return;
        }
    };
    let destination = match runtime.resolve(request.destination()) {
        Ok(location) => location,
        Err(error) => {
            send_operation_failure_with_source(
                &sender,
                &request,
                runtime_failure_kind(&error),
                "could not resolve destination location",
                request.source_name(),
                request.destination_name(),
                error,
            );
            return;
        }
    };
    execute_move_file_operation(&request, &source, &destination, &cancellation, &sender).await;
}

async fn execute_copy_file_operation(
    runtime: &LocationRuntime,
    request: &FileOperationRequest,
    cancellation: &CancellationToken,
    sender: &mpsc::UnboundedSender<Event>,
) {
    let token = request.token();
    let operation = FileOperation::new(
        runtime.clone(),
        OperationConfig::new(64 * 1024, ConfirmationPolicy::Require),
    )
    .expect("the built-in operation buffer is non-zero");
    let mut skipped = 0;
    let mut latest_refresh = None;
    for entry in request.entries() {
        let entry_id = entry.id().clone();
        let progress_sender = sender.clone();
        let copy = CopyRequest::new(
            entry.id().clone(),
            request.destination().clone(),
            entry.name(),
            request.conflict(),
            Confirmation::Confirmed,
        );
        match operation
            .copy(&copy, cancellation, move |progress| {
                let _ = progress_sender.send(Event::OperationProgress {
                    token,
                    entry: entry_id.clone(),
                    progress,
                });
            })
            .await
        {
            Ok(outcome) => {
                if outcome.disposition() == CopyDisposition::Skipped {
                    skipped += 1;
                }
                latest_refresh = Some((outcome.source().clone(), outcome.destination().clone()));
            }
            Err(failure) if matches!(failure.error(), OperationError::Cancelled) => {
                let _ = sender.send(Event::OperationCancelled { token });
                return;
            }
            Err(failure) => {
                let kind = operation_failure_kind(failure.error());
                let transfer_completed = failure.transfer_completed();
                let source_refreshed = failure.source().is_some();
                let destination_refreshed = failure.destination().is_some();
                let source_name = failure.source().map_or_else(
                    || request.source_name().to_owned(),
                    |refresh| refresh.display_name().to_owned(),
                );
                let destination_name = failure.destination().map_or_else(
                    || request.destination_name().to_owned(),
                    |refresh| refresh.display_name().to_owned(),
                );
                let summary = if transfer_completed {
                    match (source_refreshed, destination_refreshed) {
                        (false, false) => {
                            "operation completed, but both panels failed to refresh".to_owned()
                        }
                        (false, true) => {
                            "operation completed, but the source panel failed to refresh".to_owned()
                        }
                        (true, false) => {
                            "operation completed, but the destination panel failed to refresh"
                                .to_owned()
                        }
                        (true, true) => unreachable!("a refresh failure left both observations"),
                    }
                } else {
                    format!(
                        "could not copy '{}' from '{}' to '{}'",
                        entry.name().to_string_lossy(),
                        source_name.to_string_lossy(),
                        destination_name.to_string_lossy(),
                    )
                };
                let operation_failure = match failure.into_error() {
                    OperationError::Location { source, .. }
                        if source.downcast_ref::<RuntimeError>().is_some() =>
                    {
                        let runtime_error = source
                            .downcast::<RuntimeError>()
                            .expect("guard checked the runtime error");
                        OperationFailure::with_source(
                            kind,
                            summary,
                            entry.id().clone(),
                            request.destination().clone(),
                            source_name,
                            destination_name,
                            entry.name().to_owned(),
                            *runtime_error,
                        )
                    }
                    error => OperationFailure::with_source(
                        kind,
                        summary,
                        entry.id().clone(),
                        request.destination().clone(),
                        source_name,
                        destination_name,
                        entry.name().to_owned(),
                        error,
                    ),
                };
                let _ = sender.send(Event::OperationFailed {
                    token,
                    failure: operation_failure,
                });
                return;
            }
        }
    }
    if cancellation.is_cancelled() {
        let _ = sender.send(Event::OperationCancelled { token });
        return;
    }
    if let Some((source, destination)) = latest_refresh {
        let _ = sender.send(Event::OperationCompleted {
            token,
            source: snapshot_from_refresh(source),
            destination: snapshot_from_refresh(destination),
            skipped,
        });
    }
}

async fn execute_move_file_operation<S, D>(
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
        let result = engine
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
            .await;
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
                    failure: OperationFailure::with_source(
                        kind,
                        format!(
                            "{} '{}' from '{}' to '{}'",
                            "could not move",
                            entry.name().to_string_lossy(),
                            source.display_name().to_string_lossy(),
                            destination.display_name().to_string_lossy(),
                        ),
                        entry.id().clone(),
                        request.destination().clone(),
                        source.display_name().to_owned(),
                        destination.display_name().to_owned(),
                        entry.name().to_owned(),
                        error,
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

fn snapshot_from_refresh(refresh: LocationRefresh) -> LocationSnapshot {
    LocationSnapshot::new(
        refresh.id().clone(),
        refresh.display_name().to_owned(),
        refresh.entries().to_vec(),
    )
    .expect("a runtime session refresh preserves entry identities")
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
        OperationError::Location { source, .. }
            if source.downcast_ref::<RuntimeError>().is_some_and(|error| {
                matches!(
                    error,
                    RuntimeError::UnknownProvider { .. }
                        | RuntimeError::MismatchedProviderIdentity { .. }
                )
            }) =>
        {
            runtime_failure_kind(
                source
                    .downcast_ref::<RuntimeError>()
                    .expect("guard checked the runtime error"),
            )
        }
        OperationError::InvalidBufferSize
        | OperationError::InvalidMoveRequest
        | OperationError::Io { .. }
        | OperationError::Location { .. }
        | OperationError::Cleanup { .. } => OperationFailureKind::Io,
    }
}

fn runtime_failure_kind(error: &RuntimeError) -> OperationFailureKind {
    match error {
        RuntimeError::UnknownProvider { .. } => OperationFailureKind::UnknownProvider,
        RuntimeError::MismatchedProviderIdentity { .. } => {
            OperationFailureKind::MismatchedProviderIdentity
        }
        RuntimeError::DuplicateProvider { .. }
        | RuntimeError::MismatchedLocation { .. }
        | RuntimeError::Adapter { .. } => OperationFailureKind::Io,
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

fn send_operation_failure_with_source(
    sender: &mpsc::UnboundedSender<Event>,
    request: &FileOperationRequest,
    kind: OperationFailureKind,
    summary: impl Into<String>,
    source_name: &std::ffi::OsStr,
    destination_name: &std::ffi::OsStr,
    error: impl std::error::Error + Send + Sync + 'static,
) {
    let Some(entry) = request.entries().first() else {
        return;
    };
    let _ = sender.send(Event::OperationFailed {
        token: request.token(),
        failure: OperationFailure::with_source(
            kind,
            summary,
            entry.id().clone(),
            request.destination().clone(),
            source_name.to_owned(),
            destination_name.to_owned(),
            entry.name().to_owned(),
            error,
        ),
    });
}
