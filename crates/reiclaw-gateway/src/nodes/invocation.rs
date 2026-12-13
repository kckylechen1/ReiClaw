//! Bounded read-only invocation on the authenticated v2 socket.
use super::*;
use reiclaw_api::attribution::{Attributable, Role, ToolKind};
use reiclaw_api::node_capability::{self, NodeCapability};
use reiclaw_api::node_tools::NodeTools;
use reiclaw_api::tool::{Tool, ToolResult};
use reiclaw_runtime::agent::node_receipt::{Invocation, Stage};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot};

pub const CALL_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_PENDING: usize = 16;

pub(super) struct Pending {
    revision: u64,
    cap: String,
    sent: bool,
    receipt: Option<Invocation>,
    tx: oneshot::Sender<ToolResult>,
}

impl Pending {
    fn record(&self, stage: Stage) {
        if let Some(receipt) = &self.receipt {
            receipt.record(stage);
        }
    }

    // Only the path that removed this pending entry owns its terminal receipt.
    fn record_terminal(&self, success: Option<bool>) {
        self.record(terminal_stage(self.sent, success));
    }
}

fn terminal_stage(sent: bool, success: Option<bool>) -> Stage {
    match (sent, success) {
        (false, _) => Stage::NotSent,
        (true, None) => Stage::Unknown,
        (true, Some(true)) => Stage::Succeeded,
        (true, Some(false)) => Stage::Failed,
    }
}

pub(super) struct InvocationState {
    pub caps: Vec<String>,
    pub revision: u64,
    pub advertised: bool,
    pub tx: Option<mpsc::Sender<GatewayToNode>>,
    pending: HashMap<String, Pending>,
}

impl InvocationState {
    pub fn new() -> Self {
        Self {
            caps: Vec::new(),
            revision: 0,
            advertised: false,
            tx: None,
            pending: HashMap::new(),
        }
    }
    pub fn drain(&mut self, reason: &str) {
        for (_, pending) in self.pending.drain() {
            pending.record_terminal(None);
            let _ = pending.tx.send(ToolResult::err(reason));
        }
    }
}

pub fn args_digest(args: &serde_json::Value) -> String {
    hex::encode(Sha256::digest(args.to_string().as_bytes()))
}

impl NodeRegistry {
    pub(super) fn attach_invocations(&self, connection: &str) -> mpsc::Receiver<GatewayToNode> {
        let (tx, rx) = mpsc::channel(MAX_PENDING);
        if let Some(socket) = self.live.write().get_mut(connection) {
            socket.invocation.tx = Some(tx);
        }
        rx
    }

    pub(super) fn set_caps(&self, connection: &str, caps: Vec<String>, revision: u64) -> bool {
        let mut live = self.live.write();
        let Some(socket) = live.get_mut(connection) else {
            return false;
        };
        let state = &mut socket.invocation;
        if state.advertised && revision <= state.revision {
            return false;
        }
        if state.advertised {
            state.drain("capability_changed");
        }
        state.caps = caps;
        state.revision = revision;
        state.advertised = true;
        true
    }

    /// Close admission before draining, so shutdown cannot acquire new pending work.
    pub fn shutdown(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        let mut live = self.live.write();
        for socket in live.values_mut() {
            socket.invocation.drain("shutdown_unknown_outcome");
            let _ = socket.close_tx.send(true);
        }
        live.clear();
    }

    pub fn pending_invocations(&self) -> usize {
        self.live
            .read()
            .values()
            .map(|s| s.invocation.pending.len())
            .sum()
    }

    /// Revalidate at the writer, after dequeue. Mark possibly-sent before any await.
    pub(super) fn prepare_send(&self, connection: &str, frame: &GatewayToNode) -> bool {
        let GatewayToNode::Invoke {
            call_id, deadline, ..
        } = frame
        else {
            return false;
        };
        let Some((device, fingerprint)) = self.bound_identity(connection) else {
            return false;
        };
        let Some(store) = self.identities() else {
            return false;
        };
        store
            .with_active(&device, &fingerprint, || {
                let mut live = self.live.write();
                let Some(socket) = live.get_mut(connection) else {
                    return false;
                };
                let state = &mut socket.invocation;
                let estop_allows = self.estop.as_ref().is_none_or(|estop| {
                    state.pending.get(call_id).is_some_and(|p| {
                        let tool_name = format!("node:{device}:{}", p.cap);
                        estop.enforce_network(None).is_ok()
                            && estop.enforce_tool(&tool_name).is_ok()
                    })
                });
                let valid = !self.stopped.load(Ordering::SeqCst)
                    && estop_allows
                    && reiclaw_api::time::parse_rfc3339(deadline)
                        .is_ok_and(|d| d > jiff::Timestamp::now())
                    && state.pending.get(call_id).is_some_and(|p| {
                        p.revision == state.revision && state.caps.contains(&p.cap)
                    });
                if !valid {
                    if let Some(pending) = state.pending.remove(call_id) {
                        pending.record_terminal(None);
                        let _ = pending.tx.send(ToolResult::err("before_send_refused"));
                    }
                    return false;
                }
                if let Some(pending) = state.pending.get_mut(call_id) {
                    pending.sent = true;
                    pending.record(Stage::PossiblySent);
                }
                true
            })
            .unwrap_or(false)
    }

    pub(super) fn complete(&self, connection: &str, call_id: &str, result: ToolResult) {
        let Some((device, fingerprint)) = self.bound_identity(connection) else {
            return;
        };
        let Some(store) = self.identities() else {
            return;
        };
        store.with_active(&device, &fingerprint, || {
            let mut live = self.live.write();
            let Some(socket) = live.get_mut(connection) else {
                return;
            };
            if let Some(pending) = socket.invocation.pending.remove(call_id) {
                pending.record_terminal(Some(result.success));
                let _ = pending.tx.send(result);
            }
        });
    }

    fn finish_timeout(&self, connection: &str, call_id: &str) -> ToolResult {
        let pending = self
            .live
            .write()
            .get_mut(connection)
            .and_then(|socket| socket.invocation.pending.remove(call_id));
        if let Some(pending) = &pending {
            pending.record_terminal(None);
        }
        // A concurrent result/revoke/shutdown may have removed the record after
        // timeout won its select. Absence is never proof that nothing was sent.
        ToolResult::err(if pending.is_some_and(|pending| !pending.sent) {
            "timeout_before_send"
        } else {
            "timeout_unknown_outcome"
        })
    }

    async fn invoke_current(&self, device: &str, cap: &str, args: serde_json::Value) -> ToolResult {
        if !node_capability::invocable(cap).is_some_and(|spec| spec.validate_args(&args)) {
            return ToolResult::err("invalid_or_unsupported_capability");
        }
        if let Some(ref estop) = self.estop {
            if let Err(reason) = estop.enforce_network(None) {
                return ToolResult::err(reason);
            }
            let tool_name = format!("node:{device}:{cap}");
            if let Err(reason) = estop.enforce_tool(&tool_name) {
                return ToolResult::err(reason);
            }
        }
        let snapshot = {
            let live = self.live.read();
            live.values()
                .find(|socket| socket.device_id.as_deref() == Some(device))
                .map(|socket| {
                    if socket.invocation.advertised
                        && socket.invocation.caps.iter().any(|value| value == cap)
                    {
                        Ok((socket.connection_id.clone(), socket.invocation.revision))
                    } else {
                        Err("capability_unavailable")
                    }
                })
                .unwrap_or(Err("node_unavailable"))
        };
        match snapshot {
            Ok((connection, revision)) => {
                self.invoke(device, &connection, revision, cap, args).await
            }
            Err(reason) => ToolResult::err(reason),
        }
    }

    async fn invoke(
        &self,
        device: &str,
        connection: &str,
        revision: u64,
        cap: &str,
        args: serde_json::Value,
    ) -> ToolResult {
        if !node_capability::invocable(cap).is_some_and(|spec| spec.validate_args(&args)) {
            return ToolResult::err("invalid_or_unsupported_capability");
        }
        if let Some(ref estop) = self.estop {
            if let Err(reason) = estop.enforce_network(None) {
                return ToolResult::err(reason);
            }
            let tool_name = format!("node:{device}:{cap}");
            if let Err(reason) = estop.enforce_tool(&tool_name) {
                return ToolResult::err(reason);
            }
        }
        let Some((bound_device, fingerprint)) = self.bound_identity(connection) else {
            return ToolResult::err("stale_connection");
        };
        if bound_device != device {
            return ToolResult::err("identity_rejected");
        }
        let Some(store) = self.identities() else {
            return ToolResult::err("identity_unavailable");
        };
        let call_id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        let deadline = jiff::Timestamp::now() + jiff::SignedDuration::from_secs(2);
        let admitted = store
            .with_active(device, &fingerprint, || {
                let mut live = self.live.write();
                let socket = live.get_mut(connection).ok_or("stale_connection")?;
                let state = &mut socket.invocation;
                if self.stopped.load(Ordering::SeqCst) {
                    return Err("shutdown");
                }
                if !state.advertised
                    || state.revision != revision
                    || !state.caps.iter().any(|c| c == cap)
                {
                    return Err("capability_changed");
                }
                if state.pending.len() >= MAX_PENDING {
                    return Err("busy");
                }
                let sender = state.tx.as_ref().ok_or("unavailable")?;
                let frame = GatewayToNode::Invoke {
                    call_id: call_id.clone(),
                    connection_id: connection.into(),
                    cap: cap.into(),
                    cap_revision: revision,
                    args_digest: args_digest(&args),
                    args,
                    deadline: reiclaw_api::time::format_rfc3339(deadline),
                    grant_proof: None,
                };
                // Linearization order: pending first, then queue, under the same lock.
                state.pending.insert(
                    call_id.clone(),
                    Pending {
                        revision,
                        cap: cap.into(),
                        sent: false,
                        receipt: Invocation::capture(device, cap, connection, revision, &call_id),
                        tx,
                    },
                );
                if sender.try_send(frame).is_err() {
                    state.pending.remove(&call_id);
                    return Err("before_send_busy");
                }
                if let Some(pending) = state.pending.get(&call_id) {
                    pending.record(Stage::Admitted);
                }
                Ok(())
            })
            .unwrap_or(Err("identity_rejected"));
        if let Err(reason) = admitted {
            return ToolResult::err(reason);
        }
        // Drop cancellation also removes the pending entry. Wire work is never replayed.
        let _cleanup = PendingGuard {
            registry: self.clone(),
            connection: connection.into(),
            call_id: call_id.clone(),
        };
        match tokio::time::timeout(CALL_TIMEOUT, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => ToolResult::err("disconnected_unknown_outcome"),
            Err(_) => self.finish_timeout(connection, &call_id),
        }
    }
}

struct PendingGuard {
    registry: NodeRegistry,
    connection: String,
    call_id: String,
}
impl Drop for PendingGuard {
    fn drop(&mut self) {
        if let Some(socket) = self.registry.live.write().get_mut(&self.connection)
            && let Some(pending) = socket.invocation.pending.remove(&self.call_id)
        {
            pending.record_terminal(None);
        }
    }
}

struct NodeTool {
    registry: NodeRegistry,
    name: String,
    device: String,
    capability: &'static NodeCapability,
}
impl Attributable for NodeTool {
    fn role(&self) -> Role {
        Role::Tool(ToolKind::Plugin)
    }
    fn alias(&self) -> &str {
        &self.name
    }
}
#[async_trait::async_trait]
impl Tool for NodeTool {
    fn name(&self) -> &str {
        &self.name
    }
    fn description(&self) -> &str {
        self.capability.description
    }
    fn parameters_schema(&self) -> serde_json::Value {
        self.capability.parameters_schema()
    }
    async fn execute(&self, args: serde_json::Value) -> anyhow::Result<ToolResult> {
        Ok(self
            .registry
            .invoke_current(&self.device, self.capability.name, args)
            .await)
    }
}
impl NodeTools for NodeRegistry {
    fn tools(&self, allowed: &[String]) -> Vec<Box<dyn Tool>> {
        if self.stopped.load(Ordering::SeqCst) {
            return Vec::new();
        }
        let mut tools: Vec<Box<dyn Tool>> = Vec::new();
        // Long-lived Agents retain these authorized specs across connection changes.
        // Every execute resolves a new live snapshot; existing pending never migrate.
        for name in allowed {
            let Some((device, cap)) = name
                .strip_prefix("node:")
                .and_then(|name| name.split_once(':'))
            else {
                continue;
            };
            let Some(capability) = node_capability::invocable(cap) else {
                continue;
            };
            if !device.is_empty() && device != "*" && !tools.iter().any(|tool| tool.name() == name)
            {
                tools.push(Box::new(NodeTool {
                    registry: self.clone(),
                    name: name.clone(),
                    device: device.into(),
                    capability,
                }));
            }
        }
        tools
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_receipt_requires_writer_handoff_and_a_result_for_success() {
        assert!(matches!(terminal_stage(false, None), Stage::NotSent));
        assert!(matches!(terminal_stage(false, Some(true)), Stage::NotSent));
        assert!(matches!(terminal_stage(true, None), Stage::Unknown));
        assert!(matches!(terminal_stage(true, Some(true)), Stage::Succeeded));
        assert!(matches!(terminal_stage(true, Some(false)), Stage::Failed));
    }

    fn queued_registry() -> (NodeRegistry, String, String, mpsc::Receiver<GatewayToNode>) {
        let registry = NodeRegistry::new(2);
        let key = crate::device_identity::DeviceKeyPair::generate().unwrap();
        let store = registry.identities().unwrap();
        let code = store.issue_pairing_code(vec!["test.echo".into()]).unwrap();
        let identity = store.enroll(&code, key.public_key_hex()).unwrap();
        let (connection, _close) = registry.try_reserve().unwrap();
        registry
            .bind_identity(
                &connection.connection_id,
                identity.device_id.clone(),
                identity.key_fingerprint,
            )
            .unwrap();
        assert!(registry.set_caps(&connection.connection_id, vec!["test.echo".into()], 1));
        let receiver = registry.attach_invocations(&connection.connection_id);
        (
            registry,
            identity.device_id,
            connection.connection_id,
            receiver,
        )
    }

    #[tokio::test]
    async fn unsent_timeout_and_cancel_never_reach_writer() {
        let (registry, device, connection, mut wire) = queued_registry();
        let result = registry
            .invoke(
                &device,
                &connection,
                1,
                "test.echo",
                serde_json::json!({"text":""}),
            )
            .await;
        assert_eq!(result.error.as_deref(), Some("timeout_before_send"));
        assert!(!registry.prepare_send(&connection, &wire.recv().await.unwrap()));
        assert_eq!(registry.pending_invocations(), 0);
        let r = registry.clone();
        let d = device.clone();
        let c = connection.clone();
        let task = ::reiclaw_log::spawn!(async move {
            r.invoke(&d, &c, 1, "test.echo", serde_json::json!({"text":""}))
                .await
        });
        let frame = wire.recv().await.unwrap();
        assert_eq!(registry.pending_invocations(), 1);
        task.abort();
        let _ = task.await;
        assert_eq!(registry.pending_invocations(), 0);
        assert!(!registry.prepare_send(&connection, &frame));
    }

    #[tokio::test]
    async fn reduction_invalidates_queued_frame_before_send() {
        let (registry, device, connection, mut wire) = queued_registry();
        let r = registry.clone();
        let c = connection.clone();
        let task = ::reiclaw_log::spawn!(async move {
            r.invoke(&device, &c, 1, "test.echo", serde_json::json!({"text":""}))
                .await
        });
        let frame = wire.recv().await.unwrap();
        assert_eq!(registry.pending_invocations(), 1);
        assert!(registry.set_caps(&connection, vec![], 2));
        assert!(!registry.prepare_send(&connection, &frame));
        assert_eq!(
            task.await.unwrap().error.as_deref(),
            Some("capability_changed")
        );
        assert_eq!(registry.pending_invocations(), 0);
        assert!(!registry.set_caps(&connection, vec!["test.echo".into()], 1));
    }
    #[tokio::test]
    async fn timeout_after_terminal_removal_never_claims_before_send() {
        for terminal in ["result", "revoke", "shutdown"] {
            let (registry, device, connection, mut wire) = queued_registry();
            let r = registry.clone();
            let d = device.clone();
            let c = connection.clone();
            let task = ::reiclaw_log::spawn!(async move {
                r.invoke(&d, &c, 1, "test.echo", serde_json::json!({"text":""}))
                    .await
            });
            let frame = wire.recv().await.unwrap();
            assert!(registry.prepare_send(&connection, &frame));
            let GatewayToNode::Invoke { call_id, .. } = frame else {
                panic!("invoke")
            };
            match terminal {
                "result" => registry.complete(&connection, &call_id, ToolResult::ok("")),
                "revoke" => {
                    registry.revoke_device(&device).unwrap();
                }
                _ => registry.shutdown(),
            }
            assert_eq!(
                registry
                    .finish_timeout(&connection, &call_id)
                    .error
                    .as_deref(),
                Some("timeout_unknown_outcome")
            );
            task.await.unwrap();
            assert_eq!(registry.pending_invocations(), 0);
        }
    }

    #[tokio::test]
    async fn estop_blocks_node_invoke_and_queued_prepare_send() {
        let dir = tempfile::tempdir().unwrap();
        let state_path = dir.path().join("estop.json");
        let handle = reiclaw_policy::estop::EstopHandle::for_path(state_path.clone());

        let (registry, device, connection, mut wire) = queued_registry();
        let registry = Arc::new(registry.with_estop(Some(handle)));

        // Frozen node:<device>:<cap> blocks invoke before queuing.
        let frozen = reiclaw_policy::estop::EstopState {
            kill_all: false,
            network_kill: false,
            blocked_domains: Vec::new(),
            frozen_tools: vec![format!("node:{device}:test.echo")],
            updated_at: None,
        };
        std::fs::write(&state_path, serde_json::to_string(&frozen).unwrap()).unwrap();
        let frozen_res = registry
            .invoke(
                &device,
                &connection,
                1,
                "test.echo",
                serde_json::json!({"text": ""}),
            )
            .await;
        assert!(
            frozen_res
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("frozen")
        );

        // Clear state, enqueue frame, then engage network_kill before prepare_send runs.
        std::fs::write(
            &state_path,
            serde_json::to_string(&reiclaw_policy::estop::EstopState::default()).unwrap(),
        )
        .unwrap();
        let r = registry.clone();
        let d = device.clone();
        let c = connection.clone();
        let task = ::reiclaw_log::spawn!(async move {
            r.invoke(&d, &c, 1, "test.echo", serde_json::json!({"text": ""}))
                .await
        });
        let frame = wire.recv().await.unwrap();
        let net_kill = reiclaw_policy::estop::EstopState {
            kill_all: false,
            network_kill: true,
            blocked_domains: Vec::new(),
            frozen_tools: Vec::new(),
            updated_at: None,
        };
        std::fs::write(&state_path, serde_json::to_string(&net_kill).unwrap()).unwrap();
        assert!(!registry.prepare_send(&connection, &frame));
        assert_eq!(
            task.await.unwrap().error.as_deref(),
            Some("before_send_refused")
        );
    }
}
