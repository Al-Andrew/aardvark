use std::process::Command;

#[test]
fn binary_starts_and_exits_cleanly() {
    let output = Command::new(env!("CARGO_BIN_EXE_aardvark"))
        .output()
        .expect("aardvark binary should start");

    assert!(
        output.status.success(),
        "aardvark exited with {}",
        output.status
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "Aardvark\nMode: non-interactive smoke test\nLocation: Local\n"
    );
}

#[test]
fn explicit_smoke_test_mode_is_deterministic() {
    let output = Command::new(env!("CARGO_BIN_EXE_aardvark"))
        .arg("--smoke-test")
        .output()
        .expect("aardvark smoke test should start");

    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "Aardvark\nMode: non-interactive smoke test\nLocation: Local\n"
    );
}
