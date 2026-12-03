//! Correlate foreground broker calls with their owning session before invocation.
use super::SqliteSessionBackend;
use anyhow::{Result, ensure};
use rusqlite::params;
use serde_json::{Value, json};

impl SqliteSessionBackend {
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
            let public = json!({"attempt":receipt["attempt"].as_str(),"state":receipt["state"].as_str(),
                "model":receipt["model"].as_str(),"served_model":receipt["served_model"].as_str(),
                "delivery":receipt["delivery"].as_str(),"provider_state":receipt["provider_state"].as_str(),
                "usage":usage});
            let matched = conn.execute(
                "UPDATE inference_calls SET receipt=?6, updated_at=?7
                 WHERE id=?4 AND binding=?5 AND session_key=?1 AND conversation=?2 AND turn=?3",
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
            ensure!(matched == 1, "Missing foreground inference correlation");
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
