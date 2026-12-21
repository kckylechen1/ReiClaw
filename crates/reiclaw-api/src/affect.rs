//! Closed session-affect types shared across configuration, persistence, and runtime (ADR-028).
//!
//! Transient affect state lives per `(session_key, agent_alias)` inside `sessions.db`
//! and never mutates governed `Soul` traits (`soul.db`) or `UserModel` (`user_model.db`).

pub use reiclaw_character::affect::*;
