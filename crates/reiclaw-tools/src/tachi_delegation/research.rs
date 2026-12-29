//! One owner-approved gathering job, using the ordinary Staff start and ledger.
//! The supervisor's profile, not the prose in the brief, enforces the limits.
use super::*;

use crate::tachi_staff::RESEARCH_SECONDS;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Brief {
    decision: String,
    ruled_out: String,
    stop_when: String,
}

pub(super) fn schema() -> Value {
    json!({
        "type":"object", "additionalProperties":false,
        "description":"For deep research only. Use the owner's research harness. Put the question in task. One approved read-only gathering job, at most 15 minutes. Do not include conversation, personal data, context_brief or other references. Keep chat available while it runs.",
        "properties":{
            "decision":{"type":"string","description":"Which decision will the evidence inform?"},
            "ruled_out":{"type":"string","description":"Excluded options, or None."},
            "stop_when":{"type":"string","description":"Which evidence is sufficient to stop?"}
        },
        "required":["decision","ruled_out","stop_when"]
    })
}

impl Brief {
    pub(super) fn prepare(&self, start: &StartArgs) -> Result<String, ToolResult> {
        if start.context_brief.is_some()
            || start.issue_ref.is_some()
            || start.pr_ref.is_some()
            || start.flow_id.is_some()
        {
            return Err(failure(
                "invalid_arguments",
                "Research accepts only the question and research brief.",
            ));
        }
        for text in [
            &start.task,
            &self.decision,
            &self.ruled_out,
            &self.stop_when,
        ] {
            if text.trim().is_empty() || text.len() > MAX_TASK_CONTEXT_BRIEF_BYTES {
                return Err(failure(
                    "invalid_arguments",
                    "Supply a question, decision, excluded options and stopping condition of up to 4096 bytes each.",
                ));
            }
            if prepare_outbound_task_with_brief(text, None).is_err()
                || reiclaw_providers::scrub_secret_patterns(text) != *text
            {
                return Err(failure(
                    "forbidden_content",
                    "Remove private or privileged content from the research brief.",
                ));
            }
        }
        let task = format!(
            "Gather evidence only. One read-only job, at most {RESEARCH_SECONDS} seconds. Return sources with locations, short extracts and uncertainties. Report partial evidence before the deadline.\nQuestion: {}\nDecision: {}\nExcluded options: {}\nStop when: {}",
            start.task.trim(),
            self.decision.trim(),
            self.ruled_out.trim(),
            self.stop_when.trim()
        );
        if task.len() > 16_384 {
            return Err(failure(
                "invalid_arguments",
                "The complete research brief exceeds 16384 bytes.",
            ));
        }
        Ok(task)
    }
}
