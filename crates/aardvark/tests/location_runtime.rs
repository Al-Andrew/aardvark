use std::ffi::OsStr;

use aardvark::{execute_file_operation, execute_navigation, load_location_snapshot};
use aardvark_core::{
    application::{
        ApplicationState, Command, Effect, Event, FileOperationExecution, OperationFailureKind,
        OperationStatus, PanelId,
    },
    location::{LocationRuntime, LocationSession, RuntimeError, memory::MemoryLocationAdapter},
    operation::{
        CancellationToken, FileOperationDecision, FileOperationFailure, FileOperationUpdate,
        OperationError,
    },
};
use tokio::sync::mpsc;

#[test]
fn production_runtime_round_trips_an_opaque_local_identity() {
    let directory = tempfile::tempdir().unwrap();
    let runtime = LocationRuntime::new();
    let opened = runtime.open_local(directory.path()).unwrap();
    let identity = opened.identity().clone();

    let restored = runtime.resolve(&identity).unwrap();

    assert_eq!(restored.identity(), &identity);
    assert_eq!(restored.display_name(), opened.display_name());
}

#[tokio::test]
async fn in_memory_navigation_and_move_cross_the_production_runtime_seam() {
    let source = MemoryLocationAdapter::new("memory-source", "Memory source").unwrap();
    let source_root = source.root();
    source.create_directory(&source_root, "documents").unwrap();
    source
        .create_file(&source_root, "notes.txt", b"through runtime")
        .unwrap();
    let destination =
        MemoryLocationAdapter::new("memory-destination", "Memory destination").unwrap();
    let destination_root = destination.root();
    let runtime = LocationRuntime::new()
        .with_adapter(source)
        .unwrap()
        .with_adapter(destination)
        .unwrap();

    let source_snapshot = load_location_snapshot(&runtime, &source_root)
        .await
        .unwrap();
    let destination_snapshot = load_location_snapshot(&runtime, &destination_root)
        .await
        .unwrap();
    let mut application =
        ApplicationState::new(source_snapshot.clone(), destination_snapshot.clone());

    let effects = application.handle_event(Event::Command(Command::Navigate));
    let [Effect::Navigate(request)] = effects.as_slice() else {
        panic!("directory navigation did not produce an effect");
    };
    application.handle_event(execute_navigation(&runtime, request.clone()).await);
    assert_eq!(
        application.panel(PanelId::Left).location().display_name(),
        OsStr::new("documents")
    );

    let mut application = ApplicationState::new(source_snapshot, destination_snapshot);
    application.handle_event(Event::Command(Command::CursorDown));
    application.handle_event(Event::Command(Command::ToggleSelection));
    let effects = application.handle_event(Event::Command(Command::MoveSelected));
    let [Effect::RunOperation(request)] = effects.as_slice() else {
        panic!("move did not produce an effect");
    };
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let (decisions, decision_receiver) = mpsc::unbounded_channel();
    decisions.send(FileOperationDecision::Confirm).unwrap();
    execute_file_operation(
        &runtime,
        request.clone(),
        CancellationToken::default(),
        sender,
        decision_receiver,
    )
    .await;
    while let Ok(event) = receiver.try_recv() {
        application.handle_event(event);
    }

    let destination = runtime.resolve(&destination_root).unwrap();
    assert!(
        destination
            .list()
            .await
            .unwrap()
            .iter()
            .any(|entry| entry.name() == OsStr::new("notes.txt"))
    );
    let source = runtime.resolve(&source_root).unwrap();
    assert!(
        source
            .list()
            .await
            .unwrap()
            .iter()
            .all(|entry| entry.name() != OsStr::new("notes.txt"))
    );
    assert!(matches!(
        application.operation(),
        Some(OperationStatus::Completed { .. })
    ));
}

#[tokio::test]
async fn file_operation_reports_an_unknown_source_provider_as_a_typed_failure() {
    let source = MemoryLocationAdapter::new("unknown-source", "Unknown source").unwrap();
    let source_root = source.root();
    source
        .create_file(&source_root, "source.txt", b"unavailable")
        .unwrap();
    let destination = MemoryLocationAdapter::new("known-destination", "Known destination").unwrap();
    let request = operation_request(&source, &destination).await;
    let runtime = LocationRuntime::new().with_adapter(destination).unwrap();

    let failure = execute_and_receive_failure(&runtime, request).await;

    assert_eq!(failure.kind(), OperationFailureKind::UnknownProvider);
    assert!(matches!(
        failure.error(),
        OperationError::Location { source, .. }
            if matches!(
                source.downcast_ref::<RuntimeError>(),
                Some(RuntimeError::UnknownProvider { provider }) if provider == "unknown-source"
            )
    ));
}

#[tokio::test]
async fn file_operation_reports_a_mismatched_source_provider_identity_as_a_typed_failure() {
    let source = MemoryLocationAdapter::new("shared-name", "Actual source").unwrap();
    let source_root = source.root();
    source
        .create_file(&source_root, "source.txt", b"mismatched")
        .unwrap();
    let registered = MemoryLocationAdapter::new("shared-name", "Registered source").unwrap();
    let destination = MemoryLocationAdapter::new("known-destination", "Known destination").unwrap();
    let request = operation_request(&source, &destination).await;
    let runtime = LocationRuntime::new()
        .with_adapter(registered)
        .unwrap()
        .with_adapter(destination)
        .unwrap();

    let failure = execute_and_receive_failure(&runtime, request).await;

    assert_eq!(
        failure.kind(),
        OperationFailureKind::MismatchedProviderIdentity
    );
    assert!(matches!(
        failure.error(),
        OperationError::Location { source, .. }
            if matches!(
                source.downcast_ref::<RuntimeError>(),
                Some(RuntimeError::MismatchedProviderIdentity { provider }) if provider == "shared-name"
            )
    ));
}

async fn operation_request(
    source: &MemoryLocationAdapter,
    destination: &MemoryLocationAdapter,
) -> FileOperationExecution {
    let fixture_runtime = LocationRuntime::new()
        .with_adapter(source.clone())
        .unwrap()
        .with_adapter(destination.clone())
        .unwrap();
    let source = load_location_snapshot(&fixture_runtime, &source.root())
        .await
        .unwrap();
    let destination = load_location_snapshot(&fixture_runtime, &destination.root())
        .await
        .unwrap();
    let mut application = ApplicationState::new(source, destination);
    application.handle_event(Event::Command(Command::ToggleSelection));
    let effects = application.handle_event(Event::Command(Command::CopySelected));
    let [Effect::RunOperation(request)] = effects.as_slice() else {
        panic!("copy selection did not produce an effect");
    };
    request.clone()
}

async fn execute_and_receive_failure(
    runtime: &LocationRuntime,
    request: FileOperationExecution,
) -> FileOperationFailure {
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let (_decisions, decision_receiver) = mpsc::unbounded_channel();
    execute_file_operation(
        runtime,
        request,
        CancellationToken::default(),
        sender,
        decision_receiver,
    )
    .await;
    match receiver.recv().await {
        Some(Event::OperationUpdate {
            update: FileOperationUpdate::Failed(failure),
            ..
        }) => failure,
        other => panic!("expected operation failure, got {other:?}"),
    }
}
