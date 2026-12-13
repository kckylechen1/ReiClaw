//! Operator-only correlation metadata in the existing best-effort JSONL log.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{EventCategory, LogEvent, Severity, reader::scan_window, record_event};

const ACTION: &str = "node_receipt";
const LIMIT: usize = 128;

pub(crate) fn is_reserved(event: &LogEvent) -> bool {
    event.event.action.eq_ignore_ascii_case(ACTION)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Prompted,
    Granted,
    Denied,
    TimedOut,
    Admitted,
    PossiblySent,
    Succeeded,
    Failed,
    NotSent,
    Unknown,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Receipt {
    pub turn_id: String,
    pub agent: String,
    pub session_sha256: String,
    pub run_id: String,
    pub steering_round: usize,
    pub iteration: usize,
    pub index: usize,
    pub tool_call_sha256: String,
    pub device: String,
    pub capability: String,
    pub stage: Stage,
    pub approval_id: Option<String>,
    pub connection_id: Option<String>,
    pub revision: Option<u64>,
    pub call_id: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct TimedReceipt {
    pub timestamp: String,
    #[serde(flatten)]
    pub receipt: Receipt,
}

#[derive(Debug, Serialize)]
pub struct Page {
    pub events: Vec<TimedReceipt>,
    /// More matching rows exist in the current file. Rotation and dropped
    /// writes cannot be detected from this projection.
    pub truncated: bool,
}

pub fn record(receipt: &Receipt) {
    let Ok(attributes) = serde_json::to_value(receipt) else {
        return;
    };
    let mut event = LogEvent::new(Severity::Info, ACTION, EventCategory::Tool);
    event.trace_id = Some(receipt.turn_id.clone());
    event.attributes = attributes;
    record_event(event);
}

/// Caller must authorize operator access and resolve the session scope.
pub fn load(path: &Path, turn_id: &str, agent: &str, session_sha256: &str) -> anyhow::Result<Page> {
    let window = scan_window(path, None, LIMIT, |event| {
        if event.event.action != ACTION
            || event.event.category != EventCategory::Tool.as_str()
            || event.trace_id.as_deref() != Some(turn_id)
        {
            return None;
        }
        let receipt: Receipt = serde_json::from_value(event.attributes).ok()?;
        if receipt.turn_id != turn_id
            || receipt.agent != agent
            || receipt.session_sha256 != session_sha256
        {
            return None;
        }
        Some(TimedReceipt {
            timestamp: event.timestamp,
            receipt,
        })
    })?;
    Ok(Page {
        events: window.events,
        truncated: !window.at_end,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LogConfig, LogFilter, find_event_by_id, load_page};
    use std::io::Write;

    fn receipt() -> Receipt {
        Receipt {
            turn_id: "turn".into(),
            agent: "agent".into(),
            session_sha256: "session-digest".into(),
            run_id: "run".into(),
            steering_round: 0,
            iteration: 1,
            index: 0,
            tool_call_sha256: "tool-digest".into(),
            device: "device".into(),
            capability: "read".into(),
            stage: Stage::PossiblySent,
            approval_id: Some("approval".into()),
            connection_id: Some("generation".into()),
            revision: Some(7),
            call_id: Some("call".into()),
        }
    }

    #[test]
    fn persisted_receipt_is_absent_from_broadcast_and_ordinary_reads() {
        let _writer = crate::writer::WRITER_TEST_LOCK.lock();
        let _hook = crate::broadcast::HOOK_TEST_LOCK.lock();
        let tmp = tempfile::tempdir().unwrap();
        crate::init_from_config(&LogConfig::default(), tmp.path());
        let (tx, mut rx) = tokio::sync::broadcast::channel(64);
        crate::set_broadcast_hook(tx);

        let ordinary = || {
            let mut event = LogEvent::new(Severity::Info, "ordinary", EventCategory::Tool);
            event.trace_id = Some("turn".into());
            let id = event.id.clone();
            record_event(event);
            id
        };
        let before = ordinary();
        record(&receipt());
        let after = ordinary();
        crate::clear_broadcast_hook();
        loop {
            let frame = rx.try_recv().unwrap();
            assert_ne!(frame["event"]["action"], ACTION);
            if frame["id"] == after {
                break;
            }
        }

        crate::flush_for_test().unwrap();
        let path = crate::runtime_trace_path().unwrap();
        let persisted = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str::<LogEvent>(line).ok())
            .find(is_reserved)
            .unwrap();
        assert_eq!(persisted.attributes["stage"], "possibly_sent");
        let page = load(&path, "turn", "agent", "session-digest").unwrap();
        assert_eq!(page.events.len(), 1);
        assert!(!page.truncated);
        assert!(find_event_by_id(&path, &persisted.id).unwrap().is_none());
        assert!(
            load_page(&path, &LogFilter::default(), 10)
                .unwrap()
                .events
                .iter()
                .all(|event| !is_reserved(event))
        );
        let explicit = LogFilter {
            action: Some(ACTION.into()),
            ..Default::default()
        };
        assert!(load_page(&path, &explicit, 1).unwrap().events.is_empty());
        let mut filter = LogFilter {
            trace_id: Some("turn".into()),
            ..Default::default()
        };
        let newest = load_page(&path, &filter, 1).unwrap();
        assert_eq!(newest.events[0].id, after);
        filter.until_line_offset = newest.next_cursor_line_offset;
        assert_eq!(load_page(&path, &filter, 1).unwrap().events[0].id, before);
    }

    #[test]
    fn projection_limits_only_exact_matches_and_drops_untyped_data() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let mut event = LogEvent::new(Severity::Info, ACTION, EventCategory::Tool);
        event.trace_id = Some("turn".into());
        event.message = Some("private-message".into());
        event.attributes = serde_json::to_value(receipt()).unwrap();
        event.attributes["extra"] = "private-extra".into();
        let mut append =
            |row: &LogEvent| writeln!(file, "{}", serde_json::to_string(row).unwrap()).unwrap();
        for index in 0..=LIMIT {
            event.attributes["index"] = index.into();
            append(&event);
        }
        for key in ["agent", "turn_id", "session_sha256", "stage"] {
            let mut other = event.clone();
            other.attributes[key] = "other".into();
            append(&other);
        }
        event.trace_id = Some("other".into());
        append(&event);

        let page = load(file.path(), "turn", "agent", "session-digest").unwrap();
        assert!(page.truncated);
        assert_eq!(page.events.len(), LIMIT);
        for (index, timed) in page.events.iter().enumerate() {
            assert_eq!(timed.receipt.index, index + 1);
        }
        let json = serde_json::to_value(&page).unwrap();
        assert_eq!(json["events"][0]["call_id"], "call");
        assert_eq!(json["events"][0]["timestamp"], event.timestamp);
        assert!(!json.to_string().contains("private-"));
    }
}
