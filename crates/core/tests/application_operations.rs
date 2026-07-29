use std::ffi::OsStr;

use aardvark_core::{
    application::{
        ApplicationState, Command, Effect, Event, FileOperationKind, LocationSnapshot,
        OperationFailure, OperationFailureKind, OperationPrompt, OperationStatus, PanelId,
    },
    location::{EntryKind, IdentityFactory},
    operation::Progress,
};

fn snapshots(
    left_entries: &[(&str, EntryKind)],
    right_entries: &[(&str, EntryKind)],
) -> (LocationSnapshot, LocationSnapshot) {
    let identities = IdentityFactory::new("fake-cross-location").unwrap();
    let build = |name: &str, entries: &[(&str, EntryKind)]| {
        let id = identities.location_from_bytes(name.as_bytes());
        LocationSnapshot::new(
            id.clone(),
            name.into(),
            entries
                .iter()
                .map(|(entry, kind)| {
                    identities
                        .entry_from_bytes(&id, entry.as_bytes(), (*entry).into(), *kind)
                        .unwrap()
                })
                .collect(),
        )
        .unwrap()
    };
    (build("left", left_entries), build("right", right_entries))
}

#[test]
fn selected_entries_create_a_cross_location_copy_job_and_navigation_stays_responsive() {
    let (left, right) = snapshots(
        &[("alpha", EntryKind::File), ("beta", EntryKind::File)],
        &[],
    );
    let mut application = ApplicationState::new(left.clone(), right.clone());
    application.handle_event(Event::Command(Command::ToggleSelection));

    let effects = application.handle_event(Event::Command(Command::CopySelected));
    let [Effect::RunOperation(request)] = effects.as_slice() else {
        panic!("copy did not start");
    };
    assert_eq!(request.kind(), FileOperationKind::Copy);
    assert_eq!(request.entries().len(), 1);
    assert_eq!(request.entries()[0].name(), OsStr::new("alpha"));
    assert_eq!(request.source(), left.id());
    assert_eq!(request.destination(), right.id());

    application.handle_event(Event::Command(Command::CursorDown));
    application.handle_event(Event::Command(Command::FocusOtherPanel));
    assert_eq!(application.active_panel(), PanelId::Right);
    assert_eq!(
        application.panel(PanelId::Left).cursor_index(),
        Some(1),
        "an active operation must not freeze panel input"
    );

    application.handle_event(Event::OperationProgress {
        token: request.token(),
        entry: request.entries()[0].id().clone(),
        progress: Progress {
            bytes_transferred: 4,
            total_bytes: 8,
        },
    });
    assert!(matches!(
        application.operation(),
        Some(OperationStatus::Running {
            source_name,
            destination_name,
            progress: Progress {
                bytes_transferred: 4,
                total_bytes: 8
            },
            ..
        }) if source_name == OsStr::new("left") && destination_name == OsStr::new("right")
    ));

    application.handle_event(Event::OperationCompleted {
        token: request.token(),
        source: left,
        destination: right,
        skipped: 0,
    });
    assert!(matches!(
        application.operation(),
        Some(OperationStatus::Completed {
            kind: FileOperationKind::Copy,
            skipped: 0,
            ..
        })
    ));
}

#[test]
fn move_and_conflicts_are_resolved_by_host_owned_prompts() {
    let (left, right) = snapshots(&[("same", EntryKind::File)], &[("same", EntryKind::File)]);
    let mut application = ApplicationState::new(left, right);
    application.handle_event(Event::Command(Command::ToggleSelection));

    assert!(
        application
            .handle_event(Event::Command(Command::MoveSelected))
            .is_empty()
    );
    assert!(matches!(
        application.operation(),
        Some(OperationStatus::Prompt(OperationPrompt::ConfirmMove {
            entries: 1
        }))
    ));

    assert!(
        application
            .handle_event(Event::Command(Command::ConfirmOperation))
            .is_empty()
    );
    assert!(matches!(
        application.operation(),
        Some(OperationStatus::Prompt(OperationPrompt::ResolveConflicts {
            names
        })) if names == &[std::ffi::OsString::from("same")]
    ));

    let effects = application.handle_event(Event::Command(Command::SkipConflicts));
    let [Effect::RunOperation(request)] = effects.as_slice() else {
        panic!("conflict resolution did not start the move");
    };
    assert_eq!(
        request.conflict(),
        aardvark_core::operation::ConflictPolicy::Skip
    );

    let effects = application.handle_event(Event::Command(Command::CancelOperation));
    assert!(matches!(
        effects.as_slice(),
        [Effect::CancelOperation { token }] if *token == request.token()
    ));
    assert!(matches!(
        application.operation(),
        Some(OperationStatus::Cancelled)
    ));
}

#[test]
fn structured_failures_keep_the_affected_source_and_destination() {
    let (left, right) = snapshots(&[("broken", EntryKind::File)], &[]);
    let source = left.entries()[0].id().clone();
    let destination = right.id().clone();
    let mut application = ApplicationState::new(left, right);
    application.handle_event(Event::Command(Command::ToggleSelection));
    let effects = application.handle_event(Event::Command(Command::CopySelected));
    let [Effect::RunOperation(request)] = effects.as_slice() else {
        panic!("copy did not start");
    };
    application.handle_event(Event::OperationFailed {
        token: request.token(),
        failure: OperationFailure::new(
            OperationFailureKind::Io,
            "could not read source 'broken' while copying left to right",
            source.clone(),
            destination.clone(),
            "left".into(),
            "right".into(),
            "broken".into(),
        ),
    });

    let Some(OperationStatus::Failed(failure)) = application.operation() else {
        panic!("failure was not retained");
    };
    assert_eq!(failure.source(), &source);
    assert_eq!(failure.destination(), &destination);
    assert_eq!(failure.source_location_name(), OsStr::new("left"));
    assert_eq!(failure.destination_location_name(), OsStr::new("right"));
    assert_eq!(failure.destination_entry_name(), OsStr::new("broken"));
    assert!(failure.summary().contains("left to right"));
}

#[test]
fn runtime_conflict_resumes_a_multi_entry_move_at_the_conflicting_entry() {
    let (left, right) = snapshots(
        &[("moved", EntryKind::File), ("conflict", EntryKind::File)],
        &[],
    );
    let conflicting_source = left.entries()[1].id().clone();
    let destination = right.id().clone();
    let mut application = ApplicationState::new(left, right);
    application.handle_event(Event::Command(Command::ToggleSelection));
    application.handle_event(Event::Command(Command::CursorDown));
    application.handle_event(Event::Command(Command::ToggleSelection));
    application.handle_event(Event::Command(Command::MoveSelected));
    let effects = application.handle_event(Event::Command(Command::ConfirmOperation));
    let [Effect::RunOperation(initial)] = effects.as_slice() else {
        panic!("confirmed move did not start");
    };
    assert_eq!(initial.entries().len(), 2);

    application.handle_event(Event::OperationFailed {
        token: initial.token(),
        failure: OperationFailure::new(
            OperationFailureKind::Conflict,
            "runtime destination conflict",
            conflicting_source.clone(),
            destination,
            "left".into(),
            "right".into(),
            "conflict".into(),
        ),
    });
    assert!(matches!(
        application.operation(),
        Some(OperationStatus::Prompt(OperationPrompt::ResolveConflicts { names }))
            if names == &[std::ffi::OsString::from("conflict")]
    ));

    let effects = application.handle_event(Event::Command(Command::ConfirmOperation));
    let [Effect::RunOperation(resumed)] = effects.as_slice() else {
        panic!("conflict replacement did not resume the move");
    };
    assert_eq!(resumed.entries().len(), 1);
    assert_eq!(resumed.entries()[0].id(), &conflicting_source);
    assert_eq!(
        resumed.conflict(),
        aardvark_core::operation::ConflictPolicy::Replace
    );
    assert!(matches!(
        application.operation(),
        Some(OperationStatus::Running {
            completed_entries: 1,
            total_entries: 2,
            ..
        })
    ));
}
