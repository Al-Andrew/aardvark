use std::{fs, path::PathBuf, process::Command};

use aardvark_plugin_api::OperationKind;
use aardvark_plugin_host::{
    AbiCompatibility, DiscoveredPlugin, HostError, LoadedPlugin, Manifest, platform_library_name,
};

#[test]
fn frozen_v0_cdylib_loads_with_appended_host_fields_and_wide_range() {
    let (plugin_dir, library_name) = build_fixture(&[]);
    let plugin = discovered_fixture(&plugin_dir, library_name);

    let loaded = LoadedPlugin::load(&plugin).unwrap();
    assert_eq!(loaded.id(), "fixture.frozen-v0");
    let operation = loaded
        .start(OperationKind::ARCHIVE_BROWSE, 0, &[0, 0, 0, 0])
        .unwrap();
    assert_eq!(operation.completion().unwrap().status.0, 0);
    let completion = operation.wait();
    assert_eq!(completion.status.0, 0);
    assert!(completion.payload.is_empty());
}

#[test]
fn real_cdylib_with_null_required_function_is_rejected() {
    let (plugin_dir, library_name) = build_fixture(&["--features", "null-start"]);
    let plugin = discovered_fixture(&plugin_dir, library_name);

    assert!(matches!(
        LoadedPlugin::load(&plugin),
        Err(HostError::MalformedPlugin("start_operation is null"))
    ));
}

fn build_fixture(extra_args: &[&str]) -> (tempfile::TempDir, String) {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/frozen-v0/Cargo.toml");
    let build_root = tempfile::tempdir().unwrap();
    let mut command = Command::new(env!("CARGO"));
    command
        .args(["build", "--offline", "--manifest-path"])
        .arg(&fixture)
        .args(extra_args)
        .env("CARGO_TARGET_DIR", build_root.path());
    let status = command.status().unwrap();
    assert!(status.success());

    let library_name = platform_library_name("frozen_v0_plugin");
    let source = build_root.path().join("debug").join(&library_name);
    let plugin_dir = tempfile::tempdir().unwrap();
    fs::copy(source, plugin_dir.path().join(&library_name)).unwrap();
    (plugin_dir, library_name)
}

fn discovered_fixture(directory: &tempfile::TempDir, library: String) -> DiscoveredPlugin {
    DiscoveredPlugin {
        directory: directory.path().to_path_buf(),
        manifest: Manifest {
            id: "fixture.frozen-v0".into(),
            version: "0.0.0".into(),
            library: PathBuf::from(library),
            abi: AbiCompatibility { min: 0, max: 7 },
            interfaces: Vec::new(),
            capabilities: Vec::new(),
        },
    }
}

#[test]
fn range_negotiation_requires_host_version_to_be_inside_range() {
    let manifest = |min, max| Manifest {
        id: "range.test".into(),
        version: "1".into(),
        library: "unused".into(),
        abi: AbiCompatibility { min, max },
        interfaces: Vec::new(),
        capabilities: Vec::new(),
    };
    assert!(manifest(0, 0).is_host_compatible());
    assert!(manifest(0, 8).is_host_compatible());
    assert!(!manifest(1, 8).is_host_compatible());
}
