use std::{error::Error, ffi::OsStr, io};

use aardvark_core::{
    application::{
        ApplicationState, Command, CommandName, CommandPayloadError, Effect, Event,
        LocationSnapshot, NavigationFailure, NavigationFailureKind, NavigationResult,
        NavigationTarget, PanelId,
    },
    location::{EntryKind, IdentityFactory},
};

fn snapshot(name: &str, entries: &[(&str, EntryKind)]) -> LocationSnapshot {
    let identities = IdentityFactory::new("fake").unwrap();
    let id = identities.location_from_bytes(name.as_bytes());
    LocationSnapshot::new(
        id.clone(),
        name.into(),
        entries
            .iter()
            .map(|(name, kind)| {
                identities
                    .entry_from_bytes(&id, name.as_bytes(), (*name).into(), *kind)
                    .unwrap()
            })
            .collect(),
    )
    .unwrap()
}

fn command(name: CommandName) -> Event {
    Event::Command(Command::from_name(name).unwrap())
}

fn visible_names(application: &ApplicationState, panel: PanelId) -> Vec<&OsStr> {
    application
        .panel(panel)
        .visible_entries()
        .map(|entry| entry.name())
        .collect()
}

#[test]
fn shell_layout_commands_preserve_panel_state_and_explicitly_request_directory_sync() {
    let mut application = ApplicationState::new(
        snapshot(
            "left",
            &[("one", EntryKind::File), ("two", EntryKind::File)],
        ),
        snapshot("right", &[]),
    );
    application.handle_event(command(CommandName::CursorDown));
    application.handle_event(command(CommandName::FocusShell));
    application.handle_event(command(CommandName::GrowShell));
    let grown_height = application.shell().preferred_rows();
    application.handle_event(command(CommandName::ToggleShellMaximized));
    application.handle_event(command(CommandName::ToggleShellCollapsed));

    assert!(application.shell().collapsed());
    assert_eq!(
        application.focus(),
        aardvark_core::application::FocusTarget::Panel
    );
    assert_eq!(application.panel(PanelId::Left).cursor_index(), Some(1));

    application.handle_event(command(CommandName::ToggleShellCollapsed));
    assert_eq!(application.shell().preferred_rows(), grown_height);
    assert!(!application.shell().maximized());

    let effects = application.handle_event(command(CommandName::SyncShellToPanel));
    assert!(matches!(
        effects.as_slice(),
        [Effect::SyncShellToPanel {
            panel: PanelId::Left,
            ..
        }]
    ));
}

#[test]
fn panels_are_driven_independently_through_application_events() {
    let left = snapshot(
        "left",
        &[
            ("documents", EntryKind::Directory),
            ("notes", EntryKind::File),
        ],
    );
    let right = snapshot("right", &[("archive", EntryKind::Directory)]);
    let documents = snapshot("documents", &[("draft", EntryKind::File)]);
    let archive = snapshot("archive", &[("photo", EntryKind::File)]);
    let mut application = ApplicationState::new(left, right);

    let effects = application.handle_event(command(CommandName::Navigate));
    assert!(matches!(effects.as_slice(), [Effect::Navigate(_)]));
    let left_request = effects[0].navigation_request().unwrap().clone();
    application.handle_event(command(CommandName::FocusOtherPanel));
    application.handle_event(command(CommandName::CursorDown));
    let effects = application.handle_event(command(CommandName::Navigate));
    assert!(matches!(effects.as_slice(), [Effect::Navigate(_)]));
    let right_request = effects[0].navigation_request().unwrap().clone();

    assert_eq!(application.active_panel(), PanelId::Right);
    assert!(application.panel(PanelId::Left).is_navigation_pending());
    assert!(application.panel(PanelId::Right).is_navigation_pending());
    assert_eq!(
        application
            .panel(PanelId::Right)
            .cursor_entry()
            .unwrap()
            .name(),
        OsStr::new("archive")
    );

    application.handle_event(Event::NavigationCompleted {
        token: right_request.token(),
        result: NavigationResult::Success(archive),
    });
    assert!(application.panel(PanelId::Left).is_navigation_pending());
    assert_eq!(
        application.panel(PanelId::Right).location().display_name(),
        OsStr::new("archive")
    );

    application.handle_event(Event::NavigationCompleted {
        token: left_request.token(),
        result: NavigationResult::Success(documents),
    });

    assert_eq!(
        application.panel(PanelId::Left).location().display_name(),
        OsStr::new("documents")
    );
    assert_eq!(
        application.panel(PanelId::Right).location().display_name(),
        OsStr::new("archive")
    );
}

#[test]
fn commands_have_stable_unique_names_and_can_be_looked_up() {
    let expected = [
        "app.quit",
        "panel.focus-other",
        "panel.cursor-up",
        "panel.cursor-down",
        "panel.toggle-selection",
        "panel.clear-selection",
        "panel.navigate",
        "panel.history-back",
        "panel.history-forward",
        "panel.sort-by-name",
        "panel.sort-by-kind",
        "panel.reverse-sort",
        "panel.set-filter",
        "panel.clear-filter",
        "shell.focus",
        "shell.toggle-collapsed",
        "shell.toggle-maximized",
        "shell.grow",
        "shell.shrink",
        "shell.sync-to-panel",
        "operation.copy",
        "operation.move",
        "operation.confirm",
        "operation.skip-conflicts",
        "operation.cancel",
    ];

    assert_eq!(CommandName::ALL.map(CommandName::as_str), expected);
    for (name, command) in expected.into_iter().zip(CommandName::ALL) {
        assert_eq!(name.parse(), Ok(command));
    }
    assert!("panel.missing".parse::<CommandName>().is_err());
    assert_eq!(
        Command::from_name(CommandName::SetFilter),
        Err(CommandPayloadError::TextRequired(CommandName::SetFilter))
    );
    assert_eq!(
        Command::with_text(CommandName::CursorDown, "ignored"),
        Err(CommandPayloadError::UnexpectedText(CommandName::CursorDown))
    );
    assert_eq!(
        Command::with_text(CommandName::SetFilter, "app")
            .unwrap()
            .name(),
        CommandName::SetFilter
    );
}

#[test]
fn cursor_selection_sorting_and_filtering_preserve_entry_invariants() {
    let left = snapshot(
        "left",
        &[
            ("zebra", EntryKind::File),
            ("documents", EntryKind::Directory),
            ("apple", EntryKind::File),
        ],
    );
    let mut application = ApplicationState::new(left, snapshot("right", &[]));

    application.handle_event(command(CommandName::CursorDown));
    application.handle_event(command(CommandName::ToggleSelection));
    assert_eq!(
        application.panel(PanelId::Left).selected_entries()[0].name(),
        OsStr::new("documents")
    );

    application.handle_event(command(CommandName::SortByKind));
    assert_eq!(
        visible_names(&application, PanelId::Left),
        ["documents", "apple", "zebra"].map(OsStr::new)
    );
    assert_eq!(
        application
            .panel(PanelId::Left)
            .cursor_entry()
            .unwrap()
            .name(),
        OsStr::new("documents")
    );

    application.handle_event(Event::Command(Command::SetFilter("app".into())));
    assert_eq!(
        visible_names(&application, PanelId::Left),
        [OsStr::new("apple")]
    );
    assert_eq!(
        application
            .panel(PanelId::Left)
            .cursor_entry()
            .unwrap()
            .name(),
        OsStr::new("apple")
    );
    assert_eq!(
        application.panel(PanelId::Left).selected_entries()[0].name(),
        OsStr::new("documents")
    );

    application.handle_event(command(CommandName::ClearFilter));
    application.handle_event(command(CommandName::ReverseSort));
    assert_eq!(
        visible_names(&application, PanelId::Left),
        ["zebra", "apple", "documents"].map(OsStr::new)
    );
    assert!(application.panel(PanelId::Left).cursor_index().is_some());

    application.handle_event(command(CommandName::ClearSelection));
    assert!(
        application
            .panel(PanelId::Left)
            .selected_entries()
            .is_empty()
    );
}

#[test]
fn successful_navigation_builds_back_and_forward_history() {
    let left = snapshot("left", &[("documents", EntryKind::Directory)]);
    let documents = snapshot("documents", &[("draft", EntryKind::File)]);
    let mut application = ApplicationState::new(left.clone(), snapshot("right", &[]));

    let enter = application.handle_event(command(CommandName::Navigate));
    application.handle_event(Event::NavigationCompleted {
        token: enter[0].navigation_request().unwrap().token(),
        result: NavigationResult::Success(documents.clone()),
    });

    let back = application.handle_event(command(CommandName::HistoryBack));
    let back_request = back[0].navigation_request().unwrap();
    assert_eq!(
        back_request.target(),
        &NavigationTarget::Location(left.id().clone())
    );
    application.handle_event(Event::NavigationCompleted {
        token: back_request.token(),
        result: NavigationResult::Success(left),
    });

    let forward = application.handle_event(command(CommandName::HistoryForward));
    assert_eq!(
        forward[0].navigation_request().unwrap().target(),
        &NavigationTarget::Location(documents.id().clone())
    );
}

#[test]
fn stale_and_failed_navigation_completions_cannot_replace_panel_state() {
    let left = snapshot("left", &[("documents", EntryKind::Directory)]);
    let mut application = ApplicationState::new(left, snapshot("right", &[]));

    let first = application.handle_event(command(CommandName::Navigate));
    let second = application.handle_event(command(CommandName::Navigate));
    let first_token = first[0].navigation_request().unwrap().token();
    assert_eq!(second[0].cancellation(), Some((PanelId::Left, first_token)));
    let second_token = second[1].navigation_request().unwrap().token();

    application.handle_event(Event::NavigationCompleted {
        token: first_token,
        result: NavigationResult::Success(snapshot("stale", &[])),
    });
    assert!(application.panel(PanelId::Left).is_navigation_pending());
    assert_eq!(
        application.panel(PanelId::Left).location().display_name(),
        OsStr::new("left")
    );

    application.handle_event(Event::NavigationCompleted {
        token: second_token,
        result: NavigationResult::Failure(NavigationFailure::new("permission denied")),
    });
    assert!(!application.panel(PanelId::Left).is_navigation_pending());
    assert_eq!(
        application.panel(PanelId::Left).navigation_error(),
        Some("permission denied")
    );
    assert_eq!(
        application.panel(PanelId::Left).location().display_name(),
        OsStr::new("left")
    );
}

#[test]
fn empty_filtered_results_have_no_cursor_and_navigation_is_a_noop() {
    let left = snapshot("left", &[("notes", EntryKind::File)]);
    let mut application = ApplicationState::new(left, snapshot("right", &[]));

    application.handle_event(Event::Command(Command::SetFilter("missing".into())));

    assert_eq!(application.panel(PanelId::Left).cursor_index(), None);
    assert!(
        application
            .handle_event(command(CommandName::Navigate))
            .is_empty()
    );
}

#[test]
fn navigation_failure_keeps_its_typed_source_chain() {
    let mut application = ApplicationState::new(
        snapshot("left", &[("documents", EntryKind::Directory)]),
        snapshot("right", &[]),
    );
    let request = application.handle_event(command(CommandName::Navigate));

    application.handle_event(Event::NavigationCompleted {
        token: request[0].navigation_request().unwrap().token(),
        result: NavigationResult::Failure(NavigationFailure::with_source(
            "cannot open documents",
            io::Error::new(io::ErrorKind::PermissionDenied, "adapter denied access"),
        )),
    });

    let failure = application
        .panel(PanelId::Left)
        .navigation_failure()
        .unwrap();
    assert_eq!(failure.summary(), "cannot open documents");
    assert_eq!(
        failure
            .source()
            .unwrap()
            .downcast_ref::<io::Error>()
            .unwrap()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
}

#[test]
fn opaque_provider_bytes_survive_the_application_event_seam() {
    let identities = IdentityFactory::new("byte-provider").unwrap();
    let location_id = identities.location_from_bytes(b"root-\xff".to_vec());
    let directory = identities
        .entry_from_bytes(
            &location_id,
            b"child-\0\xff".to_vec(),
            "child".into(),
            EntryKind::Directory,
        )
        .unwrap();
    let expected_entry_id = directory.id().clone();
    let location = LocationSnapshot::new(location_id, "bytes".into(), vec![directory]).unwrap();
    let mut application = ApplicationState::new(location, snapshot("right", &[]));

    let effects = application.handle_event(command(CommandName::Navigate));

    assert_eq!(
        effects[0].navigation_request().unwrap().target(),
        &NavigationTarget::Entry(expected_entry_id)
    );
}

#[cfg(windows)]
#[test]
fn windows_native_wide_identities_survive_the_application_event_seam() {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};

    let identities = IdentityFactory::new("windows-provider").unwrap();
    let first_native = OsString::from_wide(&[b'C' as u16, b':' as u16, 0xd800]);
    let second_native = OsString::from_wide(&[b'C' as u16, b':' as u16, 0xd801]);
    let location_id = identities.location_from_native(&first_native);
    assert_ne!(
        location_id,
        identities.location_from_native(&second_native),
        "distinct unpaired wide units must not be lossily normalized"
    );
    let directory = identities
        .entry_from_native(
            &location_id,
            &second_native,
            "child".into(),
            EntryKind::Directory,
        )
        .unwrap();
    let expected_entry_id = directory.id().clone();
    let location =
        LocationSnapshot::new(location_id, "native-wide".into(), vec![directory]).unwrap();
    let mut application = ApplicationState::new(location, snapshot("right", &[]));

    let effects = application.handle_event(command(CommandName::Navigate));

    assert_eq!(
        effects[0].navigation_request().unwrap().target(),
        &NavigationTarget::Entry(expected_entry_id)
    );
}

#[test]
fn checked_identity_factories_reject_cross_provider_entries_and_snapshots() {
    let first = IdentityFactory::new("first").unwrap();
    let second = IdentityFactory::new("second").unwrap();
    let first_location = first.location_from_bytes(b"root".to_vec());
    let second_location = second.location_from_bytes(b"root".to_vec());

    assert!(
        first
            .entry_from_bytes(
                &second_location,
                b"entry".to_vec(),
                "entry".into(),
                EntryKind::File,
            )
            .is_err()
    );

    let foreign_entry = second
        .entry_from_bytes(
            &second_location,
            b"entry".to_vec(),
            "entry".into(),
            EntryKind::File,
        )
        .unwrap();
    assert!(LocationSnapshot::new(first_location, "first".into(), vec![foreign_entry]).is_err());
}

#[test]
fn every_successful_location_change_resets_cursor_to_the_first_visible_entry() {
    let root = snapshot(
        "root",
        &[
            ("alpha", EntryKind::Directory),
            ("beta", EntryKind::Directory),
            ("target", EntryKind::Directory),
        ],
    );
    let target = snapshot(
        "target",
        &[
            ("one", EntryKind::File),
            ("three", EntryKind::File),
            ("two", EntryKind::File),
        ],
    );
    let mut application = ApplicationState::new(root.clone(), snapshot("right", &[]));
    application.handle_event(command(CommandName::CursorDown));
    application.handle_event(command(CommandName::CursorDown));
    let enter = application.handle_event(command(CommandName::Navigate));
    application.handle_event(Event::NavigationCompleted {
        token: enter[0].navigation_request().unwrap().token(),
        result: NavigationResult::Success(target.clone()),
    });
    assert_eq!(application.panel(PanelId::Left).cursor_index(), Some(0));

    application.handle_event(command(CommandName::CursorDown));
    application.handle_event(command(CommandName::CursorDown));
    let back = application.handle_event(command(CommandName::HistoryBack));
    application.handle_event(Event::NavigationCompleted {
        token: back[0].navigation_request().unwrap().token(),
        result: NavigationResult::Success(root),
    });
    assert_eq!(application.panel(PanelId::Left).cursor_index(), Some(0));

    application.handle_event(command(CommandName::CursorDown));
    let forward = application.handle_event(command(CommandName::HistoryForward));
    application.handle_event(Event::NavigationCompleted {
        token: forward[0].navigation_request().unwrap().token(),
        result: NavigationResult::Success(target),
    });
    assert_eq!(application.panel(PanelId::Left).cursor_index(), Some(0));
}

#[test]
fn mismatched_known_location_completion_is_a_structured_failure_without_history_changes() {
    let root = snapshot("root", &[("documents", EntryKind::Directory)]);
    let documents = snapshot("documents", &[("draft", EntryKind::File)]);
    let wrong = snapshot("wrong", &[]);
    let mut application = ApplicationState::new(root.clone(), snapshot("right", &[]));
    let enter = application.handle_event(command(CommandName::Navigate));
    application.handle_event(Event::NavigationCompleted {
        token: enter[0].navigation_request().unwrap().token(),
        result: NavigationResult::Success(documents.clone()),
    });

    let back = application.handle_event(command(CommandName::HistoryBack));
    application.handle_event(Event::NavigationCompleted {
        token: back[0].navigation_request().unwrap().token(),
        result: NavigationResult::Success(wrong.clone()),
    });

    assert_eq!(
        application.panel(PanelId::Left).location().id(),
        documents.id()
    );
    assert_eq!(
        application
            .panel(PanelId::Left)
            .navigation_failure()
            .unwrap()
            .kind(),
        &NavigationFailureKind::UnexpectedLocation {
            expected: root.id().clone(),
            actual: wrong.id().clone(),
        }
    );

    let retry = application.handle_event(command(CommandName::HistoryBack));
    assert_eq!(
        retry[0].navigation_request().unwrap().target(),
        &NavigationTarget::Location(root.id().clone())
    );
}
