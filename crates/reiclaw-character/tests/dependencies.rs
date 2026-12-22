use std::process::Command;

#[test]
fn character_has_no_host_dependencies() {
    let output = Command::new(env!("CARGO"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "tree",
            "--locked",
            "--offline",
            "--all-features",
            "--prefix",
            "none",
            "-p",
            "reiclaw-character",
        ])
        .output()
        .expect("run cargo tree");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Some(name) = line.split_whitespace().next() else {
            continue;
        };
        let host_crate = name.starts_with("reiclaw-") && name != "reiclaw-character";
        let forbidden = matches!(name, "rusqlite" | "reqwest" | "tokio" | "hyper");
        assert!(
            !(host_crate || forbidden),
            "Move {name} into a host adapter to keep reiclaw-character pure"
        );
    }
}
