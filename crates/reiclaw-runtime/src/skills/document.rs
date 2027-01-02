//! Parse canonical `SKILL.md` files.

use super::frontmatter::SkillFrontmatter;

#[derive(Debug, Clone, PartialEq)]
pub struct SkillDocument {
    pub frontmatter: SkillFrontmatter,
    pub body: String,
}

#[derive(Debug, thiserror::Error)]
pub enum DocumentParseError {
    #[error("SKILL.md is missing the leading `---` frontmatter delimiter")]
    MissingFrontmatter,

    #[error("SKILL.md frontmatter is missing required field `{0}`")]
    MissingRequiredField(&'static str),
}

impl SkillDocument {
    pub fn parse(content: &str) -> Result<Self, DocumentParseError> {
        let (frontmatter_src, body) =
            split_frontmatter(content).ok_or(DocumentParseError::MissingFrontmatter)?;
        let frontmatter = parse_frontmatter(&frontmatter_src)?;
        // Strip the conventional blank line that follows the closing `---`;
        // callers see the body content directly.
        let body = body.strip_prefix('\n').map(String::from).unwrap_or(body);
        Ok(Self { frontmatter, body })
    }
}

/// Splits `---\n...\n---\n` from the body. Mirrors `super::split_skill_frontmatter`
/// — extracted here so future readers don't drift on delimiter handling.
pub fn split_frontmatter(content: &str) -> Option<(String, String)> {
    let normalized = content.replace("\r\n", "\n");
    let rest = normalized.strip_prefix("---\n")?;
    if let Some(idx) = rest.find("\n---\n") {
        return Some((rest[..idx].to_string(), rest[idx + 5..].to_string()));
    }
    if let Some(frontmatter) = rest.strip_suffix("\n---") {
        return Some((frontmatter.to_string(), String::new()));
    }
    None
}

/// Flat `key: value` parser tightly typed to [`SkillFrontmatter`]. Handles
/// inline strings and YAML block scalars (`>-`, `>`, `|`, `|-`) for
/// `description`. Does not attempt nested mappings; the schema is flat by
/// design.
fn parse_frontmatter(src: &str) -> Result<SkillFrontmatter, DocumentParseError> {
    let mut fm = SkillFrontmatter::default();
    let mut multiline: Option<(String, Vec<String>)> = None;
    let mut collecting_tags = false;

    let flush = |fm: &mut SkillFrontmatter, key: &str, parts: &[String]| {
        let val = parts.join(" ");
        let val = val.trim();
        if val.is_empty() {
            return;
        }
        assign(fm, key, val);
    };

    for line in src.lines() {
        if let Some((ref key, ref mut parts)) = multiline {
            // A blank/whitespace-only line is a paragraph break *inside* the
            // block scalar, not a terminator — keep collecting. Only a
            // non-indented, non-empty line (a real next key) ends the scalar.
            // Mirrors `parse_simple_frontmatter` in skills/mod.rs so service
            // reads do not truncate multi-paragraph descriptions the
            // agent loader still sees.
            if line.starts_with(' ') || line.starts_with('\t') || line.trim().is_empty() {
                parts.push(line.trim().to_string());
                continue;
            }
            let (key_owned, parts_owned) = (key.clone(), std::mem::take(parts));
            flush(&mut fm, &key_owned, &parts_owned);
            multiline = None;
        }
        // YAML block list under `tags:` — consume `- item` continuation lines
        // until a non-list line. Mirrors the loader's parser so both readers
        // agree on tag syntax.
        if collecting_tags {
            let trimmed = line.trim();
            if let Some(item) = trimmed.strip_prefix("- ") {
                let tag = item.trim().trim_matches('"').trim_matches('\'');
                if !tag.is_empty() {
                    fm.tags.push(tag.to_string());
                }
                continue;
            }
            collecting_tags = false;
        }
        // Ignore nested metadata outside a recognized scalar or list.
        if line.starts_with([' ', '\t']) {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim().trim_matches('"').trim_matches('\'');
        if matches!(value, ">-" | ">" | "|" | "|-") {
            multiline = Some((key.to_string(), Vec::new()));
            continue;
        }
        if key == "tags" {
            if value.is_empty() {
                // Block list (`tags:` then `  - item` lines) follows.
                collecting_tags = true;
            } else {
                // Inline flow list: `[a, b, c]` (or a bare comma list).
                let inner = value.trim_start_matches('[').trim_end_matches(']');
                fm.tags = inner
                    .split(',')
                    .map(|t| t.trim().trim_matches('"').trim_matches('\'').to_string())
                    .filter(|t| !t.is_empty())
                    .collect();
            }
            continue;
        }
        assign(&mut fm, key, value);
    }
    if let Some((key, parts)) = multiline {
        flush(&mut fm, &key, &parts);
    }

    if fm.name.is_empty() {
        return Err(DocumentParseError::MissingRequiredField("name"));
    }
    if fm.description.is_empty() {
        return Err(DocumentParseError::MissingRequiredField("description"));
    }
    Ok(fm)
}

fn assign(fm: &mut SkillFrontmatter, key: &str, value: &str) {
    match key {
        "name" => fm.name = value.to_string(),
        "description" => fm.description = value.to_string(),
        "license" => fm.license = Some(value.to_string()),
        "author" => fm.author = Some(value.to_string()),
        "version" => fm.version = Some(value.to_string()),
        "category" => fm.category = Some(value.to_string()),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_minimal_canonical_frontmatter() {
        let content = "---\nname: code-review\ndescription: Reviews PRs.\n---\n# Body\n";
        let doc = SkillDocument::parse(content).unwrap();
        assert_eq!(doc.frontmatter.name, "code-review");
        assert_eq!(doc.frontmatter.description, "Reviews PRs.");
        assert_eq!(doc.body, "# Body\n");
    }

    #[test]
    fn parses_block_scalar_description() {
        let content = "---\nname: x\ndescription: >-\n  multi-line\n  description text\n---\n";
        let doc = SkillDocument::parse(content).unwrap();
        assert_eq!(doc.frontmatter.description, "multi-line description text");
    }

    #[test]
    fn parses_block_scalar_description_keeps_blank_line_paragraph_break() {
        // A blank line is a paragraph break *inside* a YAML block scalar, not a
        // terminator. SkillDocument and the runtime loader both preserve it.
        let content = "---\nname: x\ndescription: >-\n  para one\n\n  para two\n---\n# Body\n";
        let doc = SkillDocument::parse(content).unwrap();
        assert!(
            doc.frontmatter.description.contains("para one"),
            "first paragraph missing: {:?}",
            doc.frontmatter.description
        );
        assert!(
            doc.frontmatter.description.contains("para two"),
            "second paragraph after blank line was truncated: {:?}",
            doc.frontmatter.description
        );
        assert_eq!(doc.frontmatter.name, "x");
        assert_eq!(doc.body.trim(), "# Body");
    }

    #[test]
    fn parses_optional_flat_fields() {
        let content = "---\nname: x\ndescription: y\nlicense: MIT\nauthor: alice\nversion: 0.1.0\ncategory: coding\n---\n";
        let doc = SkillDocument::parse(content).unwrap();
        assert_eq!(doc.frontmatter.license.as_deref(), Some("MIT"));
        assert_eq!(doc.frontmatter.author.as_deref(), Some("alice"));
        assert_eq!(doc.frontmatter.version.as_deref(), Some("0.1.0"));
        assert_eq!(doc.frontmatter.category.as_deref(), Some("coding"));
    }

    #[test]
    fn rejects_missing_required_name() {
        let content = "---\ndescription: y\n---\n";
        let err = SkillDocument::parse(content).unwrap_err();
        assert!(matches!(
            err,
            DocumentParseError::MissingRequiredField("name")
        ));
    }

    #[test]
    fn rejects_missing_required_description() {
        let content = "---\nname: x\n---\n";
        let err = SkillDocument::parse(content).unwrap_err();
        assert!(matches!(
            err,
            DocumentParseError::MissingRequiredField("description")
        ));
    }

    #[test]
    fn rejects_missing_frontmatter_delimiter() {
        let content = "# No frontmatter\n";
        let err = SkillDocument::parse(content).unwrap_err();
        assert!(matches!(err, DocumentParseError::MissingFrontmatter));
    }

    #[test]
    fn parses_inline_and_block_tags() {
        let inline = "---\nname: x\ndescription: y\ntags: [slash, ops]\n---\n";
        assert_eq!(
            SkillDocument::parse(inline).unwrap().frontmatter.tags,
            vec!["slash", "ops"]
        );
        let block = "---\nname: x\ndescription: y\ntags:\n  - slash\n  - ops\n---\n";
        assert_eq!(
            SkillDocument::parse(block).unwrap().frontmatter.tags,
            vec!["slash", "ops"]
        );
    }

    #[test]
    fn nested_metadata_does_not_override_skill_description() {
        let content = "---\nname: x\ndescription: >-\n  skill description\nslash_options:\n  - name: q\n    description: option description\nversion: 0.2.0\n---\n# Body\n";
        let doc = SkillDocument::parse(content).unwrap();
        assert_eq!(doc.frontmatter.name, "x");
        assert_eq!(doc.frontmatter.description, "skill description");
        assert_eq!(doc.frontmatter.version.as_deref(), Some("0.2.0"));
        assert_eq!(doc.body, "# Body\n");
    }
}
