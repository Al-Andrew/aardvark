use std::{fs, path::Path, process::Command};

#[test]
fn packaged_host_reports_a_process_fatal_plugin_entry_on_next_start() {
    let plugin_root = build_crashing_plugin_package();
    let state = tempfile::tempdir().unwrap();

    let crashed = Command::new(env!("CARGO_BIN_EXE_aardvark"))
        .arg("--package-smoke-test")
        .env("AARDVARK_PLUGIN_DIR", plugin_root.path())
        .env("AARDVARK_CRASH_STATE_DIR", state.path())
        .status()
        .unwrap();
    assert!(!crashed.success());

    let restarted = Command::new(env!("CARGO_BIN_EXE_aardvark"))
        .arg("--smoke-test")
        .env("AARDVARK_CRASH_STATE_DIR", state.path())
        .output()
        .unwrap();
    assert!(restarted.status.success());
    let diagnostic = String::from_utf8(restarted.stderr).unwrap();
    assert!(
        diagnostic.contains(
            "previous host terminated with native plugin \"fixture.frozen-v0\" context active: entry-point"
        ),
        "{diagnostic}"
    );

    let consumed = Command::new(env!("CARGO_BIN_EXE_aardvark"))
        .arg("--smoke-test")
        .env("AARDVARK_CRASH_STATE_DIR", state.path())
        .output()
        .unwrap();
    assert!(consumed.status.success());
    assert!(consumed.stderr.is_empty());
}

fn build_crashing_plugin_package() -> tempfile::TempDir {
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let manifest = repository.join("crates/plugin-host/tests/fixtures/frozen-v0/Cargo.toml");
    let build = tempfile::tempdir().unwrap();
    let status = Command::new(env!("CARGO"))
        .args([
            "build",
            "--offline",
            "--manifest-path",
            manifest.to_str().unwrap(),
            "--features",
            "abort-entry",
        ])
        .env("CARGO_TARGET_DIR", build.path())
        .status()
        .unwrap();
    assert!(status.success());

    let root = tempfile::tempdir().unwrap();
    let plugin = root.path().join("fixture.frozen-v0");
    fs::create_dir(&plugin).unwrap();
    let library = aardvark_plugin_host::platform_library_name("frozen_v0_plugin");
    fs::copy(
        build.path().join("debug").join(&library),
        plugin.join(&library),
    )
    .unwrap();
    fs::write(
        plugin.join("plugin.toml"),
        format!(
            "id = \"fixture.frozen-v0\"\nversion = \"0.0.0\"\nlibrary = \"{library}\"\n\n[abi]\nmin = 0\nmax = 0\n"
        ),
    )
    .unwrap();
    root
}
