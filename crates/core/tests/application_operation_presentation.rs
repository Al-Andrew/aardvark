use std::ffi::OsStr;

use aardvark_core::{
    application::{
        ApplicationState, Command, Effect, Event, LocationSnapshot, OperationPrompt,
        OperationStatus,
    },
    location::{EntryKind, IdentityFactory},
    operation::{FileOperationPrompt, FileOperationUpdate, Progress},
};

fn snapshots() -> (LocationSnapshot, LocationSnapshot) {
    let identities = IdentityFactory::new("presentation").unwrap();
    let source = identities.location_from_bytes(b"source");
    let destination = identities.location_from_bytes(b"destination");
    let entries = ["alpha", "bravo"]
        .into_iter()
        .map(|name| {
            identities
                .entry_from_bytes(&source, name.as_bytes(), name.into(), EntryKind::File)
                .unwrap()
        })
        .collect();
    (
        LocationSnapshot::new(source, "Source".into(), entries).unwrap(),
        LocationSnapshot::new(destination, "Destination".into(), Vec::new()).unwrap(),
    )
}

#[test]
fn answering_a_later_conflict_prompt_restores_the_retained_progress_projection() {
    let (source, destination) = snapshots();
    let first = source.entries()[0].id().clone();
    let mut application = ApplicationState::new(source, destination);
    application.handle_event(Event::Command(Command::ToggleSelection));
    application.handle_event(Event::Command(Command::CursorDown));
    application.handle_event(Event::Command(Command::ToggleSelection));
    let effects = application.handle_event(Event::Command(Command::CopySelected));
    let [Effect::RunOperation(execution)] = effects.as_slice() else {
        panic!("copy did not start");
    };
    let token = execution.token();

    application.handle_event(Event::OperationUpdate {
        token,
        update: FileOperationUpdate::Progress {
            entry: first,
            progress: Progress {
                bytes_transferred: 4,
                total_bytes: 8,
            },
        },
    });
    application.handle_event(Event::OperationUpdate {
        token,
        update: FileOperationUpdate::Prompt(FileOperationPrompt::ResolveConflict {
            name: "bravo".into(),
        }),
    });
    assert!(matches!(
        application.operation(),
        Some(OperationStatus::Prompt(OperationPrompt::ResolveConflicts { names }))
            if names == &[std::ffi::OsString::from("bravo")]
    ));

    let effects = application.handle_event(Event::Command(Command::ConfirmOperation));
    let [
        Effect::RespondToOperation {
            token: response_token,
            ..
        },
    ] = effects.as_slice()
    else {
        panic!("prompt response did not produce an effect");
    };
    assert_eq!(*response_token, token);
    assert!(matches!(
        application.operation(),
        Some(OperationStatus::Running {
            current_name,
            completed_entries: 1,
            total_entries: 2,
            progress: Progress {
                bytes_transferred: 4,
                total_bytes: 8,
            },
            ..
        }) if current_name == OsStr::new("bravo")
    ));
}
