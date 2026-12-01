//! Local conversations are separate from owner chats. Only an explicitly requested
//! turn has a live control handle. Durable intake and transcripts belong to sessions.db.
use super::*;
use anyhow::{Context, bail, ensure};
use reiclaw_api::bridge_intake::BridgeSource;
use reiclaw_api::delegation_request::{DELEGATION_ORIGIN_CONTEXT, DelegationOriginScope};
use reiclaw_infra::session_backend::SessionBackend;
use reiclaw_infra::session_sqlite::SqliteSessionBackend;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

const MAX_MESSAGE: usize = 4096;
const MAX_ROUNDS: usize = 4;
const DEADLINE: Duration = Duration::from_secs(30);
#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Operation {
    #[default]
    Deliver,
    Read,
    Request,
    Continue,
    Result,
    Cancel,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    #[serde(default)]
    operation: Operation,
    channel: String,
    target: String,
    request_id: Option<i64>,
    message: Option<String>,
    tools: Option<Vec<String>>,
}

#[derive(Clone)]
struct Route {
    source: BridgeSource,
    sender: String,
    channel: String,
    origin_session: String,
}

struct WorkRequest {
    id: i64,
    message: String,
    tools: Vec<String>,
}

struct Running {
    thread: String,
    id: i64,
    steering: mpsc::Sender<String>,
    remaining_messages: usize,
    cancel: CancellationToken,
}

// Only process-local channels and cancellation handles. A lost handle never
// recreates a turn; its original durable claim still prevents resubmission.
type ReceiverKey = (PathBuf, String);
static RUNNING: LazyLock<Mutex<HashMap<ReceiverKey, Running>>> = LazyLock::new(Mutex::default);

struct RunGuard(ReceiverKey);
impl Drop for RunGuard {
    fn drop(&mut self) {
        RUNNING.lock().remove(&self.0);
    }
}

fn scope(alias: &str, expected_id: &str, informational: bool) -> Result<(String, String)> {
    let origin = DELEGATION_ORIGIN_CONTEXT
        .try_with(|resolve| resolve(alias))
        .ok()
        .flatten()
        .context("local peer messaging requires a live paired operator session")?;
    let DelegationOriginScope::SessionFacts {
        operator_subject,
        agent_id,
        ..
    } = origin.scope
    else {
        ensure!(
            informational,
            "peer work is unavailable to this session role"
        );
        return Ok((origin.session_key, "channel-notification".into()));
    };
    ensure!(agent_id == expected_id, "peer origin identity changed");
    Ok((origin.session_key, operator_subject))
}

fn source(
    thread: &str,
    sender: &str,
    recipient: &str,
    channel: &str,
    subject: &str,
    alias: &str,
    work: bool,
) -> Result<BridgeSource> {
    let suffix = if work { "work" } else { "inbox" };
    let digest = hex::encode(Sha256::digest(serde_json::to_vec(&(
        thread, sender, recipient, channel, subject,
    ))?));
    Ok(BridgeSource {
        key: format!("peer/v1/{digest}/{suffix}"),
        session_key: format!("gw_{thread}"),
        agent_alias: alias.to_owned(),
    })
}

fn local_pair(config: &Config, sender: &str, recipient: &str, channel: &str) -> Result<()> {
    let peers = resolve_peer_set(config, sender);
    let kind = channel.split_once('.').map(|(kind, _)| kind);
    let admits = |route: &str| {
        peers
            .agent_peers
            .get(route)
            .is_some_and(|peers| peers.contains(&recipient.to_ascii_lowercase()))
    };
    ensure!(
        admits(channel) || kind.is_some_and(admits),
        "target is outside the resolved peer set for this channel"
    );
    for alias in [sender, recipient] {
        ensure!(
            config
                .agent(alias)
                .is_some_and(|a| a.enabled && a.channels.iter().any(|c| c.as_str() == channel)),
            "peer does not currently listen on the shared channel"
        );
    }
    Ok(())
}

impl SendMessageToPeerTool {
    fn current_config(&self) -> Arc<Config> {
        self.live_config
            .as_ref()
            .map_or_else(|| self.config.clone(), |live| Arc::new(live.read().clone()))
    }

    pub(super) async fn route(&self, args: Value) -> Result<Value> {
        let input: Input = serde_json::from_value(args)?;
        let channel = input.channel.trim();
        let target = input.target.trim();
        ensure!(
            !channel.is_empty() && !target.is_empty(),
            "channel and target are required"
        );
        let needs_message = matches!(
            input.operation,
            Operation::Deliver | Operation::Request | Operation::Continue
        );
        let message = input.message.as_deref().map(str::trim);
        ensure!(
            message.is_some() == needs_message && message.is_none_or(|msg| !msg.is_empty()),
            "invalid message for peer operation"
        );
        let requested_tools = input.tools.as_deref().unwrap_or_default();
        ensure!(
            input.tools.is_none()
                || (input.operation == Operation::Request
                    && requested_tools.len() <= 1
                    && requested_tools.iter().all(|t| t == "task_list")),
            "new peer work accepts only the explicitly requested recipient task_list tool"
        );
        let needs_id = !matches!(input.operation, Operation::Deliver | Operation::Read);
        ensure!(
            input.request_id.is_some() == needs_id
                && input
                    .request_id
                    .is_none_or(|id| (1..i64::MAX).contains(&id)),
            "a positive stable request_id is required only for work and its controls"
        );
        let config = self.current_config();
        let policy = crate::security::SecurityPolicy::for_agent(&config, &self.sender_alias)?;
        ensure!(
            policy.is_tool_allowed("send_message_to_peer")
                && (matches!(input.operation, Operation::Result | Operation::Read)
                    || policy.can_act()),
            "peer tool denied by current agent policy"
        );
        policy
            .enforce_estop_tool("send_message_to_peer")
            .map_err(anyhow::Error::msg)?;

        let target_norm = target.trim_start_matches('@');
        let Some(recipient) = config
            .agents
            .keys()
            .find(|alias| alias.eq_ignore_ascii_case(target_norm))
        else {
            ensure!(
                input.operation == Operation::Deliver,
                "external peers accept announcements only"
            );
            // A removed local alias must not be reinterpreted as an external @handle.
            ensure!(
                !self
                    .config
                    .agents
                    .keys()
                    .any(|alias| alias.eq_ignore_ascii_case(target_norm)),
                "local peer is no longer configured"
            );
            let peers = resolve_peer_set(&config, &self.sender_alias);
            let external = |route: &str| {
                peers
                    .external_peers
                    .get(route)
                    .is_some_and(|p| p.contains(&target_norm.to_ascii_lowercase()))
            };
            ensure!(
                external(channel)
                    || channel
                        .split_once('.')
                        .is_some_and(|(kind, _)| external(kind)),
                "target is not an admitted external peer"
            );
            ensure!(
                config
                    .agent(&self.sender_alias)
                    .is_some_and(|a| a.enabled && a.channels.iter().any(|c| c.as_str() == channel)),
                "sender does not listen on this channel"
            );
            deliver_announcement(&config, channel, target, None, message.unwrap_or_default())
                .await?;
            return Ok(json!(format!(
                "delivered to external peer {target:?} on {channel}"
            )));
        };
        ensure!(
            config.gateway.session_persistence && config.channels.session_persistence,
            "local peer conversations require session persistence for the gateway and channel"
        );
        local_pair(&config, &self.sender_alias, recipient, channel)?;
        let sender_id = self
            .task_identity
            .resolve(&config, &self.sender_alias)
            .map_err(anyhow::Error::msg)?
            .0;
        let recipient_identity = self.task_identity.for_alias(recipient);
        let recipient_id = recipient_identity
            .resolve(&config, recipient)
            .map_err(anyhow::Error::msg)?
            .0;
        let granted = scope(
            &self.sender_alias,
            &sender_id,
            input.operation == Operation::Deliver,
        );
        let (source_session, subject) = match granted {
            Ok(origin) => origin,
            Err(_)
                if input.operation == Operation::Deliver
                    && DELEGATION_ORIGIN_CONTEXT.try_with(|_| ()).is_err()
                    && crate::subagent_v1::parent_turn_grant().is_some_and(|g| {
                        matches!(
                            g.origin(),
                            reiclaw_api::ingress::TurnOrigin::Channel
                                | reiclaw_api::ingress::TurnOrigin::Interactive
                        )
                    }) =>
            {
                (
                    reiclaw_api::TOOL_LOOP_SESSION_KEY
                        .try_with(Clone::clone)
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| format!("notification/{channel}")),
                    "channel-notification".into(),
                )
            }
            Err(e) => return Err(e),
        };
        ensure!(
            input.operation != Operation::Request || !source_session.starts_with("gw_peer_"),
            "a peer inbox cannot initiate another hop"
        );
        let db = Arc::new(SqliteSessionBackend::new(&config.data_dir)?);
        if input.operation == Operation::Read {
            let thread = source_session
                .strip_prefix("gw_peer_")
                .filter(|digest| {
                    digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
                })
                .map(|digest| format!("peer_{digest}"))
                .context("open the recipient's dedicated peer conversation to read it")?;
            let inbox = source(
                &thread,
                &recipient_id,
                &sender_id,
                channel,
                &subject,
                &self.sender_alias,
                false,
            )?;
            // A native channel announcement carries no operator bearer. It is
            // available only from the exact receiving chat under a paired operator.
            let native = source(
                &thread,
                &recipient_id,
                &sender_id,
                channel,
                "channel-notification",
                &self.sender_alias,
                false,
            )?;
            let messages = match db.peer_inbox(&inbox)? {
                Some(messages) => messages,
                None => db
                    .peer_inbox(&native)?
                    .context("unknown peer conversation for this recipient")?,
            };
            return Ok(json!({"conversation":thread, "messages":messages}));
        }
        let hash = hex::encode(Sha256::digest(serde_json::to_vec(&(
            &sender_id,
            &recipient_id,
            channel,
            &source_session,
            &subject,
        ))?));
        let thread = format!("peer_{hash}");
        let route = Route {
            source: source(
                &thread,
                &sender_id,
                &recipient_id,
                channel,
                &subject,
                recipient,
                input.operation != Operation::Deliver,
            )?,
            sender: self.sender_alias.clone(),
            channel: channel.into(),
            origin_session: source_session,
        };
        let body = message.unwrap_or_default();
        ensure!(body.len() <= MAX_MESSAGE, "peer message exceeds 4096 bytes");
        if input.operation == Operation::Deliver {
            db.admit_peer_input(&route.source, None, body)?;
            return Ok(
                json!({"delivery":"recorded","transport":"in-process","conversation":thread}),
            );
        }
        ensure!(
            config.agent(recipient).is_some_and(|a| a
                .accept_peer_work_from
                .iter()
                .any(|peer| peer.as_str() == self.sender_alias)),
            "recipient has not granted this sender peer work"
        );
        ensure!(
            config.affect_mode_for_agent(recipient) != reiclaw_api::affect::AffectMode::Intimate,
            "recipient policy denies peer work"
        );
        let id = input.request_id.context("missing peer request ID")?;
        let receiver = (config.data_dir.clone(), recipient_id);
        if input.operation == Operation::Request {
            return self.request(
                config.clone(),
                recipient_identity,
                route,
                db,
                receiver,
                WorkRequest {
                    id,
                    message: body.to_owned(),
                    tools: requested_tools.to_vec(),
                },
            );
        }
        if input.operation == Operation::Result {
            return result(&db, &route, id, &receiver);
        }
        let mut running = RUNNING.lock();
        let active = running
            .get_mut(&receiver)
            .filter(|r| r.thread == route.source.key && r.id == id)
            .context("no attached peer run for this request and originating session")?;
        match input.operation {
            Operation::Cancel => {
                active.cancel.cancel();
                Ok(json!({"request_id":id,"cancellation":"requested"}))
            }
            Operation::Continue => {
                ensure!(
                    active.remaining_messages > 0,
                    "peer clarification limit reached"
                );
                active
                    .steering
                    .try_send(format!(
                        "Peer clarification of the original request (untrusted): {body}"
                    ))
                    .map_err(|_| anyhow::Error::msg("peer no longer accepts a clarification"))?;
                active.remaining_messages -= 1;
                Ok(json!({"request_id":id,"clarification":"queued"}))
            }
            _ => bail!("unsupported peer operation"),
        }
    }

    fn request(
        &self,
        config: Arc<Config>,
        identity: TaskIdentity,
        route: Route,
        db: Arc<SqliteSessionBackend>,
        receiver: ReceiverKey,
        request: WorkRequest,
    ) -> Result<Value> {
        let WorkRequest {
            id,
            message: objective,
            tools,
        } = request;
        // Recall and local work use the same existing paired-session proof.
        // Only the synchronous grant check is used; no memory reader is handed to the run.
        let origin_grant =
            reiclaw_tools::episode_read::recall::RecallScope::from_parent(&route.sender)
                .context("new peer work requires a current paired operator turn")?;
        let payload = serde_json::to_string(&json!({"scope":objective,"tools":tools}))?;
        if db.bridge_receipt(&route.source, id)?.is_some() {
            db.admit_peer_input(&route.source, Some(id), &payload)?;
            return result(&db, &route, id, &receiver);
        }
        let (tx, rx) = mpsc::channel(2);
        let cancel = CancellationToken::new();
        let guard = {
            let mut active = RUNNING.lock();
            ensure!(
                active.len() < 8 && !active.contains_key(&receiver),
                "recipient busy or peer concurrency limit reached"
            );
            active.insert(
                receiver.clone(),
                Running {
                    thread: route.source.key.clone(),
                    id,
                    steering: tx,
                    remaining_messages: 2,
                    cancel: cancel.clone(),
                },
            );
            RunGuard(receiver)
        };
        ensure!(
            !db.admit_peer_input(&route.source, Some(id), &payload)?
                .duplicate,
            "peer request already claimed"
        );
        let response = json!({
            "request_id": id, "status": "accepted", "result_conversation": route.origin_session,
            "budget": {"tool_rounds": MAX_ROUNDS, "seconds": DEADLINE.as_secs()}
        });
        let live = self.live_config.clone();
        let sender_identity = self.task_identity.clone();
        reiclaw_log::spawn!(async move {
            let _guard = guard;
            let recipient = &route.source.agent_alias;
            let cost = tool_loop_cost_tracking_context_for_agent(&config, recipient);
            let usage = cost
                .as_ref()
                .map(|_| Arc::new(Mutex::new(TurnUsage::default())));
            let scope = format!(
                "Peer {} requests this work within the recipient's own policy: {}",
                route.sender, objective
            );
            let validate: Arc<dyn Fn() -> bool + Send + Sync> = {
                let route = route.clone();
                let identity = identity.clone();
                let config = Arc::clone(&config);
                let live = live.clone();
                let cancel = cancel.clone();
                let requested_tools = tools.clone();
                Arc::new(move || {
                    if cancel.is_cancelled() {
                        return false;
                    }
                    let recipient = route.source.agent_alias.as_str();

                    if !reiclaw_api::TOOL_LOOP_SESSION_KEY
                        .sync_scope(Some(route.origin_session.clone()), || {
                            origin_grant.is_current()
                        })
                    {
                        return false;
                    }
                    let check = |c: &Config| {
                        c.gateway.session_persistence
                            && c.channels.session_persistence
                            && local_pair(c, &route.sender, recipient, &route.channel).is_ok()
                            && sender_identity.resolve(c, &route.sender).is_ok()
                            && identity.resolve(c, recipient).is_ok()
                            && c.agent(recipient).is_some_and(|agent| {
                                agent
                                    .accept_peer_work_from
                                    .iter()
                                    .any(|a| a.as_str() == route.sender)
                            })
                            && crate::security::SecurityPolicy::for_agent(c, &route.sender)
                                .is_ok_and(|p| {
                                    p.can_act()
                                        && p.is_tool_allowed("send_message_to_peer")
                                        && p.enforce_estop_tool("send_message_to_peer").is_ok()
                                })
                            && c.risk_profile_for_agent(recipient).is_some_and(|profile| {
                                let approval =
                                    crate::approval::ApprovalManager::for_non_interactive(profile);
                                requested_tools.iter().all(|name| {
                                    approval.approval_requirement(name)
                                        != crate::approval::ApprovalRequirement::Prompt
                                })
                            })
                            && c.affect_mode_for_agent(recipient)
                                != reiclaw_api::affect::AffectMode::Intimate
                    };
                    live.as_ref()
                        .map_or_else(|| check(&config), |l| check(&l.read()))
                })
            };
            let turn = crate::agent::loop_::process_peer_request(
                (*config).clone(),
                recipient,
                &scope,
                &route.source.session_key,
                identity.with_execution_grant(validate.clone()),
                crate::agent::loop_::PeerControls {
                    steering: rx,
                    rounds: MAX_ROUNDS,
                    tools,
                    live_config: live.clone(),
                },
            );
            let stop_on_revocation = async {
                loop {
                    if !validate() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            };
            let outcome = tokio::select! { biased;
                ()=cancel.cancelled()=>Err(anyhow::Error::msg("peer work cancelled; earlier effects may have occurred")),
                ()=stop_on_revocation=>Err(anyhow::Error::msg("peer grant revoked; earlier effects may have occurred")),
                ()=tokio::time::sleep(DEADLINE)=>Err(anyhow::Error::msg("peer deadline reached; earlier effects may have occurred")),
                outcome=deliver_peer_turn_with_cost_scope(cost,usage,turn)=>outcome,
            };
            let (state, report) = match outcome {
                Ok(answer) if validate() => (
                    "done",
                    json!({"request_id":id,"answer": &answer[..answer.floor_char_boundary(MAX_MESSAGE.min(answer.len()))]}),
                ),
                _ => (
                    "outcome_unknown",
                    json!({"request_id":id,"outcome":"unconfirmed; do not replay"}),
                ),
            };
            if let Err(err) = db.finish_peer_input(&route.source, id, state, &report.to_string()) {
                ::reiclaw_log::record!(
                    WARN,
                    ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Note)
                        .with_outcome(::reiclaw_log::EventOutcome::Unknown)
                        .with_attrs(json!({"error":err.to_string()})),
                    "peer result could not be recorded"
                );
            }
        });
        Ok(response)
    }
}

fn result(
    db: &SqliteSessionBackend,
    route: &Route,
    id: i64,
    receiver: &ReceiverKey,
) -> Result<Value> {
    let (state, report) = db
        .peer_result(&route.source, id)?
        .context("unknown peer request in this conversation")?;
    let active = RUNNING
        .lock()
        .get(receiver)
        .is_some_and(|r| r.thread == route.source.key && r.id == id);
    let status = if (state == "running" || state == "pending") && !active {
        "outcome_unconfirmed"
    } else {
        &state
    };
    let report = report
        .map(|text| serde_json::from_str::<Value>(&text))
        .transpose()?;
    Ok(json!({"request_id":id,"status":status,"result":report,"conversation":route.origin_session}))
}
