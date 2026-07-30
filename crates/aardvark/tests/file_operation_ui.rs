use std::fs;

use aardvark::{execute_file_operation, load_local_snapshot};
use aardvark_core::{
    application::{
        ApplicationState, Command, Effect, Event, OperationPrompt, OperationStatus, PanelId,
    },
    location::LocationRuntime,
    operation::{CancellationToken, FileOperationDecision, FileOperationUpdate},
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
    let (_decisions, decision_receiver) = mpsc::unbounded_channel();
    execute_file_operation(
        &runtime,
        request.clone(),
        CancellationToken::default(),
        sender,
        decision_receiver,
    )
    .await;
    while let Some(event) = receiver.recv().await {
        let terminal = matches!(
            event,
            Event::OperationUpdate {
                update: FileOperationUpdate::Completed { .. }
                    | FileOperationUpdate::Failed(_)
                    | FileOperationUpdate::Cancelled,
                ..
            }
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
    let effects = application.handle_event(Event::Command(Command::MoveSelected));
    let [Effect::RunOperation(request)] = effects.as_slice() else {
        panic!("move did not create a file-operation effect");
    };

    let (sender, mut receiver) = mpsc::unbounded_channel();
    let (decisions, decision_receiver) = mpsc::unbounded_channel();
    let task_runtime = runtime.clone();
    let task_request = request.clone();
    let task = tokio::spawn(async move {
        execute_file_operation(
            &task_runtime,
            task_request,
            CancellationToken::default(),
            sender,
            decision_receiver,
        )
        .await;
    });
    let prompt = receiver.recv().await.unwrap();
    application.handle_event(prompt);
    assert!(matches!(
        application.operation(),
        Some(OperationStatus::Prompt(OperationPrompt::ConfirmMove {
            entries: 1
        }))
    ));
    let effects = application.handle_event(Event::Command(Command::ConfirmOperation));
    let [Effect::RespondToOperation { decision, .. }] = effects.as_slice() else {
        panic!("move confirmation did not respond to the lifecycle");
    };
    assert_eq!(*decision, FileOperationDecision::Confirm);
    decisions.send(*decision).unwrap();
    task.await.unwrap();
    while let Some(event) = receiver.recv().await {
        let terminal = matches!(
            event,
            Event::OperationUpdate {
                update: FileOperationUpdate::Completed { .. }
                    | FileOperationUpdate::Failed(_)
                    | FileOperationUpdate::Cancelled,
                ..
            }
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
