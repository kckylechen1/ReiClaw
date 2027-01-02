//! Canonical filenames for the Agent Skills spec.

/// Canonical manifest filename per the open Agent Skills spec.
pub const SKILL_MANIFEST_FILENAME: &str = "SKILL.md";

/// Pre-spec manifest filenames still accepted by the audit loader for
/// back-compat with installed skills.
pub const SKILL_DEPRECATED_MANIFESTS: &[&str] = &["SKILL.toml", "manifest.toml"];

/// Archive root for skills removed from bundles.
pub const SKILL_ARCHIVE_DIR_NAME: &str = "_deleted";
