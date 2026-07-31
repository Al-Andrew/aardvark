#![cfg(target_os = "linux")]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

#[test]
fn rehearsal_harness_runs_distinct_validated_artifacts_in_old_new_old_order() {
    let root = tempfile::tempdir().unwrap();
    let trace = root.path().join("trace");
    let old = fake_package(root.path(), "0.0.9", "old", &trace);
    let new = fake_package(root.path(), "0.1.0", "new", &trace);
    let plugins = fake_plugin(root.path());
    let config_home = root.path().join("config");
    let config = config_home.join("aardvark/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    let expected = b"[behavior]\nshow_entry_kind = false\n";
    fs::write(&config, expected).unwrap();

    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/rehearse-linux-upgrade.sh");
    let output = Command::new("bash")
        .arg(script)
        .args([&old, &new, &plugins, &config_home])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "rehearsal failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(config).unwrap(), expected);
    assert_eq!(fs::read_to_string(trace).unwrap(), "old\nnew\nold\n");
}

#[test]
fn rehearsal_harness_rejects_identical_executables_with_versioned_directory_names() {
    let root = tempfile::tempdir().unwrap();
    let trace = root.path().join("trace");
    let old = fake_package(root.path(), "0.0.9", "same", &trace);
    let new = fake_package(root.path(), "0.1.0", "same", &trace);
    let plugins = fake_plugin(root.path());
    let config_home = root.path().join("config");
    let config = config_home.join("aardvark/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(config, "[behavior]\n").unwrap();

    let output = run_harness(&old, &new, &plugins, &config_home);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("old and new package executables are byte-identical")
    );
}

fn fake_package(root: &Path, version: &str, identity: &str, trace: &Path) -> PathBuf {
    let package = root.join(format!("aardvark-{version}-x86_64-unknown-linux-gnu"));
    fs::create_dir(&package).unwrap();
    let executable = package.join("aardvark");
    fs::write(
        &executable,
        format!(
            "#!/bin/sh\nprintf '%s\\n' '{identity}' >> '{}'\n",
            trace.display()
        ),
    )
    .unwrap();
    let mut permissions = fs::metadata(&executable).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&executable, permissions).unwrap();
    let digest = Command::new("sha256sum").arg(&executable).output().unwrap();
    let digest = String::from_utf8(digest.stdout)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .to_owned();
    fs::write(
        package.join("release-metadata.txt"),
        format!("version={version}\ntarget=x86_64-unknown-linux-gnu\naardvark_sha256={digest}\n"),
    )
    .unwrap();
    package
}

fn fake_plugin(root: &Path) -> PathBuf {
    let plugins = root.join("external-plugins");
    let plugin = plugins.join("external.fixture");
    fs::create_dir_all(&plugin).unwrap();
    fs::write(plugin.join("plugin.toml"), "id = \"external.fixture\"\n").unwrap();
    plugins
}

fn run_harness(old: &Path, new: &Path, plugins: &Path, config_home: &Path) -> std::process::Output {
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/rehearse-linux-upgrade.sh");
    Command::new("bash")
        .arg(script)
        .args([old, new, plugins, config_home])
        .output()
        .unwrap()
}
