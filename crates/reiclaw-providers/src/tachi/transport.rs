//! Version 1 uses a fresh private socket for each operation. Only `invoke` can
//! send upstream. A broken invocation may be followed by a receipt read only.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::time::{Instant, timeout, timeout_at};
use uuid::Uuid;

const ALIAS: &str = "openai.default";
const CONTROL_TIMEOUT: Duration = Duration::from_secs(3);
const CONTROL_BYTES: usize = 8192;
const REQUEST_BYTES: usize = 256 * 1024;
// The upstream has a 1 MiB response allowance; JSON encoding a normalized
// snapshot can introduce additional escaping.
const OUTPUT_BYTES: usize = 2 * 1024 * 1024;

/// Connect only to an owner-private socket served by the current user.
pub async fn connect_private(path: &Path) -> Result<UnixStream> {
    ensure!(path.is_absolute(), "Tachi socket path must be absolute");
    let parent =
        tokio::fs::symlink_metadata(path.parent().context("Socket needs a parent")?).await?;
    let node = tokio::fs::symlink_metadata(path).await?;
    let (local, _peer) = UnixStream::pair()?;
    let uid = local.peer_cred()?.uid();
    ensure!(
        parent.is_dir()
            && node.file_type().is_socket()
            && parent.uid() == uid
            && node.uid() == uid
            && (parent.mode() | node.mode()).trailing_zeros() >= 6,
        "Tachi socket and its directory must be private and owned by the current user"
    );
    let socket = UnixStream::connect(path).await?;
    ensure!(
        socket.peer_cred()?.uid() == uid,
        "Unexpected Tachi socket peer owner"
    );
    Ok(socket)
}

/// A broker refusal. The real broker deliberately groups locked, unavailable,
/// or unauthorized credentials under the same `credential_denied` code.
#[derive(Debug, thiserror::Error)]
#[error("Tachi inference refused: {0}")]
pub(super) struct TachiRefusal(String);

pub(super) struct Binding {
    pub id: String,
    pub binding: Uuid,
    pub conversation: Uuid,
    pub turn: Uuid,
}

impl Binding {
    fn request(&self, op: &str) -> Value {
        json!({"op":op,"id":self.id,"binding":self.binding.to_string(),
               "scope":scope(self.conversation, self.turn)})
    }

    fn check_receipt(&self, frame: &Value) -> Result<()> {
        ensure!(
            frame["v"] == 1
                && frame["id"] == self.id
                && frame["binding"] == self.binding.to_string()
                && frame["alias"] == ALIAS
                && frame["recipient"] == "api.openai.com",
            "Mismatched Tachi inference receipt"
        );
        Ok(())
    }
}

fn scope(conversation: Uuid, turn: Uuid) -> Value {
    json!({"agent":"default","purpose":"chat","conversation":conversation.to_string(),"turn":turn.to_string()})
}

pub(super) struct Reply {
    pub output: Vec<Value>,
    pub receipt: Value,
}

async fn open_request(path: &Path, request: Value) -> Result<BufReader<UnixStream>> {
    let mut bytes = serde_json::to_vec(&json!({"v":1,"request":request}))?;
    bytes.push(b'\n');
    ensure!(
        bytes.len() <= REQUEST_BYTES,
        "Tachi inference request exceeds the frame limit"
    );
    let mut socket = connect_private(path).await?;
    socket.write_all(&bytes).await?;
    Ok(BufReader::new(socket))
}

// Broker state and error names are protocol tokens. Do not copy arbitrary
// upstream bytes into logs or other error surfaces.
fn reason(value: &Value) -> &str {
    value
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 64
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b == b'_' || b.is_ascii_digit())
        })
        .unwrap_or("invalid_response")
}

async fn read_frame(reader: &mut BufReader<UnixStream>, cap: usize) -> Result<Value> {
    let mut bytes = Vec::new();
    reader
        .take((cap + 1) as u64)
        .read_until(b'\n', &mut bytes)
        .await?;
    ensure!(bytes.len() <= cap, "Oversized Tachi response frame");
    if bytes.last() != Some(&b'\n') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "Incomplete Tachi response frame",
        )
        .into());
    }
    let value: Value = serde_json::from_slice(&bytes).context("Invalid Tachi response frame")?;
    if let Some(error) = value.get("error") {
        return Err(TachiRefusal(reason(error).to_owned()).into());
    }
    Ok(value)
}

async fn control(path: &Path, request: Value) -> Result<Value> {
    timeout(CONTROL_TIMEOUT, async {
        let mut reader = open_request(path, request).await?;
        read_frame(&mut reader, CONTROL_BYTES).await
    })
    .await
    .context("Tachi inference control request timed out")?
}

pub(super) async fn receipt(path: &Path, binding: &Binding) -> Result<Value> {
    let frame = control(path, binding.request("receipt")).await?;
    binding.check_receipt(&frame)?;
    Ok(frame)
}

fn uuid_field(frame: &Value, field: &str) -> Result<Uuid> {
    Uuid::parse_str(frame[field].as_str().context("Missing Tachi UUID")?)
        .context("Invalid Tachi UUID")
}

pub(super) async fn invoke(
    path: &Path,
    conversation: Uuid,
    turn: Uuid,
    expected_model: &str,
    call: Value,
    mut record: impl FnMut(&Binding, Option<&Value>) -> Result<()>,
) -> Result<Reply> {
    let deadline_ms = call["deadline_ms"]
        .as_u64()
        .filter(|d| (1..=60_000).contains(d))
        .context("Invalid Tachi inference deadline")?;
    let deadline = Instant::now() + Duration::from_millis(deadline_ms);
    let binding = timeout_at(deadline, async {
        let hello = control(path, json!({"op":"hello"})).await?;
        ensure!(
            hello["v"] == 1 && hello["wire"] == "responses" && hello["alias"] == ALIAS,
            "Incompatible Tachi inference service"
        );
        ensure!(
            hello["capabilities"]
                .as_array()
                .is_some_and(|values| values.iter().any(|v| v == "uncapped_calls")),
            "Tachi inference service does not support uncapped calls"
        );
        if hello["paused"] == true {
            return Err(TachiRefusal("admission_paused".to_owned()).into());
        }
        ensure!(
            hello["paused"] == false,
            "Invalid Tachi inference availability"
        );
        let epoch = uuid_field(&hello, "epoch")?;
        let tick = hello["tick"]
            .as_u64()
            .context("Missing Tachi broker tick")?;
        let id = format!("{epoch}.{tick}.{}", Uuid::new_v4());
        let admitted = control(
            path,
            json!({"op":"admit","id":id,"scope":scope(conversation,turn),
            "alias":ALIAS,"call":call}),
        )
        .await?;
        let binding = Binding {
            id,
            binding: uuid_field(&admitted, "binding")?,
            conversation,
            turn,
        };
        binding.check_receipt(&admitted)?;
        ensure!(
            admitted["state"] == "admitted"
                && admitted["model"] == expected_model
                && admitted["attempt"].is_null(),
            "Tachi did not admit the requested model"
        );
        Ok::<_, anyhow::Error>(binding)
    })
    .await
    .context("Tachi admission timed out")??;
    record(&binding, None)?;
    ensure!(
        Instant::now() < deadline,
        "Tachi inference deadline elapsed before invoke"
    );

    let mut request = binding.request("invoke");
    request["call"] = call;
    let mut output = None;
    // Losing this future drops the invocation socket. Never detach a task that
    // could continue a paid call after the calling turn has been cancelled.
    let result = timeout_at(deadline, async {
        let mut reader = open_request(path, request).await?;
        loop {
            let mut frame = read_frame(&mut reader, OUTPUT_BYTES).await?;
            if frame.get("output").is_some() {
                ensure!(output.is_none(), "Duplicate Tachi output snapshot");
                output = Some(match frame["output"].take() {
                    Value::Array(items) => items,
                    _ => bail!("Invalid Tachi output snapshot"),
                });
            } else if frame.get("event").is_some() {
                // The terminal snapshot supersedes provisional events.
                ensure!(output.is_none(), "Tachi sent an event after final output");
            } else {
                binding.check_receipt(&frame)?;
                return Ok::<_, anyhow::Error>(frame);
            }
        }
    })
    .await;
    let terminal = match result {
        Ok(Ok(frame)) => frame,
        Ok(Err(error)) if error.downcast_ref::<std::io::Error>().is_none() => return Err(error),
        // The request may already have been sent. Query once with exactly the
        // admitted binding. Tachi never replays output over the receipt socket.
        _ => receipt(path, &binding)
            .await
            .context("Tachi inference outcome unavailable after interruption")?,
    };
    record(&binding, Some(&terminal))?;
    if terminal["state"] != "completed" {
        return Err(TachiRefusal(reason(&terminal["state"]).to_owned()).into());
    }
    ensure!(
        terminal["provider_state"] == "completed"
            && terminal["delivery"] == "written"
            && terminal["model"] == expected_model
            && terminal["served_model"] == expected_model
            && uuid_field(&terminal, "attempt").is_ok(),
        "Unconfirmed Tachi inference delivery"
    );
    let output = output.context("Tachi completed without a recoverable output snapshot")?;
    Ok(Reply {
        output,
        receipt: terminal,
    })
}

#[cfg(test)]
mod tests;
