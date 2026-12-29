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

/// The local broker could not be reached before handing off an invocation.
#[derive(Debug, thiserror::Error)]
#[error("Tachi inference-unavailable: {0}")]
pub struct InferenceUnavailable(#[source] pub anyhow::Error);

// Never classify a failed receipt lookup after a possible send as a fresh
// availability failure. Keep protocol, privacy and broker refusals distinct.
fn before_send(error: anyhow::Error) -> anyhow::Error {
    use std::io::ErrorKind;
    if error.is::<tokio::time::error::Elapsed>()
        || error.downcast_ref::<std::io::Error>().is_some_and(|io| {
            matches!(
                io.kind(),
                ErrorKind::NotFound
                    | ErrorKind::ConnectionRefused
                    | ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::BrokenPipe
                    | ErrorKind::TimedOut
                    | ErrorKind::UnexpectedEof
            )
        })
    {
        InferenceUnavailable(error).into()
    } else {
        error
    }
}

/// A broker refusal. The real broker deliberately groups locked, unavailable,
/// or unauthorized credentials under the same `credential_denied` code.
#[derive(Debug, thiserror::Error)]
#[error("Tachi inference refused: {0}")]
pub(super) struct TachiRefusal(String);

impl TachiRefusal {
    fn terminal(frame: &Value) -> Self {
        let mut message = reason(&frame["state"]).to_owned();
        let detail = match frame["detail"].as_str() {
            Some("upstream_auth") => "upstream authentication refused",
            Some("rate_limited") => "upstream rate limited",
            Some("upstream_unavailable") => "upstream service unavailable",
            Some("upstream_rejected") => "upstream request rejected",
            _ => return Self(message),
        };
        message.push_str(&format!(" ({detail}"));
        if let Some(seconds) = frame["retry_after_secs"].as_u64() {
            message.push_str(&format!(", Retry-After {seconds}s"));
        }
        message.push(')');
        Self(message)
    }
}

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

fn encode_request(request: Value) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(&json!({"v":1,"request":request}))?;
    bytes.push(b'\n');
    ensure!(
        bytes.len() <= REQUEST_BYTES,
        "Tachi inference request exceeds the frame limit"
    );
    Ok(bytes)
}

async fn open_request(path: &Path, request: Value) -> Result<BufReader<UnixStream>> {
    let bytes = encode_request(request)?;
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
        ensure!(
            value["v"] == 1 && value.as_object().is_some_and(|fields| fields.len() == 2),
            "Invalid Tachi error envelope"
        );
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

// While connecting, the caller may drop the entire turn. The reserved cost
// is known to be zero until ownership passes to the socket writer.
struct Unsent<'a, F: FnMut(&Binding, Option<&Value>) -> Result<()>> {
    binding: &'a Binding,
    record: &'a mut F,
    admission: Option<Value>,
}

impl<F: FnMut(&Binding, Option<&Value>) -> Result<()>> Unsent<'_, F> {
    fn settle(&mut self) -> Result<()> {
        if let Some(mut local) = self.admission.take() {
            local["state"] = json!("client_not_sent");
            local["detail"] = json!("local_pre_send");
            (self.record)(self.binding, Some(&local))?;
        }
        Ok(())
    }
}

impl<F: FnMut(&Binding, Option<&Value>) -> Result<()>> Drop for Unsent<'_, F> {
    fn drop(&mut self) {
        // A dropped call cannot report a storage failure. Keep the recorded
        // admission available for reconciliation if settlement fails.
        let _ = self.settle();
    }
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
    record: impl FnMut(&Binding, Option<&Value>) -> Result<()>,
) -> Result<Reply> {
    invoke_with_events(
        path,
        conversation,
        turn,
        expected_model,
        call,
        record,
        |_| Ok(()),
    )
    .await
}

pub(super) async fn invoke_with_events(
    path: &Path,
    conversation: Uuid,
    turn: Uuid,
    expected_model: &str,
    call: Value,
    mut record: impl FnMut(&Binding, Option<&Value>) -> Result<()>,
    mut on_event: impl FnMut(&Value) -> Result<()>,
) -> Result<Reply> {
    let deadline_ms = call["deadline_ms"]
        .as_u64()
        .filter(|d| (1..=60_000).contains(d))
        .context("Invalid Tachi inference deadline")?;
    let deadline = Instant::now() + Duration::from_millis(deadline_ms);
    let (binding, admission) = timeout_at(deadline, async {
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
        if call["stream"] == true {
            ensure!(
                hello["capabilities"]
                    .as_array()
                    .is_some_and(|values| values.iter().any(|v| v == "stream")),
                "Tachi inference service does not support streaming"
            );
        }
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
                && admitted.get("attempt").is_some_and(Value::is_null),
            "Tachi did not admit the requested model"
        );
        Ok::<_, anyhow::Error>((binding, admitted))
    })
    .await
    .context("Tachi admission timed out")
    .and_then(|r| r)
    .map_err(before_send)?;
    record(&binding, None)?;
    let mut request = binding.request("invoke");
    request["call"] = call;
    let (mut socket, encoded) = {
        let mut unsent = Unsent {
            binding: &binding,
            record: &mut record,
            admission: Some(admission),
        };
        let prepared = timeout_at(deadline, async {
            ensure!(
                Instant::now() < deadline,
                "Tachi inference deadline elapsed before invoke"
            );
            let encoded = encode_request(request)?;
            let socket = connect_private(path).await?;
            ensure!(
                Instant::now() < deadline,
                "Tachi inference deadline elapsed before invoke"
            );
            Ok::<_, anyhow::Error>((socket, encoded))
        })
        .await
        .context("Tachi inference deadline elapsed before invoke")
        .and_then(|r| r);
        match prepared {
            Ok(pair) => {
                unsent.admission.take();
                pair
            }
            Err(error) => {
                unsent.settle()?;
                return Err(before_send(error));
            }
        }
    };
    let mut output = None;
    // Losing this future drops the invocation socket. Never detach a task that
    // could continue a paid call after the calling turn has been cancelled.
    let result = timeout_at(deadline, async {
        socket.write_all(&encoded).await?;
        let mut reader = BufReader::new(socket);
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
                on_event(&frame)?;
            } else {
                binding.check_receipt(&frame)?;
                return Ok::<_, anyhow::Error>(frame);
            }
        }
    })
    .await;
    let terminal = match result {
        Ok(Ok(frame)) => frame,
        Ok(Err(error))
            if error
                .downcast_ref::<TachiRefusal>()
                .is_some_and(|refusal| refusal.0 == "saturated") =>
        {
            // The broker rejected the invoke before acquiring a slot. Close
            // the admitted binding and save its authoritative attempt state.
            let terminal = control(path, binding.request("cancel"))
                .await
                .context("Tachi inference saturated; cancellation receipt unavailable")?;
            binding.check_receipt(&terminal)?;
            record(&binding, Some(&terminal))?;
            return Err(error);
        }
        Ok(Err(error)) if error.downcast_ref::<std::io::Error>().is_none() => return Err(error),
        // The request may already have been sent. Query once with exactly the
        // admitted binding. Tachi never replays output over the receipt socket.
        _ => receipt(path, &binding)
            .await
            .context("Tachi inference outcome unavailable after interruption")?,
    };
    record(&binding, Some(&terminal))?;
    if terminal["state"] != "completed" {
        return Err(TachiRefusal::terminal(&terminal).into());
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
