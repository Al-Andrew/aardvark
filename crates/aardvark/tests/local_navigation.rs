use std::{ffi::OsStr, fs};

use aardvark::{execute_navigation, load_local_snapshot};
use aardvark_core::{
    application::{ApplicationState, Command, Effect, Event, PanelId},
    location::LocationRuntime,
};

#[tokio::test]
async fn production_local_navigation_executes_application_effects_to_completion() {
    let root = tempfile::tempdir().unwrap();
    let child = root.path().join("documents");
    fs::create_dir(&child).unwrap();
    fs::write(child.join("notes.txt"), b"local adapter").unwrap();
    let runtime = LocationRuntime::new();
    let initial = load_local_snapshot(&runtime, root.path()).await.unwrap();
    let mut application = ApplicationState::new(initial.clone(), initial);

    let effects = application.handle_event(Event::Command(Command::Navigate));
    let [Effect::Navigate(request)] = effects.as_slice() else {
        panic!("navigating the directory should request local navigation");
    };

    let completion = execute_navigation(&runtime, request.clone()).await;
    application.handle_event(completion);

    let panel = application.panel(PanelId::Left);
    assert!(!panel.is_navigation_pending());
    assert_eq!(panel.location().display_name(), OsStr::new("documents"));
    assert_eq!(
        panel.visible_entries().next().unwrap().name(),
        OsStr::new("notes.txt")
    );
}
