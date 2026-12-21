use std::process::Command;
#[test]
fn standalone_graph_stays_synchronous_and_independent() {
    let output = Command::new(env!("CARGO"))
        .args([
            "tree",
            "--locked",
            "--offline",
            "--prefix",
            "none",
            "--edges",
            "normal,build",
            "-p",
            "reiclaw-character-server",
            "-p",
            "reiclaw-character-store",
            "-p",
            "reiclaw-character-service",
            "-p",
            "reiclaw-character-mcp",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let graph = String::from_utf8(output.stdout).unwrap();
    for name in [
        "reiclaw-runtime",
        "reiclaw-gateway",
        "reiclaw-memory",
        "reiclaw-tools",
        "reiclaw-providers",
        "reiclaw-workspace-hack",
        "reqwest",
        "tokio",
    ] {
        assert!(
            !graph
                .lines()
                .any(|l| l.split_whitespace().next() == Some(name)),
            "Remove {name} from the character graph: {graph}"
        );
    }
}
