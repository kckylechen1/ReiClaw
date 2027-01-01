//! Metadata-only owner query. Deliberately not registered as a model tool.
use jiff::Timestamp;
use serde::Deserialize;
use std::{collections::HashMap, time::Duration};

const LIMIT: usize = 20;
const MAX_BYTES: usize = 128 * 1024;

#[derive(Deserialize)]
struct Report {
    contract: String,
    observed_at: Timestamp,
    active_window_secs: u64,
    enabled_harnesses: Vec<String>,
    harnesses: HashMap<String, Coverage>,
    more: bool,
    items: Vec<Item>,
}

#[derive(Deserialize)]
struct Coverage {
    enabled: bool,
    state: String,
    sessions: Option<usize>,
    unavailable_sessions: Option<usize>,
    truncated: Option<bool>,
}

#[derive(Deserialize)]
struct Item {
    harness: String,
    session_id: String,
    title: Option<String>,
    project: Option<String>,
    started_at: Option<Timestamp>,
    last_activity_at: Option<Timestamp>,
    observed_state: String,
    open_ref: String,
}

fn label(raw: Option<&str>) -> &str {
    raw.filter(|s| {
        !s.trim().is_empty()
            && s.chars().count() <= 120
            && !s.contains(['/', '\\', '`', '<', '>', '\u{2028}', '\u{2029}'])
            && !s.chars().any(char::is_control)
            && !s.contains("tha_")
    })
    .unwrap_or("—")
}

fn render(report: Report, harness: &str) -> Option<String> {
    let coverage = report.harnesses.get(harness)?;
    if report.contract != "tachi.harness_activity.v1"
        || report.items.len() > LIMIT
        || coverage.enabled != report.enabled_harnesses.iter().any(|h| h == harness)
        || report.active_window_secs != 300
    {
        return None;
    }
    match (coverage.enabled, coverage.state.as_str()) {
        (false, "disabled") => return Some(format!("{harness} activity is disabled in Tachi.")),
        (true, "unavailable") => return None,
        (true, "ok") => {}
        _ => return None,
    }
    let missing = coverage.unavailable_sessions?;
    let total = coverage.sessions?;
    let partial = report.more || coverage.truncated? || missing > 0;
    let mut lines = vec![format!(
        "{harness} at {} (UTC). {} visible sessions, {missing} unreadable. {}",
        report.observed_at,
        total,
        if partial {
            "Partial view."
        } else {
            "Recent metadata only."
        }
    )];
    for item in report.items {
        let id = uuid::Uuid::parse_str(&item.session_id).ok()?;
        if item.harness != harness || item.open_ref != format!("{harness}://session/{id}") {
            return None;
        }
        let state = match item.observed_state.as_str() {
            "active_recently" => "activity in the last 5 minutes",
            "no_recent_activity" => "no recent activity",
            "unavailable" => "unavailable",
            _ => return None,
        };
        // Claude's v1 title can be a summary. Never display that field.
        let title = if harness == "codex" {
            format!(" · {}", label(item.title.as_deref()))
        } else {
            String::new()
        };
        let time = |t: Option<Timestamp>| t.map_or_else(|| "unknown".into(), |v| v.to_string());
        lines.push(format!(
            "- `{}`{title} · {state} · started {} · last {} · `{}`",
            label(item.project.as_deref()),
            time(item.started_at),
            time(item.last_activity_at),
            item.open_ref
        ));
    }
    lines.push("Activity cannot confirm completion. The original session may still be running. Open it to continue.".into());
    Some(lines.join("\n"))
}

/// No redirects, proxies, raw response passthrough, or alternate credentials.
pub async fn read(endpoint: &str, harness: &str, bearer: &str) -> Option<String> {
    let mut url = reqwest::Url::parse(endpoint).ok()?;
    if !matches!(harness, "codex" | "claude")
        || url.scheme() != "http"
        || !reiclaw_config::tachi::is_loopback_host(&url.host()?)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/mcp"
        || !bearer
            .strip_prefix("tha_")
            .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return None;
    }
    if url.host_str() == Some("localhost") {
        url.set_host(Some("127.0.0.1")).ok()?;
    }
    url.set_path("/harness-activity");
    // Older daemons reject the required flag. Never retry Claude on the legacy reader.
    let metadata = if harness == "claude" {
        "&require_metadata_only=true"
    } else {
        ""
    };
    url.set_query(Some(&format!("harness={harness}&limit={LIMIT}{metadata}")));
    let client = reiclaw_http::build_client_configured(|builder| {
        builder
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
    })
    .ok()?;
    let response = client.get(url).bearer_auth(bearer).send().await.ok()?;
    if response.status() != reqwest::StatusCode::OK {
        return None;
    }
    let (bytes, truncated) = reiclaw_http::read_bounded_body(response, Some(MAX_BYTES))
        .await
        .ok()?;
    if truncated {
        return None;
    }
    render(serde_json::from_slice(&bytes).ok()?, harness)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{header, method, path, query_param},
    };

    #[tokio::test]
    async fn activity_rejects_redirects_oversized_responses_and_unauthorized_filters() {
        let token = format!("tha_{}", "a".repeat(64));
        let server = MockServer::start().await;
        let endpoint = format!("{}/mcp", server.uri());
        for (harness, template) in [
            (
                "codex",
                ResponseTemplate::new(302)
                    .insert_header("location", format!("{}/other", server.uri())),
            ),
            (
                "claude",
                ResponseTemplate::new(200).set_body_string(" ".repeat(MAX_BYTES + 1)),
            ),
        ] {
            Mock::given(method("GET"))
                .and(path("/harness-activity"))
                .and(header("authorization", format!("Bearer {token}")))
                .and(query_param("harness", harness))
                .and(query_param("limit", "20"))
                .respond_with(template)
                .expect(1)
                .mount(&server)
                .await;
            assert!(read(&endpoint, harness, &token).await.is_none());
        }
        assert!(read(&endpoint, "codex,claude", &token).await.is_none());
        assert!(
            read(&format!("{endpoint}?redirect=1"), "claude", &token)
                .await
                .is_none()
        );
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn claude_requires_metadata_only_without_legacy_fallback() {
        let server = MockServer::start().await;
        Mock::given(query_param("harness", "claude"))
            .and(query_param("require_metadata_only", "true"))
            .respond_with(ResponseTemplate::new(400))
            .expect(1)
            .mount(&server)
            .await;
        assert!(
            read(
                &format!("{}/mcp", server.uri()),
                "claude",
                &format!("tha_{}", "a".repeat(64))
            )
            .await
            .is_none()
        );
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[test]
    fn activity_excludes_summaries_paths_and_other_harnesses() {
        let id = uuid::Uuid::new_v4();
        let mut data = json!({
            "contract":"tachi.harness_activity.v1","observed_at":"2026-12-29T10:00:00Z",
            "active_window_secs":300,"enabled_harnesses":["claude"], "more":false,
            "harnesses":{"claude":{"enabled":true,"state":"ok","sessions":1,"unavailable_sessions":0,"truncated":true}},
            "items":[{"harness":"claude","session_id":id.to_string(),"open_ref":format!("claude://session/{id}"),
                "observed_state":"no_recent_activity","title":"private summary","project":"/private/path","transcript":"private conversation"}]
        });
        let render_data =
            |v: &serde_json::Value| render(serde_json::from_value(v.clone()).unwrap(), "claude");
        let result = render_data(&data).unwrap();
        assert!(result.contains("Partial view") && result.contains("no recent activity"));
        assert!(!result.contains("private"));
        data["items"][0]["harness"] = json!("codex");
        assert!(render_data(&data).is_none());
        data["harnesses"]["claude"] = json!({"enabled":false,"state":"disabled"});
        data["enabled_harnesses"] = json!([]);
        let disabled = render_data(&data).unwrap();
        assert!(disabled.contains("disabled") && !disabled.contains(&id.to_string()));
    }
}
