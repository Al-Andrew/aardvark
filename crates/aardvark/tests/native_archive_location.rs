use std::{
    error::Error as _,
    ffi::OsStr,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command as ProcessCommand,
};

use aardvark::{
    execute_navigation, load_local_snapshot, native_locations::load_native_location_runtime,
};
use aardvark_core::{
    application::{ApplicationState, Command, Effect, Event, NavigationFailureKind, PanelId},
    location::{AdapterFailureKind, LocationSession, Mutation, RuntimeError},
};
use aardvark_plugin_host::platform_library_name;
use zip::{ZipWriter, write::SimpleFileOptions};

#[tokio::test]
async fn bundled_native_archive_is_a_read_only_location_through_the_production_runtime() {
    let package = package_archive_plugin();
    let files = tempfile::tempdir().unwrap();
    let archive = files.path().join("fixture.zip");
    write_archive(&archive);

    let runtime = load_native_location_runtime(package.path()).unwrap();
    let local = load_local_snapshot(&runtime, files.path()).await.unwrap();
    let archive_entry = local
        .entries()
        .iter()
        .find(|entry| entry.name() == OsStr::new("fixture.zip"))
        .unwrap();
    assert!(archive_entry.is_browsable());

    let archive_location = runtime.open_entry(local.id(), archive_entry.id()).unwrap();
    assert_eq!(
        archive_location.identity().provider().as_str(),
        "org.aardvark.archive"
    );
    assert!(!format!("{:?}", archive_location.identity()).contains("fixture.zip"));
    assert!(
        !archive_location
            .capabilities()
            .supports(Mutation::CreateDirectory)
    );

    let entries = archive_location.list().await.unwrap();
    let names = entries
        .iter()
        .map(|entry| entry.name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert!(names.contains(&"alpha.txt".to_owned()));
    assert!(names.contains(&"folder".to_owned()));
    assert!(names.contains(&"zeta.txt".to_owned()));
    let error = archive_location
        .create_directory(OsStr::new("nope"))
        .await
        .unwrap_err();
    assert!(error_chain(&error).contains("read-only"));
}

#[tokio::test]
async fn archive_location_uses_normal_panel_navigation_and_preserves_state_on_failure() {
    let package = package_archive_plugin();
    let files = tempfile::tempdir().unwrap();
    write_archive(&files.path().join("fixture.zip"));
    fs::write(files.path().join("corrupt.zip"), b"not an archive").unwrap();
    write_hostile_archive(&files.path().join("hostile.zip"));
    write_resource_limited_archive(&files.path().join("limited.zip"));
    write_archive(&files.path().join("missing.zip"));

    let runtime = load_native_location_runtime(package.path()).unwrap();
    let initial = load_local_snapshot(&runtime, files.path()).await.unwrap();
    let mut application = ApplicationState::new(initial.clone(), initial);

    application.handle_event(Event::Command(Command::SetFilter("fixture".into())));
    assert_eq!(
        application
            .panel(PanelId::Left)
            .cursor_entry()
            .unwrap()
            .name(),
        OsStr::new("fixture.zip")
    );
    application.handle_event(Event::Command(Command::ClearFilter));
    application.handle_event(Event::Command(Command::SortByKind));
    application.handle_event(Event::Command(Command::ToggleSelection));
    assert_eq!(application.panel(PanelId::Left).selected_entries().len(), 1);

    navigate(&runtime, &mut application).await;
    assert_eq!(
        application.panel(PanelId::Left).location().display_name(),
        OsStr::new("fixture.zip")
    );
    application.handle_event(Event::Command(Command::SetFilter("folder".into())));
    navigate(&runtime, &mut application).await;
    assert_eq!(
        application.panel(PanelId::Left).location().display_name(),
        OsStr::new("folder"),
        "{:?}",
        application.panel(PanelId::Left).navigation_failure()
    );
    let effects = application.handle_event(Event::Command(Command::HistoryBack));
    complete(&runtime, &mut application, effects).await;
    assert_eq!(
        application.panel(PanelId::Left).location().display_name(),
        OsStr::new("fixture.zip")
    );

    let local = load_local_snapshot(&runtime, files.path()).await.unwrap();
    let mut failing = ApplicationState::new(local.clone(), local);
    failing.handle_event(Event::Command(Command::SetFilter("corrupt".into())));
    let before = failing.panel(PanelId::Left).location().id().clone();
    let effects = failing.handle_event(Event::Command(Command::Navigate));
    complete(&runtime, &mut failing, effects).await;
    let panel = failing.panel(PanelId::Left);
    assert_eq!(panel.location().id(), &before);
    assert_eq!(
        panel.cursor_entry().unwrap().name(),
        OsStr::new("corrupt.zip")
    );
    assert_navigation_failure(panel, AdapterFailureKind::CorruptData);

    failing.handle_event(Event::Command(Command::SetFilter("hostile".into())));
    let effects = failing.handle_event(Event::Command(Command::Navigate));
    complete(&runtime, &mut failing, effects).await;
    let panel = failing.panel(PanelId::Left);
    assert_eq!(panel.location().id(), &before);
    assert_eq!(
        panel.cursor_entry().unwrap().name(),
        OsStr::new("hostile.zip")
    );
    assert_navigation_failure(panel, AdapterFailureKind::CorruptData);

    failing.handle_event(Event::Command(Command::SetFilter("limited".into())));
    let effects = failing.handle_event(Event::Command(Command::Navigate));
    complete(&runtime, &mut failing, effects).await;
    let panel = failing.panel(PanelId::Left);
    assert_eq!(panel.location().id(), &before);
    assert_navigation_failure(panel, AdapterFailureKind::ResourceLimit);

    failing.handle_event(Event::Command(Command::SetFilter("missing".into())));
    fs::remove_file(files.path().join("missing.zip")).unwrap();
    let effects = failing.handle_event(Event::Command(Command::Navigate));
    complete(&runtime, &mut failing, effects).await;
    let panel = failing.panel(PanelId::Left);
    assert_eq!(panel.location().id(), &before);
    assert_navigation_failure(panel, AdapterFailureKind::Io);
}

async fn navigate(
    runtime: &aardvark_core::location::LocationRuntime,
    application: &mut ApplicationState,
) {
    let effects = application.handle_event(Event::Command(Command::Navigate));
    complete(runtime, application, effects).await;
}

async fn complete(
    runtime: &aardvark_core::location::LocationRuntime,
    application: &mut ApplicationState,
    effects: Vec<Effect>,
) {
    let [Effect::Navigate(request)] = effects.as_slice() else {
        panic!("panel navigation should use the shared location runtime");
    };
    application.handle_event(execute_navigation(runtime, request.clone()).await);
}

fn write_archive(path: &Path) {
    let mut writer = ZipWriter::new(fs::File::create(path).unwrap());
    writer
        .start_file("zeta.txt", SimpleFileOptions::default())
        .unwrap();
    writer.write_all(b"z").unwrap();
    writer
        .add_directory("folder/", SimpleFileOptions::default())
        .unwrap();
    writer
        .start_file("folder/nested.txt", SimpleFileOptions::default())
        .unwrap();
    writer.write_all(b"nested").unwrap();
    writer
        .start_file("alpha.txt", SimpleFileOptions::default())
        .unwrap();
    writer.write_all(b"a").unwrap();
    writer.finish().unwrap();
}

fn write_hostile_archive(path: &Path) {
    let mut writer = ZipWriter::new(fs::File::create(path).unwrap());
    writer
        .start_file("../escape.txt", SimpleFileOptions::default())
        .unwrap();
    writer.write_all(b"escape").unwrap();
    writer.finish().unwrap();
}

fn write_resource_limited_archive(path: &Path) {
    let mut writer = ZipWriter::new(fs::File::create(path).unwrap());
    let name = format!("{}file.txt", "nested/".repeat(129));
    writer
        .start_file(name, SimpleFileOptions::default())
        .unwrap();
    writer.write_all(b"deep").unwrap();
    writer.finish().unwrap();
}

fn assert_navigation_failure(
    panel: &aardvark_core::application::PanelModel,
    expected: AdapterFailureKind,
) {
    let failure = panel.navigation_failure().unwrap();
    assert_eq!(failure.kind(), &NavigationFailureKind::RequestFailed);
    let runtime = failure
        .source()
        .and_then(|source| source.downcast_ref::<RuntimeError>())
        .expect("navigation failure should retain the typed runtime error");
    assert_eq!(runtime.classification(), Some(expected));
}

fn package_archive_plugin() -> tempfile::TempDir {
    let build = tempfile::tempdir().unwrap();
    let plugin_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins/archive");
    let status = ProcessCommand::new(env!("CARGO"))
        .args(["build", "--offline", "--manifest-path"])
        .arg(plugin_root.join("Cargo.toml"))
        .args(["--lib", "--target-dir"])
        .arg(build.path().join("target"))
        .status()
        .unwrap();
    assert!(status.success());

    let root = tempfile::tempdir().unwrap();
    let package = root.path().join("archive");
    fs::create_dir(&package).unwrap();
    let library = platform_library_name("aardvark_archive_plugin");
    fs::copy(
        build.path().join("target/debug").join(&library),
        package.join(&library),
    )
    .unwrap();
    fs::copy(plugin_root.join("plugin.toml"), package.join("plugin.toml")).unwrap();
    root
}

fn error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut messages = Vec::new();
    let mut current = Some(error);
    while let Some(error) = current {
        messages.push(error.to_string());
        current = error.source();
    }
    messages.join(": ")
}
