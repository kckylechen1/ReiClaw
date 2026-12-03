//! Foreground authority and the session owner's receipt writer for one provider call.
use anyhow::{Context as _, Result};
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;

type Record = dyn Fn(&str, Uuid, Option<&Value>) -> Result<()> + Send + Sync;

#[derive(Clone)]
pub struct Context {
    pub conversation: Uuid,
    pub turn: Uuid,
    writer: Arc<Record>,
}

impl Context {
    pub fn new(
        conversation: Uuid,
        turn: Uuid,
        writer: impl Fn(&str, Uuid, Option<&Value>) -> Result<()> + Send + Sync + 'static,
    ) -> Self {
        Self {
            conversation,
            turn,
            writer: Arc::new(writer),
        }
    }

    pub fn record(&self, id: &str, binding: Uuid, receipt: Option<&Value>) -> Result<()> {
        (self.writer)(id, binding, receipt)
    }
}

tokio::task_local! { pub static FOREGROUND: Context; }

pub fn current() -> Result<Context> {
    FOREGROUND
        .try_with(Clone::clone)
        .ok()
        .context("Tachi inference requires a default-agent foreground chat turn")
}
