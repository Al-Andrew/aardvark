use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use aardvark_plugin_api::OperationKind;
use aardvark_plugin_host::{
    AbiCompatibility, CrashAttribution, DiscoveredPlugin, LoadedPlugin, Manifest, NativeBoundary,
    platform_library_name,
};

const MODE_ENV: &str = "AARDVARK_CRASH_HELPER_MODE";
const STATE_ENV: &str = "AARDVARK_CRASH_HELPER_STATE";
const PLUGIN_ENV: &str = "AARDVARK_CRASH_HELPER_PLUGIN";

#[test]
#[ignore = "subprocess entry point"]
fn crash_helper() {
    let mode = std::env::var(MODE_ENV).expect("helper mode");
    let state = PathBuf::from(std::env::var_os(STATE_ENV).expect("helper state"));
    let (attribution, reports) = CrashAttribution::start(&state).unwrap();
    assert!(reports.is_empty());
    match mode.as_str() {
        "plugin-entry" => {
            let directory = PathBuf::from(std::env::var_os(PLUGIN_ENV).expect("plugin directory"));
            let plugin = fixture(&directory);
            let _ = LoadedPlugin::load_attributed(&plugin, &attribution);
            panic!("crashing plugin unexpectedly returned");
        }
        "plugin-worker" => {
            let directory = PathBuf::from(std::env::var_os(PLUGIN_ENV).expect("plugin directory"));
            let plugin = fixture(&directory);
            let loaded = LoadedPlugin::load_attributed(&plugin, &attribution).unwrap();
            let _operation = loaded
                .start(OperationKind::ARCHIVE_BROWSE, 0, &[0, 0, 0, 0])
                .unwrap();
            std::thread::sleep(std::time::Duration::from_secs(10));
            panic!("crashing plugin worker unexpectedly survived");
        }
        "pending-unrelated-host-death" => {
            let directory = PathBuf::from(std::env::var_os(PLUGIN_ENV).expect("plugin directory"));
            let plugin = fixture(&directory);
            let loaded = LoadedPlugin::load_attributed(&plugin, &attribution).unwrap();
            let operation = loaded
                .start(OperationKind::ARCHIVE_BROWSE, 0, &[0, 0, 0, 0])
                .unwrap();
            assert!(operation.completion().is_none());
            std::process::abort();
        }
        "rejected-then-unrelated-host-death" | "zero-handle-then-unrelated-host-death" => {
            let directory = PathBuf::from(std::env::var_os(PLUGIN_ENV).expect("plugin directory"));
            let plugin = fixture(&directory);
            let loaded = LoadedPlugin::load_attributed(&plugin, &attribution).unwrap();
            assert!(
                loaded
                    .start(OperationKind::ARCHIVE_BROWSE, 0, &[0, 0, 0, 0])
                    .is_err()
            );
            std::process::abort();
        }
        "unrelated-startup" => std::process::abort(),
        other => panic!("unknown crash helper mode {other:?}"),
    }
}

#[test]
fn process_fatal_plugin_entry_is_attributed_across_host_restart() {
    let plugin = build_crashing_fixture("abort-entry");
    let state = tempfile::tempdir().unwrap();

    let status = run_crash_helper("plugin-entry", state.path(), Some(plugin.path()));
    assert!(!status.success());

    let (_current, reports) = CrashAttribution::start(state.path()).unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].plugin_id, "fixture.frozen-v0");
    assert_eq!(reports[0].boundary, NativeBoundary::EntryPoint);
}

#[test]
fn process_fatal_plugin_worker_is_attributed_until_operation_completion() {
    let plugin = build_crashing_fixture("abort-worker");
    let state = tempfile::tempdir().unwrap();

    let status = run_crash_helper("plugin-worker", state.path(), Some(plugin.path()));
    assert!(!status.success());

    let (_current, reports) = CrashAttribution::start(state.path()).unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].plugin_id, "fixture.frozen-v0");
    assert_eq!(reports[0].boundary, NativeBoundary::OperationActive);
}

#[test]
fn startup_death_outside_a_native_call_does_not_blame_a_plugin() {
    let state = tempfile::tempdir().unwrap();

    let status = run_crash_helper("unrelated-startup", state.path(), None);
    assert!(!status.success());

    let (_current, reports) = CrashAttribution::start(state.path()).unwrap();
    assert!(reports.is_empty());
}

#[test]
fn unrelated_host_death_during_an_in_flight_operation_is_only_correlated() {
    let plugin = build_crashing_fixture("pending-operation");
    let state = tempfile::tempdir().unwrap();

    let status = run_crash_helper(
        "pending-unrelated-host-death",
        state.path(),
        Some(plugin.path()),
    );
    assert!(!status.success());

    let (_current, reports) = CrashAttribution::start(state.path()).unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].plugin_id, "fixture.frozen-v0");
    assert_eq!(reports[0].boundary, NativeBoundary::OperationActive);
}

#[test]
fn failed_or_zero_handle_acceptance_clears_operation_context() {
    for (feature, mode) in [
        ("reject-operation", "rejected-then-unrelated-host-death"),
        ("zero-handle", "zero-handle-then-unrelated-host-death"),
    ] {
        let plugin = build_crashing_fixture(feature);
        let state = tempfile::tempdir().unwrap();
        let status = run_crash_helper(mode, state.path(), Some(plugin.path()));
        assert!(!status.success());

        let (_current, reports) = CrashAttribution::start(state.path()).unwrap();
        assert!(reports.is_empty(), "{feature} left {reports:?}");
    }
}

#[test]
fn recovered_reports_survive_restart_until_acknowledged_then_are_consumed_once() {
    let plugin = build_crashing_fixture("abort-entry");
    let state = tempfile::tempdir().unwrap();
    let status = run_crash_helper("plugin-entry", state.path(), Some(plugin.path()));
    assert!(!status.success());

    let (first_restart, first_reports) = CrashAttribution::start(state.path()).unwrap();
    assert_eq!(first_reports.len(), 1);
    drop(first_restart);

    // Simulates another crash after discovery but before diagnostic emission
    // and acknowledgement: the same durable report must be rediscovered.
    let (second_restart, second_reports) = CrashAttribution::start(state.path()).unwrap();
    assert_eq!(second_reports.len(), 1);
    assert_eq!(second_reports[0].plugin_id, "fixture.frozen-v0");
    second_restart.acknowledge(&second_reports[0]).unwrap();
    drop(second_restart);

    let (_third_restart, reports) = CrashAttribution::start(state.path()).unwrap();
    assert!(reports.is_empty());
}

#[test]
fn concurrently_running_hosts_do_not_diagnose_each_other_as_crashed() {
    let state = tempfile::tempdir().unwrap();
    let (first, reports) = CrashAttribution::start(state.path()).unwrap();
    assert!(reports.is_empty());

    let (second, reports) = CrashAttribution::start(state.path()).unwrap();
    assert!(reports.is_empty());

    drop(second);
    drop(first);
    let (_third, reports) = CrashAttribution::start(state.path()).unwrap();
    assert!(reports.is_empty());
}

fn run_crash_helper(mode: &str, state: &Path, plugin: Option<&Path>) -> std::process::ExitStatus {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "crash_helper", "--ignored"])
        .env(MODE_ENV, mode)
        .env(STATE_ENV, state);
    if let Some(plugin) = plugin {
        command.env(PLUGIN_ENV, plugin);
    }
    command.status().unwrap()
}

fn build_crashing_fixture(feature: &str) -> tempfile::TempDir {
    let manifest =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/frozen-v0/Cargo.toml");
    let build = tempfile::tempdir().unwrap();
    let status = Command::new(env!("CARGO"))
        .args([
            "build",
            "--offline",
            "--manifest-path",
            manifest.to_str().unwrap(),
            "--features",
            feature,
        ])
        .env("CARGO_TARGET_DIR", build.path())
        .status()
        .unwrap();
    assert!(status.success());

    let library = platform_library_name("frozen_v0_plugin");
    let package = tempfile::tempdir().unwrap();
    fs::copy(
        build.path().join("debug").join(&library),
        package.path().join(library),
    )
    .unwrap();
    package
}

fn fixture(directory: &Path) -> DiscoveredPlugin {
    DiscoveredPlugin {
        directory: directory.to_owned(),
        manifest: Manifest {
            id: "fixture.frozen-v0".into(),
            version: "0.0.0".into(),
            library: PathBuf::from(platform_library_name("frozen_v0_plugin")),
            abi: AbiCompatibility { min: 0, max: 0 },
            interfaces: Vec::new(),
            capabilities: Vec::new(),
        },
    }
}
