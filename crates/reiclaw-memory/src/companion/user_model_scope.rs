pub use reiclaw_character::user_model::*;

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> ApplicabilityContext {
        ApplicabilityContext::new("main", "telegram.work", "telegram.work/alice")
    }

    #[test]
    fn grammar_roundtrips() {
        for raw in [
            "global",
            "agent:main",
            "channel:telegram.work",
            "session:s1",
        ] {
            assert_eq!(
                Scope::parse(raw).map(|s| s.to_string()),
                Some(raw.to_string())
            );
        }
        for bad in [
            "",
            "global ",
            "task:x",
            "agent:",
            ":",
            "agent",
            "planet:earth",
        ] {
            assert!(Scope::parse(bad).is_none(), "'{bad}' must be rejected");
        }
    }

    #[test]
    fn applicability_matrix() {
        let c = ctx();
        assert!(c.applies_str("global"));
        assert!(c.applies_str("agent:main"));
        assert!(c.applies_str("channel:telegram.work"));
        assert!(c.applies_str("session:telegram.work/alice"));
        assert!(!c.applies_str("agent:other"));
        assert!(!c.applies_str("channel:slack.team"));
        assert!(!c.applies_str("session:elsewhere"));
    }

    /// The reviewer's live leak: a session.trading preference must NOT
    /// project into an unrelated conversation.
    #[test]
    fn scoped_revision_stays_in_its_scope() {
        let trading = ApplicabilityContext::new("main", "telegram.work", "telegram.work/alice");
        let casual = ApplicabilityContext::new("main", "telegram.work", "telegram.work/bob");
        assert!(trading.applies_str("session:telegram.work/alice"));
        assert!(
            !casual.applies_str("session:telegram.work/alice"),
            "a session-scoped revision must not leak into other sessions"
        );
    }
}
