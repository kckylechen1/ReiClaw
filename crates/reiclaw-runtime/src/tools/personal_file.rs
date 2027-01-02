//! The model selects an operation and relative note names. Only the runtime
//! can choose the directory, and all file operations go through the service.

use crate::personal_file::{
    ExpectedContentIdentity, MAX_LIST_ENTRIES, MoveDestination, MoveSource, PersonalFileError,
    PersonalFileResult, PersonalFileService, PersonalRelativePath, PersonalRootRef,
};
use crate::security::SecurityPolicy;
use async_trait::async_trait;
use reiclaw_api::policy::ToolOperation;
use reiclaw_api::tool::{Tool, ToolResult};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    List {
        path: Option<String>,
        limit: Option<usize>,
    },
    Stat {
        path: String,
    },
    Read {
        path: String,
    },
    Create {
        path: String,
        content: String,
    },
    Replace {
        path: String,
        content: String,
        expected_sha256: String,
    },
    Move {
        path: String,
        destination: String,
    },
    Delete {
        path: String,
    },
}

impl Request {
    fn operation(&self) -> ToolOperation {
        match self {
            Self::List { .. } | Self::Stat { .. } | Self::Read { .. } => ToolOperation::Read,
            Self::Create { .. }
            | Self::Replace { .. }
            | Self::Move { .. }
            | Self::Delete { .. } => ToolOperation::Act,
        }
    }
}

pub struct PersonalFileTool {
    security: Arc<SecurityPolicy>,
    service: PersonalFileService,
    root: PersonalRootRef,
}

impl PersonalFileTool {
    pub(super) const NAME: &'static str = "personal_file";

    pub(super) fn for_workspace(security: Arc<SecurityPolicy>) -> Option<Self> {
        if !security.is_tool_allowed(Self::NAME)
            || security
                .enforce_tool_operation(ToolOperation::Read, Self::NAME)
                .is_err()
        {
            return None;
        }
        let root =
            PersonalFileService::admit_notes(&security.workspace_dir, security.can_act()).ok()?;
        let service = PersonalFileService::new(vec![root.clone()], vec![]).ok()?;
        Some(Self {
            security,
            service,
            root,
        })
    }

    async fn dispatch(&self, request: Request) -> Result<PersonalFileResult, ToolResult> {
        let operation = request.operation();
        self.security
            .enforce_tool_operation(operation, Self::NAME)
            .map_err(|message| failure("policy_denied", &message))?;

        let root = &self.root;
        let service = &self.service;
        let checked = |raw: &str| {
            let path = PersonalRelativePath::parse(raw).map_err(file_error)?;
            // Policy only. The service resolves the actual target from the held descriptor.
            let target = Path::new(root.canonical_display()).join(raw);
            let allowed = match operation {
                ToolOperation::Read => self.security.is_resolved_path_readable(&target),
                ToolOperation::Act => {
                    self.security.is_resolved_path_allowed(&target)
                        && self.security.check_model_write_target(&target).is_ok()
                }
            };
            if !allowed || !self.security.is_path_allowed(raw) {
                return Err(failure(
                    "policy_denied",
                    "Note path blocked by security policy",
                ));
            }
            Ok(path)
        };
        match request {
            Request::List { path, limit } => {
                let dir = path.as_deref().map(checked).transpose()?;
                service
                    .list(root, dir.as_ref(), limit.unwrap_or(MAX_LIST_ENTRIES))
                    .await
            }
            Request::Stat { path } => service.stat_entry(root, &checked(&path)?).await,
            Request::Read { path } => service.read_text(root, &checked(&path)?).await,
            Request::Create { path, content } => {
                service
                    .create_text_no_clobber(root, &checked(&path)?, &content)
                    .await
            }
            Request::Replace {
                path,
                content,
                expected_sha256,
            } => {
                let expected =
                    ExpectedContentIdentity::from_hex(expected_sha256).map_err(file_error)?;
                service
                    .replace_text_if_expected(root, &checked(&path)?, &expected, &content)
                    .await
            }
            Request::Move { path, destination } => {
                service
                    .move_no_clobber(
                        MoveSource {
                            root,
                            path: &checked(&path)?,
                        },
                        MoveDestination {
                            root,
                            path: &checked(&destination)?,
                        },
                    )
                    .await
            }
            Request::Delete { path } => service.delete_to_trash(root, &checked(&path)?).await,
        }
        .map_err(file_error)
    }
}

fn failure(code: &str, message: &str) -> ToolResult {
    ToolResult::partial(json!({"error": code}), message)
}

// Service diagnostics can include absolute paths. Keep those out of model output.
fn file_error(error: PersonalFileError) -> ToolResult {
    use PersonalFileError::*;
    match error {
        Conflict { .. } => failure(
            "conflict",
            "Note changed. Read it again before replacing it.",
        ),
        NotFound(_) => failure("not_found", "Note or directory not found"),
        AlreadyExists(_) => failure("already_exists", "Destination already exists"),
        TooLarge { .. } => failure("too_large", "Note exceeds the 1 MiB limit"),
        TooManyEntries(_) | ScanLimitExceeded(_) => {
            failure("listing_limit", "Directory exceeds the listing limit")
        }
        NotText(_) => failure("not_text", "Note is not UTF-8 text"),
        Refused(_) => failure("refused", "Unsafe note path, target or content identity"),
        UnsupportedSafely(_) => failure("unsupported", "Operation cannot be performed safely"),
        Io(_) => failure("io_error", "Note operation failed"),
    }
}

#[async_trait]
impl Tool for PersonalFileTool {
    fn name(&self) -> &str {
        Self::NAME
    }

    fn operation(&self) -> Option<ToolOperation> {
        // A mixed tool must never qualify for a read-only delegation grant.
        Some(ToolOperation::Act)
    }

    fn description(&self) -> &str {
        "Manage UTF-8 notes up to 1 MiB under notes/. Create and move never overwrite. Replace requires the sha256 from read. Delete moves a file to local trash."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["list", "stat", "read", "create", "replace", "move", "delete"]},
                "path": {"type": "string", "description": "Note-relative path. Omit only to list the root."},
                "limit": {"type": "integer", "minimum": 0, "maximum": MAX_LIST_ENTRIES, "description": "List fails if more entries exist."},
                "content": {"type": "string", "description": "Full text for create or replace."},
                "expected_sha256": {"type": "string", "description": "Required for replace. Use the 64 hex digits from read."},
                "destination": {"type": "string", "description": "New note-relative path for move."}
            },
            "required": ["action"],
            "additionalProperties": false
        })
    }

    async fn execute(&self, args: Value) -> anyhow::Result<ToolResult> {
        let Ok(request) = serde_json::from_value(args) else {
            return Ok(failure(
                "invalid_arguments",
                "Invalid or missing arguments for this note action",
            ));
        };
        let result = match self.dispatch(request).await {
            Ok(result) => result,
            Err(failure) => return Ok(failure),
        };
        use PersonalFileResult::*;
        Ok(ToolResult::ok(match result {
            ReadText { text, identity } => json!({"content": text, "sha256": identity.as_hex()}),
            Created { identity } => json!({"created": true, "sha256": identity.as_hex()}),
            Replaced { identity, .. } => json!({"replaced": true, "sha256": identity.as_hex()}),
            Moved => json!({"moved": true}),
            Trashed { .. } => json!({"trashed": true}),
            Stat { is_dir, size } => json!({"is_dir": is_dir, "size": size}),
            Listed { entries } => json!({"entries": entries}),
        }))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::security::AutonomyLevel;
    use reiclaw_config::composition::Composition;
    use reiclaw_config::schema::Config;
    use std::fs;

    fn registered(workspace: &Path, composition: Composition) -> Option<Box<dyn Tool>> {
        let config = Config {
            data_dir: workspace.join("data"),
            config_path: workspace.join("config.toml"),
            composition: Some(composition),
            ..Config::default()
        };
        let security = Arc::new(SecurityPolicy {
            workspace_dir: workspace.to_owned(),
            ..SecurityPolicy::default()
        });
        let registry = crate::tools::all_tools(
            Arc::new(config.clone()),
            &security,
            &Default::default(),
            "test-agent",
            Arc::new(reiclaw_memory::NoneMemory::new("test-agent")),
            &Default::default(),
            &Default::default(),
            &Default::default(),
            None,
            &config,
            None,
        );
        registry
            .tools
            .into_iter()
            .find(|tool| tool.name() == "personal_file")
    }

    #[test]
    fn git_and_minimal_workspaces_never_create_or_admit_notes() {
        let tmp = tempfile::tempdir().unwrap();
        let workspace = tmp.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        assert!(registered(&workspace, Composition::Minimal).is_none());
        assert!(!workspace.join("notes").exists());
        fs::write(tmp.path().join(".git"), "gitdir: elsewhere").unwrap();
        assert!(registered(&workspace, Composition::Full).is_none());
        assert!(!workspace.join("notes").exists());
        fs::create_dir(workspace.join("notes")).unwrap();
        assert!(registered(&workspace, Composition::Full).is_none());
        let repo = tempfile::tempdir().unwrap();
        fs::create_dir(repo.path().join(".git")).unwrap();
        assert!(registered(repo.path(), Composition::Full).is_none());
        assert!(!repo.path().join("notes").exists());

        let linked = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(tmp.path(), linked.path().join("notes")).unwrap();
        assert!(registered(linked.path(), Composition::Full).is_none());
    }

    async fn call(tool: &dyn Tool, args: Value) -> Value {
        let result = tool.execute(args).await.unwrap();
        assert!(result.success, "{result:?}");
        result.output.data().unwrap().clone()
    }

    #[tokio::test]
    async fn registry_roundtrip_checks_identity_and_preserves_recovery_copies() {
        let _guard = crate::personal_file::fs_test_guard().await;
        let tmp = tempfile::tempdir().unwrap();
        let tool = registered(tmp.path(), Composition::Full).unwrap();
        let tool = tool.as_ref();
        assert_eq!(tool.operation(), Some(ToolOperation::Act));
        let notes = tmp.path().join("notes");
        for path in ["../outside", ".GIT/config", ".ReiClaw-Trash/secret"] {
            let denied = tool
                .execute(json!({"action":"create","path":path,"content":"x"}))
                .await
                .unwrap();
            assert!(!denied.success);
            assert_eq!(denied.output.data().unwrap()["error"], "refused");
        }
        assert!(!tmp.path().join("outside").exists());
        let created = call(
            tool,
            json!({"action":"create","path":"todo","content":"one"}),
        )
        .await;
        let read = call(tool, json!({"action":"read","path":"todo"})).await;
        assert_eq!(read["content"], "one");
        assert_eq!(read["sha256"], created["sha256"]);
        let missing = tool
            .execute(json!({"action":"replace","path":"todo","content":"bad"}))
            .await
            .unwrap();
        assert!(!missing.success);
        let replace = json!({"action":"replace","path":"todo","content":"two","expected_sha256": read["sha256"]});
        let updated = call(tool, replace.clone()).await;
        assert_ne!(updated["sha256"], read["sha256"]);
        let stale = tool.execute(replace).await.unwrap();
        assert!(!stale.success);
        assert_eq!(stale.output.data().unwrap()["error"], "conflict");
        assert_eq!(fs::read_to_string(notes.join("todo")).unwrap(), "two");
        call(
            tool,
            json!({"action":"move","path":"todo","destination":"done"}),
        )
        .await;
        let stat = call(tool, json!({"action":"stat","path":"done"})).await;
        assert_eq!(stat["size"], 3);
        call(tool, json!({"action":"delete","path":"done"})).await;
        assert!(!notes.join("done").exists());
        assert_eq!(
            call(tool, json!({"action":"list"})).await["entries"],
            json!([])
        );
        let trash = notes.join(crate::personal_file::TRASH_NAMESPACE);
        let mut copies: Vec<_> = fs::read_dir(trash)
            .unwrap()
            .flat_map(|slot| fs::read_dir(slot.unwrap().path()).unwrap())
            .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap())
            .collect();
        copies.sort();
        assert_eq!(copies, ["one", "two"]);
        fs::create_dir(tmp.path().join(".git")).unwrap();
        let blocked = tool
            .execute(json!({"action":"create","path":"new","content":"blocked"}))
            .await
            .unwrap();
        assert!(!blocked.success);
        assert!(!notes.join("new").exists());
    }

    #[tokio::test]
    async fn read_only_policy_allows_only_existing_notes_and_read_actions() {
        let tmp = tempfile::tempdir().unwrap();
        let security = Arc::new(SecurityPolicy {
            workspace_dir: tmp.path().to_owned(),
            autonomy: AutonomyLevel::ReadOnly,
            ..SecurityPolicy::default()
        });
        assert!(PersonalFileTool::for_workspace(security.clone()).is_none());
        let notes = tmp.path().join("notes");
        fs::create_dir(&notes).unwrap();
        fs::write(notes.join("todo"), "one").unwrap();
        let tool = PersonalFileTool::for_workspace(security).unwrap();
        for args in [
            json!({"action":"list"}),
            json!({"action":"stat","path":"todo"}),
            json!({"action":"read","path":"todo"}),
        ] {
            call(&tool, args).await;
        }
        for args in [
            json!({"action":"create","path":"new","content":"two"}),
            json!({"action":"replace","path":"todo","content":"two","expected_sha256": ExpectedContentIdentity::of_content(b"one").as_hex()}),
            json!({"action":"move","path":"todo","destination":"new"}),
            json!({"action":"delete","path":"todo"}),
        ] {
            let result = tool.execute(args).await.unwrap();
            assert!(!result.success);
            assert_eq!(result.output.data().unwrap()["error"], "policy_denied");
        }
        assert_eq!(fs::read_to_string(notes.join("todo")).unwrap(), "one");
        assert!(!notes.join("new").exists());
    }
}
