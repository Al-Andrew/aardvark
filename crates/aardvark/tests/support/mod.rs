use std::{fs, path::PathBuf, process::Command};

use aardvark_plugin_host::platform_library_name;
use tempfile::TempDir;

pub fn package_smb_plugin() -> TempDir {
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
