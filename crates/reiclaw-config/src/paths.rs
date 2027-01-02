//! Lexical path normalization for skill-bundle validation.

use std::path::{Component, Path, PathBuf};

/// Resolve `.` and `..` components lexically — never touches the
/// filesystem. Sufficient for "stays inside `<root>`" reasoning where the
/// path may not yet exist.
#[must_use]
pub fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}
