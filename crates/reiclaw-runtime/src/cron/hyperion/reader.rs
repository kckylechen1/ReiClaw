//! Fixed host read from the owner-selected Hyperion ledger. No agent tool
//! registration, arbitrary MCP arguments or forwarding of evidence text.
use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use reiclaw_config::schema::{Config, McpServerConfig, McpTransport};
use reiclaw_policy::estop::EstopHandle;
use reiclaw_tools::mcp_client::{McpRegistry, McpServer};
use serde::Deserialize;
use serde_json::json;
use url::{Host, Url};

const LIMIT: usize = 20;
const MAX_CURSOR_BYTES: usize = 4096;

pub(super) struct Page {
    pub(super) events: Vec<Event>,
    pub(super) next_cursor: String,
    pub(super) has_more: bool,
}

pub(super) struct Event {
    pub(super) event_id: String,
    pub(super) cursor: String,
    pub(super) eligible: bool,
    pub(super) trusted_critical: bool,
    pub(super) kind: String,
    pub(super) materiality: String,
}

pub(super) fn server(config: &Config) -> Result<&McpServerConfig> {
    let wake = config
        .gateway
        .hyperion_wake
        .as_ref()
        .context("Hyperion wake is off")?;
    wake.validate()?;
    ensure!(config.mcp.enabled, "Hyperion wake requires MCP");
    // Match the config validator's duplicate check, but never silently
    // normalize the owner's binding to a different name.
    let mut matches = config
        .mcp
        .servers
        .iter()
        .filter(|s| s.name.trim().eq_ignore_ascii_case(&wake.mcp_server));
    let bound = matches.next().context("Hyperion MCP server is missing")?;
    ensure!(
        bound.name == wake.mcp_server && matches.next().is_none(),
        "Hyperion MCP server binding is not unique and exact"
    );
    ensure!(
        matches!(bound.transport, McpTransport::Http),
        "Hyperion requires HTTP MCP"
    );
    let url = Url::parse(bound.url.as_deref().unwrap_or_default())
        .map_err(|_| anyhow::Error::msg("Invalid Hyperion MCP URL"))?;
    let loopback = match url.host() {
        Some(Host::Domain("localhost")) => true,
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    ensure!(
        (url.scheme() == "https" || (url.scheme() == "http" && loopback))
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "Hyperion MCP requires HTTPS or loopback HTTP without embedded credentials"
    );
    Ok(bound)
}

pub(super) async fn read(config: &Config, cursor: &str) -> Result<Page> {
    let bound = server(config)?;
    ensure!(
        cursor.len() <= MAX_CURSOR_BYTES,
        "Hyperion cursor exceeds limit"
    );
    let tool = format!("{}__hapi_risk", bound.name);
    let estop = config.security.estop.enabled.then(|| {
        let dir = config.config_path.parent().unwrap_or(Path::new("."));
        EstopHandle::for_config(&config.security.estop, dir)
    });
    if let Some(handle) = &estop {
        handle
            .enforce_tool(&tool)
            .map_err(|_| anyhow::Error::msg("Hyperion read blocked by emergency stop"))?;
    }
    tokio::time::timeout(Duration::from_secs(20), async {
        let peer = McpServer::connect_with_estop(bound.clone(), estop.clone())
            .await
            .map_err(|_| anyhow::Error::msg("Hyperion MCP connection failed"))?;
        // Index only this peer's advertised tools and recheck the live stop
        // at dispatch. The transport also enforces network stops and a 4 MiB cap.
        let registry = McpRegistry::from_servers(vec![peer])
            .await
            .with_estop(estop);
        let mut limit = LIMIT;
        loop {
            let args = json!({"action":"events_since", "cursor":cursor, "limit":limit});
            let output = registry
                .call_tool(&tool, args)
                .await
                .map_err(|_| anyhow::Error::msg("Hyperion events read failed"))?;
            if let Some(page) = decode(&output, cursor, limit)? {
                return Ok(page);
            }
            ensure!(limit > 1, "Hyperion event exceeds server response limit");
            limit /= 2;
        }
    })
    .await
    .map_err(|_| anyhow::Error::msg("Hyperion events read timed out"))?
}

#[derive(Deserialize)]
struct Call {
    #[serde(rename = "structuredContent")]
    structured: Structured,
    #[serde(default, rename = "isError")]
    failed: bool,
}

#[derive(Deserialize)]
struct Structured {
    result: Payload,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Payload {
    Complete(LedgerPage),
    Truncated { status: String, truncated: bool },
}

// The server can return a successful MCP response containing a truncation
// marker and preview. Accept only the complete structured ledger page.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LedgerPage {
    events: Vec<Record>,
    next_cursor: String,
    has_more: bool,
}

#[derive(Deserialize)]
struct Record {
    event_id: String,
    cursor: String,
    action: String,
    reason: String,
    suppressed: bool,
    #[serde(default)]
    legacy_transport: bool,
    trusted_critical: bool,
    bypass_quiet: bool,
    bypass_mute: bool,
    kind: String,
    materiality: String,
}

// None means that Hyperion explicitly reported truncation. Retry only that
// case, still starting at the same cursor and within the same deadline.
fn decode(output: &str, cursor: &str, limit: usize) -> Result<Option<Page>> {
    // The registry serializes both text and structured content with indentation.
    ensure!(
        output.len() <= 2 * 1024 * 1024,
        "Hyperion response exceeds limit"
    );
    let call: Call = serde_json::from_str(output)
        .map_err(|_| anyhow::Error::msg("Invalid or truncated Hyperion response"))?;
    ensure!(!call.failed, "Hyperion rejected events read");
    let page = match call.structured.result {
        Payload::Complete(page) => page,
        Payload::Truncated { status, truncated } => {
            ensure!(
                truncated && status == "truncated",
                "Invalid Hyperion truncation marker"
            );
            return Ok(None);
        }
    };
    ensure!(page.events.len() <= limit, "Invalid Hyperion page");
    ensure!(
        page.next_cursor.len() <= MAX_CURSOR_BYTES,
        "Hyperion cursor exceeds limit"
    );
    // An existing, empty ledger can bind the first empty request to its
    // zero-position cursor. A later empty read must preserve the input.
    if let Some(last) = page.events.last() {
        ensure!(
            page.next_cursor == last.cursor,
            "Hyperion page cursor mismatch"
        );
    } else {
        ensure!(
            !page.has_more && (cursor.is_empty() || page.next_cursor == cursor),
            "Inconsistent empty Hyperion page"
        );
    }
    let mut ids = HashSet::new();
    let mut positions = HashSet::from([cursor]);
    for record in &page.events {
        ensure!(
            !record.event_id.trim().is_empty()
                && record.event_id.len() <= 256
                && !record.event_id.chars().any(char::is_control)
                && ids.insert(&record.event_id),
            "Invalid or duplicate Hyperion event ID"
        );
        ensure!(
            !record.cursor.is_empty()
                && record.cursor.len() <= MAX_CURSOR_BYTES
                && positions.insert(record.cursor.as_str()),
            "Invalid or repeated Hyperion cursor"
        );
    }
    Ok(Some(Page {
        events: page
            .events
            .into_iter()
            .map(Record::validate)
            .collect::<Result<_>>()?,
        next_cursor: page.next_cursor,
        has_more: page.has_more,
    }))
}

impl Record {
    fn validate(self) -> Result<Event> {
        // Match Hyperion's closed WakeEventV1 vocabulary. Arbitrary upstream
        // text (including new_state.message) must never become a job prompt.
        ensure!(
            matches!(
                self.kind.as_str(),
                "agent_signal"
                    | "risk_alert"
                    | "regime_transition"
                    | "sector_transition"
                    | "sector_divergence"
                    | "breakout_failure"
                    | "weekly_deterioration"
                    | "factor_shock"
                    | "thesis_falsification"
                    | "thesis_announcement"
                    | "authorization_boundary"
                    | "portfolio_review"
            ) && matches!(self.materiality.as_str(), "info" | "warning" | "critical"),
            "Invalid Hyperion event classification"
        );
        let push = self.action == "push";
        ensure!(
            matches!(self.action.as_str(), "push" | "store_only" | "suppress")
                && self.suppressed == (self.action == "suppress")
                && !(push && self.materiality == "info"),
            "Invalid Hyperion routing decision"
        );
        // Go records trusted provenance even for a suppressed repeat, but
        // only a trusted push gets both bypass flags.
        let bypass = push && self.trusted_critical;
        ensure!(
            self.bypass_quiet == bypass
                && self.bypass_mute == bypass
                && (self.reason == "trusted_go_critical") == bypass
                && (!self.trusted_critical
                    || (self.kind == "risk_alert" && self.materiality == "critical")),
            "Inconsistent Hyperion critical provenance"
        );
        Ok(Event {
            event_id: self.event_id,
            cursor: self.cursor,
            eligible: push && !self.legacy_transport,
            trusted_critical: bypass && !self.legacy_transport,
            kind: self.kind,
            materiality: self.materiality,
        })
    }
}

#[cfg(test)]
mod tests;
