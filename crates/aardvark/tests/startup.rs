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
        "Aardvark\nLocation: Local\n"
    );
}
