//! Correlate foreground broker calls with their owning session before invocation.
use super::SqliteSessionBackend;
use anyhow::{Result, ensure};
use rusqlite::params;
use serde_json::{Value, json};

impl SqliteSessionBackend {
    /// Original (turn, invocation, binding) for recent unresolved calls in this conversation.
    pub fn pending_inference(
        &self,
        session: &str,
        conversation: &str,
        current_turn: &str,
    ) -> Result<Vec<(String, String, String)>> {
        // Tachi v1 expires invocation bindings five minutes after issue.
        let cutoff = reiclaw_api::time::format_rfc3339(
            jiff::Timestamp::now().checked_sub(jiff::SignedDuration::from_secs(300))?,
        );
        let conn = self.read_conn();
        let mut statement = conn.prepare_cached(
            "SELECT turn,id,binding FROM inference_calls
             WHERE session_key=?1 AND conversation=?2 AND turn!=?3
               AND receipt IS NULL AND updated_at>?4
             ORDER BY updated_at DESC LIMIT 4",
        )?;
        Ok(statement
            .query_map(
                params![session, conversation, current_turn, cutoff],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn record_inference(
        &self,
        session: &str,
        conversation: &str,
        turn: &str,
        id: &str,
        binding: &str,
        receipt: Option<&Value>,
    ) -> Result<()> {
        let conn = self.conn.lock();
        let now = reiclaw_api::time::format_rfc3339(jiff::Timestamp::now());
        if let Some(receipt) = receipt {
            // Store accounting and outcome only. Input, output and tool arguments
            // belong to the conversation's normal privacy and history policy.
            let usage = receipt.get("usage").filter(|v| v.is_object()).map(|v| {
                json!({
                    "input_tokens":v["input_tokens"].as_u64(),
                    "output_tokens":v["output_tokens"].as_u64(),
                    "cost_micros":v["cost_micros"].as_u64()
                })
            });
            let mut public = json!({"attempt":receipt["attempt"].as_str(),"state":receipt["state"].as_str(),
                "model":receipt["model"].as_str(),"served_model":receipt["served_model"].as_str(),
                "delivery":receipt["delivery"].as_str(),"provider_state":receipt["provider_state"].as_str(),
                "usage":usage});
            if let Some(
                detail @ ("local_pre_send"
                | "transport"
                | "upstream_auth"
                | "rate_limited"
                | "upstream_unavailable"
                | "upstream_rejected"),
            ) = receipt["detail"].as_str()
            {
                public["detail"] = json!(detail);
            }
            if let Some(seconds) = receipt["retry_after_secs"].as_u64() {
                public["retry_after_secs"] = json!(seconds);
            }
            let matched = conn.execute(
                "UPDATE inference_calls SET receipt=?6, updated_at=?7
                 WHERE id=?4 AND binding=?5 AND session_key=?1 AND conversation=?2 AND turn=?3
                   AND (receipt IS NULL OR receipt=?6)",
                params![
                    session,
                    conversation,
                    turn,
                    id,
                    binding,
                    public.to_string(),
                    now
                ],
            )?;
            ensure!(
                matched == 1,
                "Missing or conflicting foreground inference correlation"
            );
        } else {
            conn.execute(
                "INSERT INTO inference_calls(session_key,conversation,turn,id,binding,updated_at)
                VALUES(?1,?2,?3,?4,?5,?6)",
                params![session, conversation, turn, id, binding, now],
            )?;
        }
        Ok(())
    }
}
