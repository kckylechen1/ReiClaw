//! Owner-invoked discovery of the local Tachi inference broker.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

const HELLO: &[u8] = b"{\"v\":1,\"request\":{\"op\":\"hello\"}}\n";
const MAX_HELLO_BYTES: usize = 8192;

#[derive(Deserialize, Serialize)]
struct Capabilities {
    v: u32,
    alias: String,
    wire: String,
    capabilities: Vec<String>,
    paused: bool,
    active: u64,
    limits: Limits,
}

#[derive(Deserialize, Serialize)]
struct Limits {
    frame_bytes: u64,
    output_tokens: u64,
    deadline_ms: u64,
    inflight: u64,
    ttl_seconds: u64,
}

pub(crate) async fn run(socket: Option<&Path>, json: bool) -> Result<()> {
    let path = match socket {
        Some(path) => path.to_owned(),
        None => {
            let home = std::env::var_os("TACHI_HOME")
                .map(PathBuf::from)
                .or_else(|| std::env::home_dir().map(|p| p.join(".tachi")))
                .context("Set TACHI_HOME or pass --socket to locate the broker")?;
            home.join("inference/v1.sock")
        }
    };
    ensure!(path.is_absolute(), "Tachi socket path must be absolute");
    let report = tokio::time::timeout(Duration::from_secs(3), probe(&path))
        .await
        .context("Tachi inference discovery timed out")?
        .with_context(|| format!("Could not probe Tachi inference socket {}", path.display()))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        let state = if report.paused { "paused" } else { "unpaused" };
        println!("Broker {state} ({} active)", report.active);
        println!(
            "Advertised alias: {} ({}, protocol v{})",
            report.alias, report.wire, report.v
        );
        println!("Capabilities: {}", report.capabilities.join(", "));
        let limits = report.limits;
        println!(
            "Limits: {} bytes/frame, {} output tokens, {} ms deadline, {} in flight, {} s receipt TTL",
            limits.frame_bytes,
            limits.output_tokens,
            limits.deadline_ms,
            limits.inflight,
            limits.ttl_seconds
        );
    }
    Ok(())
}

async fn probe(path: &Path) -> Result<Capabilities> {
    let dir = path.parent().context("Socket needs a parent directory")?;
    let parent = tokio::fs::symlink_metadata(dir).await?;
    let node = tokio::fs::symlink_metadata(path).await?;
    // Use the kernel's peer credentials for both UIDs without an unsafe getuid call.
    let (local, _peer) = UnixStream::pair()?;
    let uid = local.peer_cred()?.uid();
    // The low six mode bits grant access to the group and other users.
    let private_modes = (parent.mode() | node.mode()).trailing_zeros() >= 6;
    ensure!(
        parent.is_dir()
            && node.file_type().is_socket()
            && parent.uid() == uid
            && node.uid() == uid
            && private_modes,
        "Tachi socket and its directory must be private and owned by the current user"
    );
    let mut socket = UnixStream::connect(path).await?;
    ensure!(
        socket.peer_cred()?.uid() == uid,
        "Unexpected Tachi socket peer owner"
    );
    socket.write_all(HELLO).await?;
    let mut bytes = Vec::new();
    BufReader::new(socket)
        .take((MAX_HELLO_BYTES + 1) as u64)
        .read_until(b'\n', &mut bytes)
        .await?;
    ensure!(
        bytes.len() <= MAX_HELLO_BYTES && bytes.last() == Some(&b'\n'),
        "Invalid Tachi discovery frame"
    );
    let report: Capabilities =
        serde_json::from_slice(&bytes).context("Invalid Tachi discovery response")?;
    ensure!(
        report.v == 1,
        "Unsupported Tachi discovery protocol v{}",
        report.v
    );
    // These identifiers go directly to a terminal in human-readable mode.
    for name in [&report.alias, &report.wire]
        .into_iter()
        .chain(&report.capabilities)
    {
        ensure!(
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
            "Invalid Tachi discovery identifier"
        );
    }
    Ok(report)
}

#[cfg(test)]
mod tests;
