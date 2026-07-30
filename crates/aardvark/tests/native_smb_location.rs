use std::{fs, path::PathBuf, process::Command};

use aardvark::native_locations::{NativeLocationError, load_native_smb_location_runtime};
use aardvark_plugin_host::platform_library_name;
use aardvark_plugin_sdk::typed::{Credential, DataMode, LocationConnection, Security};
use tempfile::TempDir;

#[test]
fn packaged_smb_plugin_is_discovered_and_invoked_by_the_location_runtime_path() {
    let package = package_smb_plugin();
    let connection = LocationConnection {
        host: "127.0.0.1/share".into(),
        port: 9,
        security: Security::Plain,
        mode: DataMode::Passive,
        username: Credential::from("user"),
        password: Credential::from("password"),
        additional_trust_root: Vec::new(),
    };

    let error = match load_native_smb_location_runtime(package.path(), connection) {
        Ok(_) => panic!("connection to the closed qualification port unexpectedly succeeded"),
        Err(error) => error,
    };
    assert!(
        matches!(error, NativeLocationError::Runtime(_)),
        "the packaged SMB plugin should be loaded and invoked, got {error}"
    );
}

fn package_smb_plugin() -> TempDir {
    let build = tempfile::tempdir().unwrap();
    let plugin_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins/smb");
    let status = Command::new(env!("CARGO"))
        .args(["build", "--offline", "--manifest-path"])
        .arg(plugin_root.join("Cargo.toml"))
        .args(["--lib", "--target-dir"])
        .arg(build.path().join("target"))
        .status()
        .unwrap();
    assert!(status.success());

    let root = tempfile::tempdir().unwrap();
    let package = root.path().join("smb");
    fs::create_dir(&package).unwrap();
    let library = platform_library_name("aardvark_smb_plugin");
    fs::copy(
        build.path().join("target/debug").join(&library),
        package.join(&library),
    )
    .unwrap();
    fs::copy(plugin_root.join("plugin.toml"), package.join("plugin.toml")).unwrap();
    root
}
