use std::fs;

use aardvark_plugin_host::{Manifest, discover, platform_library_name};

#[test]
fn strict_manifest_negotiates_v0() {
    let manifest = Manifest::parse(
        r#"
id = "org.aardvark.archive"
version = "0.1.0"
library = "libarchive.so"
interfaces = ["archive.v0"]
capabilities = ["archive.browse", "archive.extract", "archive.create"]
[abi]
min = 0
max = 0
"#,
    )
    .unwrap();
    assert!(manifest.is_host_compatible());
}

#[test]
fn manifest_rejects_escape_and_unknown_fields() {
    let escape = r#"
id = "archive"
version = "1"
library = "../outside.so"
[abi]
min = 0
max = 0
"#;
    assert!(Manifest::parse(escape).is_err());
    assert!(Manifest::parse(&escape.replace("[abi]", "privileged = true\n[abi]")).is_err());
}

#[test]
fn discovery_is_deterministic() {
    let root = tempfile::tempdir().unwrap();
    for id in ["z.plugin", "a.plugin"] {
        let directory = root.path().join(id);
        fs::create_dir(&directory).unwrap();
        fs::write(
            directory.join("plugin.toml"),
            format!(
                "id = \"{id}\"\nversion = \"1\"\nlibrary = \"{}\"\n[abi]\nmin = 0\nmax = 0\n",
                platform_library_name("example")
            ),
        )
        .unwrap();
    }
    let plugins = discover(root.path()).unwrap();
    assert_eq!(plugins[0].manifest.id, "a.plugin");
    assert_eq!(plugins[1].manifest.id, "z.plugin");
}
