use std::fs;

use aardvark::{execute_file_operation, load_local_snapshot};
use aardvark_core::{
    application::{ApplicationState, Command, Effect, Event, OperationStatus, PanelId},
    location::LocationRuntime,
    operation::CancellationToken,
};
use tokio::sync::mpsc;

#[tokio::test]
async fn local_copy_runs_from_panel_selection_and_refreshes_both_panels() {
    let source_directory = tempfile::tempdir().unwrap();
    let destination_directory = tempfile::tempdir().unwrap();
    fs::write(source_directory.path().join("source.txt"), b"panel copy").unwrap();
    let runtime = LocationRuntime::new();
    let source = load_local_snapshot(&runtime, source_directory.path())
        .await
        .unwrap();
    let destination = load_local_snapshot(&runtime, destination_directory.path())
        .await
        .unwrap();
    let mut application = ApplicationState::new(source, destination);
    application.handle_event(Event::Command(Command::ToggleSelection));
    let effects = application.handle_event(Event::Command(Command::CopySelected));
    let [Effect::RunOperation(request)] = effects.as_slice() else {
        panic!("copy selection did not create a file-operation effect");
    };

    let (sender, mut receiver) = mpsc::unbounded_channel();
    execute_file_operation(
        &runtime,
        request.clone(),
        CancellationToken::default(),
        sender,
    )
    .await;
    while let Some(event) = receiver.recv().await {
        let terminal = matches!(
            event,
            Event::OperationCompleted { .. }
                | Event::OperationFailed { .. }
                | Event::OperationCancelled { .. }
        );
        application.handle_event(event);
        if terminal {
            break;
        }
    }

    assert_eq!(
        fs::read(destination_directory.path().join("source.txt")).unwrap(),
        b"panel copy"
    );
    assert!(
        application
            .panel(PanelId::Right)
            .visible_entries()
            .any(|entry| entry.name() == "source.txt")
    );
    assert!(matches!(
        application.operation(),
        Some(OperationStatus::Completed { .. })
    ));
}

#[tokio::test]
async fn confirmed_local_move_deletes_source_only_after_destination_completes() {
    let source_directory = tempfile::tempdir().unwrap();
    let destination_directory = tempfile::tempdir().unwrap();
    fs::write(source_directory.path().join("move.txt"), b"panel move").unwrap();
    let runtime = LocationRuntime::new();
    let source = load_local_snapshot(&runtime, source_directory.path())
        .await
        .unwrap();
    let destination = load_local_snapshot(&runtime, destination_directory.path())
        .await
        .unwrap();
    let mut application = ApplicationState::new(source, destination);
    application.handle_event(Event::Command(Command::ToggleSelection));
    assert!(
        application
            .handle_event(Event::Command(Command::MoveSelected))
            .is_empty()
    );
    let effects = application.handle_event(Event::Command(Command::ConfirmOperation));
    let [Effect::RunOperation(request)] = effects.as_slice() else {
        panic!("confirmed move did not create a file-operation effect");
    };

    let (sender, mut receiver) = mpsc::unbounded_channel();
    execute_file_operation(
        &runtime,
        request.clone(),
        CancellationToken::default(),
        sender,
    )
    .await;
    while let Some(event) = receiver.recv().await {
        let terminal = matches!(
            event,
            Event::OperationCompleted { .. }
                | Event::OperationFailed { .. }
                | Event::OperationCancelled { .. }
        );
        application.handle_event(event);
        if terminal {
            break;
        }
    }

    assert!(!source_directory.path().join("move.txt").exists());
    assert_eq!(
        fs::read(destination_directory.path().join("move.txt")).unwrap(),
        b"panel move"
    );
    assert!(
        !application
            .panel(PanelId::Left)
            .visible_entries()
            .any(|entry| entry.name() == "move.txt")
    );
    assert!(matches!(
        application.operation(),
        Some(OperationStatus::Completed { .. })
    ));
}
