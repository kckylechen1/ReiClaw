//! `rei quickstart` CLI. Extracted from main.rs.

use crate::config::Config;

#[cfg(feature = "agent-runtime")]
pub(crate) fn quickstart_runtime_profile_for_provider(
    provider_type: &str,
    providers: &[reiclaw_runtime::quickstart::QuickstartTypeOption],
    default_runtime_profile: &str,
) -> String {
    providers
        .iter()
        .find(|provider| provider.kind == provider_type)
        .and_then(|provider| provider.default_runtime_profile.as_deref())
        .unwrap_or(default_runtime_profile)
        .to_string()
}

/// `rei quickstart` CLI entry — default-first checklist UX + `--yes` headless mode.
///
/// Mirrors the TUI Quickstart pane's structure: a single screen
/// listing all six selectors with `[ ]` / `[✓]` status and a one-line
/// summary, the user picks which selector to fill (any order), each
/// selector opens its own picker / field-form / channel-list sub-flow,
/// and `Create agent` validates and creates the agent once all required
/// selectors are `[✓]`. Canonical defaults (`balanced` risk profile,
/// `MemoryCore` or `Markdown` memory, and optional channels/peer groups)
/// are pre-populated on startup so interactive users only need to set
/// Model provider and confirm or edit Agent identity, while still being
/// able to customize any selector before creating the agent.
///
/// All option lists, field shapes, presets, and the apply path come
/// directly from `reiclaw_runtime::quickstart` — the same module the
/// gateway and TUI surfaces consume. No RPC, no daemon: the CLI is
/// compiled in-process with `zeroclaw-runtime` and calls
/// `snapshot_state` / `field_shape` / `validate_only_with_surface` /
/// `apply_with_surface` as plain functions.
///
/// Flag pre-fills (`--model-provider`, `--model`, `--api-key`,
/// `--agent`) silently seed the relevant selector's value and mark it
/// `[✓]` if the seed is enough to satisfy the selector; `--yes` skips
/// the interactive checklist and runs headlessly with canonical defaults.
#[cfg(feature = "agent-runtime")]
pub(crate) fn default_risk_preset() -> &'static str {
    reiclaw_runtime::quickstart::presets::RISK_PRESETS
        .iter()
        .find(|p| p.preset_name == "balanced")
        .map(|p| p.preset_name)
        .unwrap_or("balanced")
}

#[cfg(feature = "agent-runtime")]
pub(crate) fn default_memory_choice() -> reiclaw_config::presets::MemoryChoice {
    if reiclaw_memory::MEMORYCORE_COMPILED {
        reiclaw_config::presets::MemoryChoice::MemoryCore
    } else {
        reiclaw_config::presets::MemoryChoice::Markdown
    }
}

/// Sanitize a provider name (e.g. `"openai"`, `"OpenAI"`, `"openai-codex"`)
/// into a valid agent alias accepted by `validate_alias_key`.
#[cfg(feature = "agent-runtime")]
pub(crate) fn sanitize_agent_alias(provider: &str) -> String {
    let mut sanitized = String::with_capacity(provider.len().min(63));
    let mut prev_underscore = false;
    for ch in provider.chars() {
        let lower = ch.to_ascii_lowercase();
        if matches!(lower, 'a'..='z' | '0'..='9') {
            sanitized.push(lower);
            prev_underscore = false;
        } else if !sanitized.is_empty() && !prev_underscore {
            sanitized.push('_');
            prev_underscore = true;
        }
    }
    let trimmed = sanitized.trim_matches('_');
    let mut bounded = if trimmed.len() > 63 {
        trimmed[..63].trim_end_matches('_')
    } else {
        trimmed
    };
    if bounded.is_empty() || reiclaw_config::helpers::validate_alias_key(bounded).is_err() {
        bounded = "agent";
    }
    bounded.to_string()
}

#[cfg(feature = "agent-runtime")]
fn memory_choice_display_name(kind: reiclaw_config::presets::MemoryChoice) -> &'static str {
    use reiclaw_config::presets::MemoryChoice;
    match kind {
        MemoryChoice::MemoryCore => "MemoryCore",
        MemoryChoice::Markdown => "Markdown",
        MemoryChoice::None => "None",
        MemoryChoice::Sqlite => "SQLite",
        MemoryChoice::Lucid => "Lucid",
        MemoryChoice::Postgres => "Postgres",
        MemoryChoice::Qdrant => "Qdrant",
    }
}

#[cfg(feature = "agent-runtime")]
fn memory_choice_description(kind: reiclaw_config::presets::MemoryChoice) -> &'static str {
    use reiclaw_config::presets::MemoryChoice;
    match kind {
        MemoryChoice::MemoryCore => "Embedded local semantic memory store",
        MemoryChoice::Markdown => "Plain-text markdown files in the agent workspace",
        MemoryChoice::None => "Disable persistent memory (stateless sessions)",
        MemoryChoice::Sqlite
        | MemoryChoice::Lucid
        | MemoryChoice::Postgres
        | MemoryChoice::Qdrant => "Legacy memory backend",
    }
}

#[cfg(feature = "agent-runtime")]
fn memory_choice_label(kind: reiclaw_config::presets::MemoryChoice, is_default: bool) -> String {
    let name = memory_choice_display_name(kind);
    let desc = memory_choice_description(kind);
    if is_default {
        format!("{name} (recommended)  —  {desc}")
    } else {
        format!("{name}  —  {desc}")
    }
}

#[cfg(feature = "agent-runtime")]
struct Form {
    provider: Option<ProviderChoice>,
    risk: Option<PresetChoice>,
    memory: Option<reiclaw_config::presets::MemoryChoice>,
    channels: Vec<ChannelChoice>,
    peer_groups: Vec<reiclaw_config::presets::QuickstartPeerGroup>,
    agent: Option<AgentChoice>,
    dirty: bool,
}

#[cfg(feature = "agent-runtime")]
enum ProviderChoice {
    Fresh {
        kind: String,
        display_name: String,
        alias: String,
        model: String,
        /// Round-trip of every non-`model` descriptor value the
        /// daemon's `field_shape()` emitted, keyed by descriptor
        /// key. The CLI doesn't know what these mean — the daemon
        /// authored them and consumes them on the way back.
        fields: std::collections::HashMap<String, String>,
    },
    Existing {
        alias_ref: String,
    },
}

#[cfg(feature = "agent-runtime")]
enum PresetChoice {
    Fresh(&'static str),
    Existing(String),
}

#[cfg(feature = "agent-runtime")]
enum ChannelChoice {
    Fresh {
        kind: String,
        alias: String,
        extras: std::collections::BTreeMap<String, String>,
    },
    Existing {
        alias_ref: String,
    },
}

#[cfg(feature = "agent-runtime")]
struct AgentChoice {
    name: String,
    system_prompt: String,
    personality_files: Vec<reiclaw_config::presets::QuickstartPersonalityFile>,
}

#[cfg(feature = "agent-runtime")]
impl Form {
    fn with_defaults() -> Self {
        Self {
            provider: None,
            risk: Some(PresetChoice::Fresh(default_risk_preset())),
            memory: Some(default_memory_choice()),
            channels: Vec::new(),
            peer_groups: Vec::new(),
            agent: None,
            dirty: false,
        }
    }

    fn provider_done(&self) -> bool {
        self.provider.is_some()
    }

    fn risk_done(&self) -> bool {
        self.risk.is_some()
    }

    fn memory_done(&self) -> bool {
        self.memory.is_some()
    }

    fn agent_done(&self) -> bool {
        self.agent
            .as_ref()
            .is_some_and(|a| !a.name.trim().is_empty())
    }

    fn all_done(&self) -> bool {
        self.provider_done() && self.risk_done() && self.memory_done() && self.agent_done()
    }

    fn build_submission(
        &self,
        providers: &[reiclaw_runtime::quickstart::QuickstartTypeOption],
        default_runtime_profile: &str,
    ) -> anyhow::Result<reiclaw_config::presets::BuilderSubmission> {
        use reiclaw_config::presets::{
            AgentIdentity, BuilderSubmission, ChannelQuickStart, ModelProviderChoice,
            SelectorChoice,
        };

        let provider = self
            .provider
            .as_ref()
            .ok_or_else(|| anyhow::Error::msg("Model provider is not configured"))?;
        let provider_type = match provider {
            ProviderChoice::Fresh { kind, .. } => kind.as_str(),
            ProviderChoice::Existing { alias_ref } => alias_ref
                .split_once('.')
                .map(|(provider_type, _)| provider_type)
                .unwrap_or(alias_ref),
        };
        let runtime_profile = SelectorChoice::Fresh(quickstart_runtime_profile_for_provider(
            provider_type,
            providers,
            default_runtime_profile,
        ));
        let model_provider = match provider {
            ProviderChoice::Fresh {
                kind,
                alias,
                model,
                fields,
                ..
            } => SelectorChoice::Fresh(ModelProviderChoice {
                provider_type: kind.clone(),
                alias: alias.clone(),
                model: model.clone(),
                fields: fields.clone(),
            }),
            ProviderChoice::Existing { alias_ref } => SelectorChoice::Existing(alias_ref.clone()),
        };
        let risk_profile = match self
            .risk
            .as_ref()
            .ok_or_else(|| anyhow::Error::msg("Risk profile is not configured"))?
        {
            PresetChoice::Fresh(n) => SelectorChoice::Fresh((*n).to_string()),
            PresetChoice::Existing(a) => SelectorChoice::Existing(a.clone()),
        };
        let memory = SelectorChoice::Fresh(
            self.memory
                .ok_or_else(|| anyhow::Error::msg("Memory backend is not configured"))?,
        );
        let channels = self
            .channels
            .iter()
            .map(|c| match c {
                ChannelChoice::Fresh {
                    kind,
                    alias,
                    extras,
                } => SelectorChoice::Fresh(ChannelQuickStart {
                    channel_type: kind.clone(),
                    alias: alias.clone(),
                    fields: extras.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                }),
                ChannelChoice::Existing { alias_ref } => {
                    SelectorChoice::Existing(alias_ref.clone())
                }
            })
            .collect();
        let agent_choice = self
            .agent
            .as_ref()
            .ok_or_else(|| anyhow::Error::msg("Agent identity is not configured"))?;
        Ok(BuilderSubmission {
            model_provider,
            risk_profile,
            runtime_profile,
            memory,
            channels,
            peer_groups: self.peer_groups.clone(),
            agent: AgentIdentity {
                name: agent_choice.name.clone(),
                system_prompt: agent_choice.system_prompt.clone(),
                personality_file: None,
                personality_files: agent_choice.personality_files.clone(),
            },
        })
    }
}

#[cfg(feature = "agent-runtime")]
const CHECKLIST_IDX_PROVIDER: usize = 0;
#[cfg(feature = "agent-runtime")]
const CHECKLIST_IDX_RISK: usize = 1;
#[cfg(feature = "agent-runtime")]
const CHECKLIST_IDX_MEMORY: usize = 2;
#[cfg(feature = "agent-runtime")]
const CHECKLIST_IDX_CHANNELS: usize = 3;
#[cfg(feature = "agent-runtime")]
const CHECKLIST_IDX_PEER_GROUPS: usize = 4;
#[cfg(feature = "agent-runtime")]
const CHECKLIST_IDX_AGENT: usize = 5;
#[cfg(feature = "agent-runtime")]
const CHECKLIST_IDX_CREATE: usize = 6;

#[cfg(feature = "agent-runtime")]
fn default_checklist_index(form: &Form) -> usize {
    if !form.provider_done() {
        CHECKLIST_IDX_PROVIDER
    } else if !form.risk_done() {
        CHECKLIST_IDX_RISK
    } else if !form.memory_done() {
        CHECKLIST_IDX_MEMORY
    } else if !form.agent_done() {
        CHECKLIST_IDX_AGENT
    } else {
        CHECKLIST_IDX_CREATE
    }
}

#[cfg(feature = "agent-runtime")]
fn step_to_checklist_index(step: reiclaw_runtime::quickstart::QuickstartStep) -> usize {
    use reiclaw_runtime::quickstart::QuickstartStep;
    match step {
        QuickstartStep::ModelProvider | QuickstartStep::RuntimeProfile => CHECKLIST_IDX_PROVIDER,
        QuickstartStep::RiskProfile => CHECKLIST_IDX_RISK,
        QuickstartStep::Memory => CHECKLIST_IDX_MEMORY,
        QuickstartStep::Channels => CHECKLIST_IDX_CHANNELS,
        QuickstartStep::PeerGroups => CHECKLIST_IDX_PEER_GROUPS,
        QuickstartStep::Agent => CHECKLIST_IDX_AGENT,
    }
}

#[cfg(feature = "agent-runtime")]
fn headless_missing_flags(
    model_provider: Option<&str>,
    model: Option<&str>,
    api_key: Option<&str>,
    resolved_provider: Option<&reiclaw_runtime::quickstart::QuickstartTypeOption>,
) -> Vec<&'static str> {
    let mut missing = Vec::new();
    if model_provider.is_none() {
        missing.push("--model-provider");
    }
    if model.is_none() {
        missing.push("--model");
    }
    if resolved_provider.is_none_or(|p| !p.local) && api_key.is_none() {
        missing.push("--api-key");
    }
    missing
}

#[cfg(feature = "agent-runtime")]
fn format_next_steps(alias: &str) -> String {
    format!(
        "Next steps:\n  rei agent -a {alias}  # chat with this agent in your terminal\n  rei daemon            # start the gateway, channels, and web console"
    )
}

#[cfg(feature = "agent-runtime")]
fn print_quickstart_complete(alias: &str) {
    println!();
    println!("Quickstart complete. Created agent `{alias}`.");
    println!();
    println!("{}", format_next_steps(alias));
}

#[cfg(feature = "agent-runtime")]
pub async fn run_quickstart_cli(
    model_provider: Option<String>,
    model: Option<String>,
    api_key: Option<String>,
    agent: Option<String>,
    yes: bool,
) -> anyhow::Result<()> {
    use dialoguer::{Confirm, Editor, FuzzySelect, Input};
    use reiclaw_config::presets::MemoryChoice;
    use reiclaw_runtime::quickstart::presets::RISK_PRESETS;
    use reiclaw_runtime::quickstart::{
        FieldSection, QuickstartTypeOption, Surface, apply_with_surface, field_shape,
        snapshot_state, validate_only_with_surface,
    };

    if !yes
        && (!std::io::IsTerminal::is_terminal(&std::io::stdin())
            || !std::io::IsTerminal::is_terminal(&std::io::stderr()))
    {
        anyhow::bail!(
            "Quickstart is interactive and needs a terminal on stdin and stderr. Run it from an interactive shell, pass `--yes` with required provider flags for headless setup, or use `rei config set <path> <value>`."
        );
    }

    let provider_arg = model_provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let model_arg = model.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let api_key_arg = api_key.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let agent_arg = agent.as_deref().map(str::trim).filter(|s| !s.is_empty());

    // ── Load config + canonical registries ──────────────────────
    let _dirs = crate::config::schema::resolve_runtime_dirs().await?;
    if let Some(provider) = provider_arg {
        reiclaw_config::providers::require_openai_model_provider(provider)?;
    }
    let mut cfg = Box::pin(Config::load_or_init()).await?;
    let state = snapshot_state(&cfg);
    let providers: &[QuickstartTypeOption] = &state.model_provider_types;
    let channel_types: &[QuickstartTypeOption] = &state.channel_types;
    if providers.is_empty() {
        anyhow::bail!(
            "Quickstart could not enumerate model providers — \
             reiclaw_providers::list_model_providers() returned no entries."
        );
    }

    let mut form = Form::with_defaults();

    let resolved_provider = provider_arg
        .and_then(reiclaw_runtime::quickstart::resolve_model_provider_type)
        .and_then(|canonical_provider| {
            providers
                .iter()
                .find(|p| p.kind.eq_ignore_ascii_case(canonical_provider))
        });

    if let (Some(found), Some(m)) = (resolved_provider, model_arg) {
        let needs_key = !found.local && api_key_arg.is_none();
        if !needs_key {
            let mut fields: std::collections::HashMap<String, String> =
                std::collections::HashMap::new();
            if let Some(key) = api_key_arg {
                // Submission field keys are snake_case (`api_key`) — the apply
                // path round-trips them verbatim into `set_prop_persistent`,
                // which rejects kebab-case with "Unknown property".
                fields.insert("api_key".to_string(), key.to_string());
            }
            form.provider = Some(ProviderChoice::Fresh {
                kind: found.kind.clone(),
                display_name: found.display_name.clone(),
                alias: "default".to_string(),
                model: m.to_string(),
                fields,
            });
            form.dirty = true;
        }
    }
    if let Some(trimmed) = agent_arg {
        form.agent = Some(AgentChoice {
            name: trimmed.to_string(),
            system_prompt: String::new(),
            personality_files: Vec::new(),
        });
        form.dirty = true;
    } else if let Some(found) = resolved_provider {
        form.agent = Some(AgentChoice {
            name: sanitize_agent_alias(&found.kind),
            system_prompt: String::new(),
            personality_files: Vec::new(),
        });
        form.dirty = true;
    }

    if yes {
        let missing =
            headless_missing_flags(provider_arg, model_arg, api_key_arg, resolved_provider);
        if !missing.is_empty() {
            anyhow::bail!(
                "Headless quickstart (`--yes`) is missing required flag(s): {}",
                missing.join(", ")
            );
        }
        if !form.provider_done() {
            anyhow::bail!(
                "Headless quickstart (`--yes`) could not configure the model provider from the supplied flags."
            );
        }
        let submission = form.build_submission(providers, &state.default_runtime_profile)?;
        if let Err(errs) = validate_only_with_surface(&submission, &cfg, Surface::Cli) {
            eprintln!();
            eprintln!("Your agent was not created — and nothing on disk was changed.");
            eprintln!("Fix the following validation error(s):");
            eprintln!();
            for e in &errs {
                eprintln!("  • {}: {}", e.step.label(), e.message);
            }
            eprintln!();
            anyhow::bail!(
                "quickstart could not finish: {count} problem(s) to fix",
                count = errs.len()
            );
        }
        return match Box::pin(apply_with_surface(submission, &mut cfg, Surface::Cli)).await {
            Ok(applied) => {
                print_quickstart_complete(&applied.alias);
                Ok(())
            }
            Err(errs) => {
                eprintln!();
                eprintln!("Your agent was not created — and nothing on disk was changed.");
                eprintln!(
                    "Your existing config is untouched. Fix the following and run quickstart again:"
                );
                eprintln!();
                for e in &errs {
                    eprintln!("  • {}: {}", e.step.label(), e.message);
                }
                eprintln!();
                anyhow::bail!(
                    "quickstart could not finish: {count} problem(s) to fix",
                    count = errs.len()
                )
            }
        };
    }

    // ── Main checklist loop ─────────────────────────────────────
    #[derive(Clone, Copy)]
    enum Action {
        Provider,
        Risk,
        Memory,
        Channels,
        PeerGroups,
        Agent,
        Create,
        Quit,
    }

    println!();
    println!("Quickstart — create one working agent end-to-end.");
    println!();

    let mut focus_override: Option<usize> = None;

    let submission = loop {
        // Render selector list with current status / summary.
        let glyph = |ok: bool| if ok { "[✓]" } else { "[ ]" };
        let provider_summary = match &form.provider {
            None => "not yet chosen".to_string(),
            Some(ProviderChoice::Fresh {
                display_name,
                alias,
                model,
                ..
            }) => format!("{display_name} (alias: {alias}, model: {model})"),
            Some(ProviderChoice::Existing { alias_ref }) => format!("use existing {alias_ref}"),
        };
        let preset_summary = |p: &Option<PresetChoice>| -> String {
            match p {
                None => "not yet chosen".to_string(),
                Some(PresetChoice::Fresh(name)) => {
                    format!("preset: {name}")
                }
                Some(PresetChoice::Existing(a)) => {
                    format!("use existing {a}")
                }
            }
        };
        let memory_summary = match form.memory {
            None => "not yet chosen".to_string(),
            Some(kind) => memory_choice_display_name(kind).to_string(),
        };
        let channels_summary = if form.channels.is_empty() {
            "none (chat via `rei agent` only)".to_string()
        } else {
            form.channels
                .iter()
                .map(|c| match c {
                    ChannelChoice::Fresh { kind, alias, .. } => format!("{kind}.{alias}"),
                    ChannelChoice::Existing { alias_ref } => alias_ref.clone(),
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        let agent_summary = match &form.agent {
            None => "not yet named".to_string(),
            Some(a) => format!(
                "alias: {alias}, system prompt: {chars} chars, {files} personality file(s)",
                alias = a.name,
                chars = a.system_prompt.len(),
                files = a.personality_files.len()
            ),
        };
        let peer_groups_summary = if form.peer_groups.is_empty() {
            "none — channels accept no peers".to_string()
        } else {
            form.peer_groups
                .iter()
                .map(|pg| format!("{} → {}", pg.channel, pg.name))
                .collect::<Vec<_>>()
                .join(", ")
        };

        let risk_summary = preset_summary(&form.risk);
        let mut labels: Vec<String> = vec![
            format!(
                "{glyph} Model provider     — {provider_summary}",
                glyph = glyph(form.provider_done())
            ),
            format!(
                "{glyph} Risk profile       — {risk_summary}",
                glyph = glyph(form.risk_done())
            ),
            format!(
                "{glyph} Memory             — {memory_summary}",
                glyph = glyph(form.memory_done())
            ),
            format!("[✓] Channels (optional) — {channels_summary}"),
            format!("[✓] Peer groups (optional) — {peer_groups_summary}"),
            format!(
                "{glyph} Agent identity     — {agent_summary}",
                glyph = glyph(form.agent_done())
            ),
        ];
        let create_enabled = form.all_done();
        labels.push(if create_enabled {
            "── Create agent".to_string()
        } else {
            "── Create agent (locked — complete required selectors first)".to_string()
        });

        let actions = [
            Action::Provider,
            Action::Risk,
            Action::Memory,
            Action::Channels,
            Action::PeerGroups,
            Action::Agent,
            Action::Create,
        ];

        let default_idx = focus_override
            .take()
            .unwrap_or_else(|| default_checklist_index(&form));

        let pick = FuzzySelect::new()
            .with_prompt("Open a selector (Enter), or pick Create. Esc to quit.".to_string())
            .items(&labels)
            .default(default_idx)
            .max_length(labels.len())
            .interact_opt()?;
        let action = match pick {
            Some(i) => actions[i],
            None => Action::Quit, // Esc on the main checklist quits (with confirm if dirty).
        };

        match action {
            Action::Quit => {
                if form.dirty {
                    let discard = Confirm::new()
                        .with_prompt("Discard unsaved quickstart changes and exit?".to_string())
                        .default(false)
                        .interact_opt()?;
                    if discard != Some(true) {
                        continue;
                    }
                }
                println!("Quickstart cancelled. No config written.");
                return Ok(());
            }
            Action::Create => {
                if !create_enabled {
                    println!("  Complete all required selectors first.");
                    continue;
                }
                let submission =
                    form.build_submission(providers, &state.default_runtime_profile)?;
                if let Err(errs) = validate_only_with_surface(&submission, &cfg, Surface::Cli) {
                    eprintln!();
                    eprintln!("Please fix the following before creating the agent:");
                    for e in &errs {
                        eprintln!("  • {}: {}", e.step.label(), e.message);
                    }
                    eprintln!();
                    if let Some(first) = errs.first() {
                        focus_override = Some(step_to_checklist_index(first.step));
                    }
                    continue;
                }
                break submission;
            }
            Action::Provider => {
                // Step 1: pick Existing or Fresh, when there are
                // existing providers to choose from.
                let mut mode_labels: Vec<String> = Vec::new();
                let mut mode_kinds: Vec<&str> = Vec::new();
                if !state.model_providers.is_empty() {
                    mode_labels.push("Use existing".to_string());
                    mode_kinds.push("existing");
                }
                mode_labels.push("Create new".to_string());
                mode_kinds.push("fresh");
                let mode = if mode_labels.len() == 1 {
                    Some(0)
                } else {
                    FuzzySelect::new()
                        .with_prompt("Model provider".to_string())
                        .items(&mode_labels)
                        .default(0)
                        .max_length(mode_labels.len())
                        .interact_opt()?
                };
                let Some(mi) = mode else { continue };
                if mode_kinds[mi] == "existing" {
                    let labels: Vec<String> = state.model_providers.clone();
                    let Some(i) = FuzzySelect::new()
                        .with_prompt("Pick a configured provider".to_string())
                        .items(&labels)
                        .default(0)
                        .max_length(labels.len().max(1))
                        .interact_opt()?
                    else {
                        continue;
                    };
                    let alias_ref = labels[i].clone();
                    let provider_kind = alias_ref
                        .split_once('.')
                        .map(|(p, _)| p)
                        .unwrap_or(&alias_ref)
                        .to_string();
                    form.provider = Some(ProviderChoice::Existing { alias_ref });
                    form.dirty = true;
                    if form.agent.is_none() {
                        form.agent = Some(AgentChoice {
                            name: sanitize_agent_alias(&provider_kind),
                            system_prompt: String::new(),
                            personality_files: Vec::new(),
                        });
                        focus_override = Some(CHECKLIST_IDX_AGENT);
                    }
                    continue;
                }
                // Fresh: type → alias → field form.
                let prov_labels: Vec<String> = providers
                    .iter()
                    .map(|p| {
                        if p.local {
                            format!("{name} (local)", name = p.display_name)
                        } else {
                            p.display_name.clone()
                        }
                    })
                    .collect();
                let Some(pi) = FuzzySelect::new()
                    .with_prompt("Provider type".to_string())
                    .items(&prov_labels)
                    .default(0)
                    .max_length(prov_labels.len().max(1))
                    .interact_opt()?
                else {
                    continue;
                };
                let chosen = &providers[pi];
                let Ok(alias) = Input::<String>::new()
                    .with_prompt(format!("Alias for {name}", name = chosen.display_name))
                    .default("default".to_string())
                    .allow_empty(false)
                    .validate_with(|input: &String| {
                        reiclaw_config::helpers::validate_alias_key(input)
                    })
                    .interact_text()
                else {
                    continue;
                };
                // Field shape from the canonical schema.
                let descriptors = field_shape(FieldSection::ModelProvider, &chosen.kind);
                let mut model = String::new();
                let mut field_buf: std::collections::HashMap<String, String> =
                    std::collections::HashMap::new();
                let mut aborted = false;
                for d in &descriptors {
                    // For the model field, upgrade the descriptor with a
                    // live catalog so `prompt_for_field` renders a picker
                    // instead of a free-text input. Empty catalog (live=false)
                    // leaves the descriptor unchanged → free-text fallback.
                    let upgraded;
                    let d_used = if d.key.eq_ignore_ascii_case("model") {
                        let mut discovery_config = Config::default();
                        let entry = discovery_config
                            .providers
                            .models
                            .ensure("openai", "catalog");
                        if let Some(entry) = entry {
                            entry.uri = field_buf.get("uri").cloned();
                            entry.api_key = field_buf.get("api_key").cloned();
                        }
                        let (models, _pricing, live) =
                            reiclaw_runtime::quickstart::model_catalog_with_config(
                                Some(&discovery_config),
                                "openai.catalog",
                            )
                            .await;
                        if live && !models.is_empty() {
                            upgraded = reiclaw_runtime::quickstart::FieldDescriptor {
                                kind: reiclaw_api::config_metadata::PropKind::Enum,
                                enum_variants: Some(models),
                                ..d.clone()
                            };
                            &upgraded
                        } else {
                            d
                        }
                    } else {
                        d
                    };
                    let collected = prompt_for_field(d_used, None)?;
                    let Some(value) = collected else {
                        aborted = true;
                        break;
                    };
                    // `model` is hoisted to a top-level field on
                    // ProviderChoice for the summary line. Every other
                    // descriptor flows through `field_buf` keyed by
                    // its schema identifier — no cherry-picking.
                    if d.key.eq_ignore_ascii_case("model") {
                        model = value;
                    } else if !value.is_empty() && value != reiclaw_config::traits::UNSET_DISPLAY {
                        field_buf.insert(d.key.clone(), value);
                    }
                }
                if aborted {
                    continue;
                }
                if model.is_empty() {
                    eprintln!(
                        "WARN: schema produced no `model` field for `{provider}` — falling back to manual entry. Please report this.",
                        provider = chosen.kind
                    );
                    let Ok(m) = Input::<String>::new()
                        .with_prompt(format!("Model id for {name}", name = chosen.display_name))
                        .allow_empty(false)
                        .interact_text()
                    else {
                        continue;
                    };
                    model = m;
                }
                form.provider = Some(ProviderChoice::Fresh {
                    kind: chosen.kind.clone(),
                    display_name: chosen.display_name.clone(),
                    alias,
                    model,
                    fields: field_buf,
                });
                form.dirty = true;
                if form.agent.is_none() {
                    form.agent = Some(AgentChoice {
                        name: sanitize_agent_alias(&chosen.kind),
                        system_prompt: String::new(),
                        personality_files: Vec::new(),
                    });
                    focus_override = Some(CHECKLIST_IDX_AGENT);
                }
            }
            Action::Risk => {
                let chosen = pick_preset(
                    "Risk profile",
                    RISK_PRESETS
                        .iter()
                        .map(|p| (p.preset_name, p.label, p.help))
                        .collect(),
                    &state.risk_profiles,
                )?;
                if let Some(c) = chosen {
                    form.risk = Some(match c {
                        Ok(name) => PresetChoice::Fresh(name),
                        Err(alias) => PresetChoice::Existing(alias),
                    });
                    form.dirty = true;
                }
            }
            Action::Memory => {
                let mut kinds: Vec<MemoryChoice> = Vec::new();
                if reiclaw_memory::MEMORYCORE_COMPILED {
                    kinds.push(MemoryChoice::MemoryCore);
                }
                kinds.push(MemoryChoice::Markdown);
                kinds.push(MemoryChoice::None);
                // The retired postgres/qdrant/sqlite/lucid variants only parse
                // for old configs and are never offered.
                #[allow(clippy::no_effect_underscore_binding)]
                let _exhaustive = |k: MemoryChoice| match k {
                    MemoryChoice::Sqlite
                    | MemoryChoice::Markdown
                    | MemoryChoice::Lucid
                    | MemoryChoice::MemoryCore
                    | MemoryChoice::None
                    | MemoryChoice::Postgres
                    | MemoryChoice::Qdrant => (),
                };
                let default_mem = default_memory_choice();
                let labels: Vec<String> = kinds
                    .iter()
                    .map(|k| memory_choice_label(*k, *k == default_mem))
                    .collect();
                let current_idx = form
                    .memory
                    .and_then(|current| kinds.iter().position(|k| *k == current))
                    .unwrap_or(0);
                let Some(i) = FuzzySelect::new()
                    .with_prompt("Memory backend".to_string())
                    .items(&labels)
                    .default(current_idx)
                    .max_length(labels.len().max(1))
                    .interact_opt()?
                else {
                    continue;
                };
                form.memory = Some(kinds[i]);
                form.dirty = true;
            }
            Action::Channels => {
                // Channels sub-flow: list current drafts + Add / Done.
                loop {
                    let mut items: Vec<String> = form
                        .channels
                        .iter()
                        .map(|c| match c {
                            ChannelChoice::Fresh { kind, alias, .. } => {
                                format!("  {kind}.{alias} (remove)")
                            }
                            ChannelChoice::Existing { alias_ref } => {
                                format!("  {alias_ref} (remove)")
                            }
                        })
                        .collect();
                    items.push("+ Add a channel".to_string());
                    items.push("Done".to_string());
                    let Some(i) = FuzzySelect::new()
                        .with_prompt("Channels (optional, 0..N)".to_string())
                        .items(&items)
                        .default(items.len().saturating_sub(2))
                        .max_length(items.len())
                        .interact_opt()?
                    else {
                        break;
                    };
                    if i < form.channels.len() {
                        form.channels.remove(i);
                        form.dirty = true;
                        continue;
                    }
                    if i == form.channels.len() {
                        // Add — pick Existing or Fresh.
                        let mut mode_labels: Vec<String> = Vec::new();
                        let mut mode_kinds: Vec<&str> = Vec::new();
                        if !state.unassigned_channels.is_empty() {
                            mode_labels.push("Use existing".to_string());
                            mode_kinds.push("existing");
                        }
                        mode_labels.push("Create new".to_string());
                        mode_kinds.push("fresh");
                        let mode = if mode_labels.len() == 1 {
                            Some(0)
                        } else {
                            FuzzySelect::new()
                                .with_prompt("Channel source".to_string())
                                .items(&mode_labels)
                                .default(0)
                                .max_length(mode_labels.len())
                                .interact_opt()?
                        };
                        let Some(mi) = mode else { continue };
                        if mode_kinds[mi] == "existing" {
                            let labels: Vec<String> = state.unassigned_channels.clone();
                            if labels.is_empty() {
                                println!(
                                    "  Every configured channel is already bound to an agent. Free one with `rei config set agents.<alias>.channels ...` before reusing it here."
                                );
                                continue;
                            }
                            let Some(ei) = FuzzySelect::new()
                                .with_prompt("Pick a configured channel".to_string())
                                .items(&labels)
                                .default(0)
                                .max_length(labels.len().max(1))
                                .interact_opt()?
                            else {
                                continue;
                            };
                            form.channels.push(ChannelChoice::Existing {
                                alias_ref: labels[ei].clone(),
                            });
                            form.dirty = true;
                            continue;
                        }
                        if channel_types.is_empty() {
                            println!("  No channel types are compiled into this binary.");
                            continue;
                        }
                        let labels: Vec<String> = channel_types
                            .iter()
                            .map(|c| c.display_name.clone())
                            .collect();
                        let Some(ci) = FuzzySelect::new()
                            .with_prompt("Channel type".to_string())
                            .items(&labels)
                            .default(0)
                            .max_length(labels.len().max(1))
                            .interact_opt()?
                        else {
                            continue;
                        };
                        let chosen = &channel_types[ci];
                        let Ok(alias) = Input::<String>::new()
                            .with_prompt(format!("Alias for {name}", name = chosen.display_name))
                            .default(chosen.kind.clone())
                            .allow_empty(false)
                            .interact_text()
                        else {
                            continue;
                        };
                        let descriptors = field_shape(FieldSection::Channel, &chosen.kind);
                        let mut extras: std::collections::BTreeMap<String, String> =
                            std::collections::BTreeMap::new();
                        let mut aborted = false;
                        for d in &descriptors {
                            let Some(value) = prompt_for_field(d, None)? else {
                                aborted = true;
                                break;
                            };
                            if !value.is_empty() && value != reiclaw_config::traits::UNSET_DISPLAY {
                                extras.insert(d.key.clone(), value);
                            }
                        }
                        if aborted {
                            continue;
                        }
                        form.channels.push(ChannelChoice::Fresh {
                            kind: chosen.kind.clone(),
                            alias,
                            extras,
                        });
                        form.dirty = true;
                        continue;
                    }
                    // Done.
                    break;
                }
            }
            Action::PeerGroups => {
                // Available channel refs: staged channels (this run) +
                // unassigned channels already in config. Refs already
                // covered by a staged peer-group are filtered out.
                let staged_refs: Vec<String> = form
                    .channels
                    .iter()
                    .map(|c| match c {
                        ChannelChoice::Fresh { kind, alias, .. } => format!("{kind}.{alias}"),
                        ChannelChoice::Existing { alias_ref } => alias_ref.clone(),
                    })
                    .collect();
                let claimed: std::collections::HashSet<String> = form
                    .peer_groups
                    .iter()
                    .map(|pg| pg.channel.clone())
                    .collect();
                let mut available: Vec<String> = staged_refs
                    .iter()
                    .chain(state.unassigned_channels.iter())
                    .filter(|r| !claimed.contains(r.as_str()))
                    .cloned()
                    .collect();
                available.dedup();
                loop {
                    let mut items: Vec<String> = form
                        .peer_groups
                        .iter()
                        .map(|pg| {
                            format!(
                                "{channel} → {name} ({count} peers)",
                                channel = pg.channel,
                                count = pg.external_peers.len(),
                                name = pg.name
                            )
                        })
                        .collect();
                    let drafts = items.len();
                    if !available.is_empty() {
                        items.push("+ Add peer group".to_string());
                    }
                    items.push("Done".to_string());
                    let Some(pick) = FuzzySelect::new()
                        .with_prompt(
                            "Peer groups (Enter on a row to remove, + Add to create)".to_string(),
                        )
                        .items(&items)
                        .default(items.len() - 1)
                        .max_length(items.len())
                        .interact_opt()?
                    else {
                        break;
                    };
                    if pick < drafts {
                        form.peer_groups.remove(pick);
                        form.dirty = true;
                        continue;
                    }
                    if pick == drafts && !available.is_empty() {
                        let Some(ch_idx) = FuzzySelect::new()
                            .with_prompt("Channel to authorize".to_string())
                            .items(&available)
                            .default(0)
                            .max_length(available.len())
                            .interact_opt()?
                        else {
                            continue;
                        };
                        let channel = available[ch_idx].clone();
                        let (ch_type, ch_alias) = match channel.split_once('.') {
                            Some(parts) => parts,
                            None => continue,
                        };
                        let name = format!("{ch_type}_{ch_alias}_default");
                        let Ok(peers_raw) = Input::<String>::new()
                            .with_prompt(
                                "External peers (comma- or newline-separated, blank for none)"
                                    .to_string(),
                            )
                            .allow_empty(true)
                            .interact_text()
                        else {
                            continue;
                        };
                        let external_peers: Vec<String> = peers_raw
                            .split([',', '\n'])
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                        form.peer_groups
                            .push(reiclaw_config::presets::QuickstartPeerGroup {
                                name,
                                channel,
                                external_peers,
                                ignore: Vec::new(),
                            });
                        form.dirty = true;
                        // The channel just got claimed; refresh the available list.
                        available = staged_refs
                            .iter()
                            .chain(state.unassigned_channels.iter())
                            .filter(|r| !form.peer_groups.iter().any(|pg| &pg.channel == *r))
                            .cloned()
                            .collect();
                        available.dedup();
                        continue;
                    }
                    // Done.
                    break;
                }
            }
            Action::Agent => {
                let default_name = form
                    .agent
                    .as_ref()
                    .map(|a| a.name.clone())
                    .unwrap_or_default();
                let mut input = Input::<String>::new()
                    .with_prompt("Agent alias".to_string())
                    .allow_empty(false)
                    .validate_with(|input: &String| {
                        reiclaw_config::helpers::validate_alias_key(input)
                    });
                if !default_name.is_empty() {
                    input = input.default(default_name);
                }
                let Ok(name) = input.interact_text() else {
                    continue;
                };
                let mut system_prompt = form
                    .agent
                    .as_ref()
                    .map(|a| a.system_prompt.clone())
                    .unwrap_or_default();
                let edit = Confirm::new()
                    .with_prompt("Edit system prompt in $EDITOR? (blank if you skip)".to_string())
                    .default(false)
                    .interact_opt()?;
                if let Some(true) = edit
                    && let Some(edited) = Editor::new().edit(&system_prompt)?
                {
                    system_prompt = edited;
                }
                // Personality files. The canonical list comes from the
                // snapshot — no hardcoded filenames. Pre-seed buffers
                // from any previously-staged content so re-entering
                // Agent doesn't drop the user's edits.
                let prior_files: std::collections::HashMap<String, String> = form
                    .agent
                    .as_ref()
                    .map(|a| {
                        a.personality_files
                            .iter()
                            .map(|f| (f.filename.clone(), f.content.clone()))
                            .collect()
                    })
                    .unwrap_or_default();
                // Pre-render the default template set once; the per-file
                // [t] Use template option seeds the editor from this map.
                let template_ctx = reiclaw_runtime::agent::personality_templates::TemplateContext {
                    agent: trimmed_agent_name_for_templates(
                        form.agent.as_ref().map(|a| a.name.as_str()),
                    ),
                    ..Default::default()
                };
                let templates: std::collections::HashMap<String, String> =
                    reiclaw_runtime::agent::personality_templates::render_preset_default(
                        &template_ctx,
                    )
                    .into_iter()
                    .map(|(filename, content)| (filename.to_string(), content))
                    .collect();
                let mut personality_results: std::collections::HashMap<String, String> =
                    std::collections::HashMap::new();

                #[derive(Clone, Copy)]
                enum PersonalityAction {
                    StartWithTemplate,
                    StartFromScratch,
                    Skip,
                }
                impl PersonalityAction {
                    fn label(self, has_staged: bool) -> String {
                        match self {
                            Self::StartWithTemplate => {
                                "Start with template (open in $EDITOR)".to_string()
                            }
                            Self::StartFromScratch => {
                                if has_staged {
                                    "Start from current content (open in $EDITOR)".to_string()
                                } else {
                                    "Start from scratch (open in $EDITOR)".to_string()
                                }
                            }
                            Self::Skip => "Skip".to_string(),
                        }
                    }
                }

                let files = state.personality_files;
                let mut idx: usize = 0;
                let mut back_to_checklist = false;
                while idx < files.len() {
                    let filename = files[idx];
                    // Prefer a decision made earlier in this loop (e.g. after
                    // stepping back), else fall back to any pre-staged content.
                    let staged = personality_results
                        .get(filename)
                        .or_else(|| prior_files.get(filename))
                        .cloned()
                        .unwrap_or_default();
                    let template_available = templates.contains_key(filename);

                    let mut actions: Vec<PersonalityAction> = Vec::with_capacity(3);
                    if template_available {
                        actions.push(PersonalityAction::StartWithTemplate);
                    }
                    actions.push(PersonalityAction::StartFromScratch);
                    actions.push(PersonalityAction::Skip);
                    let has_staged = !staged.is_empty();
                    let choices: Vec<String> =
                        actions.iter().map(|a| a.label(has_staged)).collect();
                    let position = if files.len() > 1 {
                        format!(" [{}/{}]", idx + 1, files.len())
                    } else {
                        String::new()
                    };
                    let back_hint = if idx > 0 {
                        " (Esc to go back)".to_string()
                    } else {
                        " (Esc to return to checklist)".to_string()
                    };
                    let label = format!("{filename}{position} — what next?{back_hint}");
                    let Some(pick) = FuzzySelect::new()
                        .with_prompt(label)
                        .items(&choices)
                        .default(0)
                        .max_length(choices.len())
                        .interact_opt()?
                    else {
                        // Esc steps back one file in the stack. On the first
                        // file there's nowhere earlier to go, so it returns to
                        // the base checklist.
                        if idx == 0 {
                            back_to_checklist = true;
                            break;
                        }
                        idx -= 1;
                        continue;
                    };
                    match actions[pick] {
                        PersonalityAction::StartWithTemplate => {
                            let seed = templates
                                .get(filename)
                                .cloned()
                                .unwrap_or_else(|| staged.clone());
                            if let Some(edited) = Editor::new().edit(&seed)?
                                && !edited.trim().is_empty()
                            {
                                personality_results.insert(filename.to_string(), edited);
                            }
                        }
                        PersonalityAction::StartFromScratch => {
                            if let Some(edited) = Editor::new().edit(&staged)?
                                && !edited.trim().is_empty()
                            {
                                personality_results.insert(filename.to_string(), edited);
                            }
                        }
                        PersonalityAction::Skip => {
                            // Keep any previously-staged content rather than
                            // dropping it silently.
                            if has_staged {
                                personality_results.insert(filename.to_string(), staged);
                            }
                        }
                    }
                    idx += 1;
                }
                if back_to_checklist {
                    continue;
                }
                // Materialize in canonical file order; only files with content.
                let personality_files: Vec<reiclaw_config::presets::QuickstartPersonalityFile> =
                    files
                        .iter()
                        .filter_map(|filename| {
                            personality_results.get(*filename).map(|content| {
                                reiclaw_config::presets::QuickstartPersonalityFile {
                                    filename: (*filename).to_string(),
                                    content: content.clone(),
                                }
                            })
                        })
                        .collect();
                form.agent = Some(AgentChoice {
                    name,
                    system_prompt,
                    personality_files,
                });
                form.dirty = true;
            }
        }
    };

    // ── Apply validated submission ──────────────────────────────
    match Box::pin(apply_with_surface(submission, &mut cfg, Surface::Cli)).await {
        Ok(applied) => {
            print_quickstart_complete(&applied.alias);
            Ok(())
        }
        Err(errs) => {
            eprintln!();
            eprintln!("Your agent was not created — and nothing on disk was changed.");
            eprintln!(
                "Your existing config is untouched. Fix the following and run quickstart again:"
            );
            eprintln!();
            for e in &errs {
                eprintln!("  • {}: {}", e.step.label(), e.message);
            }
            eprintln!();
            anyhow::bail!(
                "quickstart could not finish: {count} problem(s) to fix",
                count = errs.len()
            )
        }
    }
}

#[cfg(feature = "agent-runtime")]
fn trimmed_agent_name_for_templates(prior_name: Option<&str>) -> String {
    prior_name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            reiclaw_runtime::agent::personality_templates::TemplateContext::default().agent
        })
}

#[cfg(feature = "agent-runtime")]
fn prompt_for_field(
    desc: &reiclaw_runtime::quickstart::FieldDescriptor,
    seed: Option<&str>,
) -> anyhow::Result<Option<String>> {
    use dialoguer::{FuzzySelect, Input, Password};
    use reiclaw_api::config_metadata::PropKind;
    if !desc.help.is_empty() {
        println!("  {}", desc.help);
    }
    let prompt = desc.label.clone();
    if desc.is_secret {
        // dialoguer 0.12 has no Esc-cancellable Password — only Ctrl+C
        // (returns `ErrorKind::Interrupted` wrapped in `dialoguer::Error::IO`).
        // Map that to `Ok(None)` so the caller treats it as "user backed
        // out" instead of bubbling a confusing IO-error message.
        match Password::new()
            .with_prompt(prompt.clone())
            .allow_empty_password(true)
            .interact()
        {
            Ok(pw) => return Ok(Some(pw)),
            Err(e) => {
                let io: std::io::Error = e.into();
                if io.kind() == std::io::ErrorKind::Interrupted {
                    return Ok(None);
                }
                return Err(io.into());
            }
        }
    }
    if let (PropKind::Enum, Some(variants)) = (&desc.kind, &desc.enum_variants) {
        let Some(i) = FuzzySelect::new()
            .with_prompt(prompt)
            .items(variants)
            .default(0)
            .max_length(variants.len().max(1))
            .interact_opt()?
        else {
            return Ok(None);
        };
        return Ok(Some(variants[i].clone()));
    }
    let mut input = Input::<String>::new()
        .with_prompt(prompt)
        .allow_empty(!desc.required);
    if let Some(s) = seed {
        input = input.default(s.to_string());
    } else if let Some(d) = desc.default.as_deref()
        && !d.is_empty()
        && d != reiclaw_config::traits::UNSET_DISPLAY
    {
        // `<unset>` is a display placeholder for an unset Option, not a
        // real default. Seeding it pre-fills the prompt so a bare Enter
        // submits `<unset>`, which the daemon then validates against the
        // field's true type (e.g. a bool) and rejects.
        input = input.default(d.to_string());
    }
    // Same Ctrl+C-as-cancel mapping as the Password branch above.
    match input.interact_text() {
        Ok(v) => Ok(Some(v)),
        Err(e) => {
            let io: std::io::Error = e.into();
            if io.kind() == std::io::ErrorKind::Interrupted {
                Ok(None)
            } else {
                Err(io.into())
            }
        }
    }
}

#[cfg(feature = "agent-runtime")]
fn pick_preset(
    prompt: &str,
    presets: Vec<(&'static str, &'static str, &'static str)>,
    existing: &[String],
) -> anyhow::Result<Option<Result<&'static str, String>>> {
    use dialoguer::FuzzySelect;
    let mut mode_labels: Vec<String> = Vec::new();
    let mut mode_kinds: Vec<&str> = Vec::new();
    if !existing.is_empty() {
        mode_labels.push("Use existing".to_string());
        mode_kinds.push("existing");
    }
    mode_labels.push("Pick a preset".to_string());
    mode_kinds.push("preset");
    let mode = if mode_labels.len() == 1 {
        Some(0)
    } else {
        FuzzySelect::new()
            .with_prompt(prompt)
            .items(&mode_labels)
            .default(0)
            .max_length(mode_labels.len())
            .interact_opt()?
    };
    let Some(mi) = mode else { return Ok(None) };
    if mode_kinds[mi] == "existing" {
        let Some(i) = FuzzySelect::new()
            .with_prompt(format!("Pick an existing {prompt}"))
            .items(existing)
            .default(0)
            .max_length(existing.len().max(1))
            .interact_opt()?
        else {
            return Ok(None);
        };
        return Ok(Some(Err(existing[i].clone())));
    }
    let labels: Vec<String> = presets
        .iter()
        .map(|(_, label, help)| format!("{label}  —  {help}"))
        .collect();
    let Some(i) = FuzzySelect::new()
        .with_prompt(format!("Pick a {prompt} preset"))
        .items(&labels)
        .default(0)
        .max_length(labels.len().max(1))
        .interact_opt()?
    else {
        return Ok(None);
    };
    Ok(Some(Ok(presets[i].0)))
}

#[cfg(all(test, feature = "agent-runtime"))]
mod tests {
    use super::*;
    use reiclaw_config::presets::MemoryChoice;
    use reiclaw_runtime::quickstart::{
        QuickstartStep, QuickstartTypeOption, Surface, validate_only_with_surface,
    };

    fn openai_provider() -> QuickstartTypeOption {
        QuickstartTypeOption {
            kind: "openai".into(),
            display_name: "OpenAI".into(),
            local: false,
            default_runtime_profile: Some("unbounded".into()),
        }
    }

    fn local_provider() -> QuickstartTypeOption {
        QuickstartTypeOption {
            kind: "ollama".into(),
            display_name: "Ollama".into(),
            local: true,
            default_runtime_profile: Some("local_small".into()),
        }
    }

    #[test]
    fn form_with_defaults_seeds_canonical_risk_and_memory_without_blocking_on_channels() {
        let mut form = Form::with_defaults();
        assert!(matches!(form.risk, Some(PresetChoice::Fresh("balanced"))));
        let expected_memory = if reiclaw_memory::MEMORYCORE_COMPILED {
            MemoryChoice::MemoryCore
        } else {
            MemoryChoice::Markdown
        };
        assert_eq!(form.memory, Some(expected_memory));
        assert_eq!(form.channels.len(), 0);
        assert_eq!(form.peer_groups.len(), 0);
        assert!(!form.dirty);
        assert!(!form.all_done());
        assert_eq!(default_checklist_index(&form), CHECKLIST_IDX_PROVIDER);

        form.provider = Some(ProviderChoice::Fresh {
            kind: "openai".into(),
            display_name: "OpenAI".into(),
            alias: "default".into(),
            model: "gpt-5".into(),
            fields: std::collections::HashMap::from([(
                "api_key".to_string(),
                "sk-test-123".to_string(),
            )]),
        });
        assert!(!form.all_done());
        assert_eq!(default_checklist_index(&form), CHECKLIST_IDX_AGENT);

        form.agent = Some(AgentChoice {
            name: "openai".into(),
            system_prompt: String::new(),
            personality_files: Vec::new(),
        });
        // Channels and peer groups are optional and never block Create agent.
        assert!(form.all_done());
        assert_eq!(default_checklist_index(&form), CHECKLIST_IDX_CREATE);
    }

    #[test]
    fn sanitize_agent_alias_always_produces_valid_alias_keys() {
        let cases = [
            ("openai", "openai"),
            ("OpenAI", "openai"),
            ("openai-codex", "openai_codex"),
            ("LM Studio", "lm_studio"),
            ("--my__provider--", "my_provider"),
            ("___", "agent"),
            ("", "agent"),
        ];
        for (raw, expected) in cases {
            let alias = sanitize_agent_alias(raw);
            assert_eq!(alias, expected, "raw input: {raw:?}");
            assert!(
                reiclaw_config::helpers::validate_alias_key(&alias).is_ok(),
                "sanitized alias {alias:?} must pass validate_alias_key"
            );
        }

        let long_raw = format!("{}_suffix", "a".repeat(62));
        let long_alias = sanitize_agent_alias(&long_raw);
        assert!(long_alias.len() <= 63);
        assert!(reiclaw_config::helpers::validate_alias_key(&long_alias).is_ok());
    }

    #[test]
    fn memory_choice_labels_are_descriptive_and_mark_recommended_default() {
        let default_mem = default_memory_choice();
        let default_label = memory_choice_label(default_mem, true);
        assert!(default_label.contains("(recommended)"));
        assert!(default_label.contains("—"));

        let none_label = memory_choice_label(MemoryChoice::None, false);
        assert!(!none_label.contains("(recommended)"));
        assert!(none_label.contains("None"));
        assert!(none_label.contains("stateless"));
    }

    #[test]
    fn step_to_checklist_index_maps_all_quickstart_steps() {
        assert_eq!(
            step_to_checklist_index(QuickstartStep::ModelProvider),
            CHECKLIST_IDX_PROVIDER
        );
        assert_eq!(
            step_to_checklist_index(QuickstartStep::RuntimeProfile),
            CHECKLIST_IDX_PROVIDER
        );
        assert_eq!(
            step_to_checklist_index(QuickstartStep::RiskProfile),
            CHECKLIST_IDX_RISK
        );
        assert_eq!(
            step_to_checklist_index(QuickstartStep::Memory),
            CHECKLIST_IDX_MEMORY
        );
        assert_eq!(
            step_to_checklist_index(QuickstartStep::Channels),
            CHECKLIST_IDX_CHANNELS
        );
        assert_eq!(
            step_to_checklist_index(QuickstartStep::PeerGroups),
            CHECKLIST_IDX_PEER_GROUPS
        );
        assert_eq!(
            step_to_checklist_index(QuickstartStep::Agent),
            CHECKLIST_IDX_AGENT
        );
    }

    #[test]
    fn headless_missing_flags_reports_required_flags_accurately() {
        let remote = openai_provider();
        let local = local_provider();

        assert_eq!(
            headless_missing_flags(None, None, None, None),
            vec!["--model-provider", "--model", "--api-key"]
        );
        assert_eq!(
            headless_missing_flags(Some("openai"), Some("gpt-5"), None, Some(&remote)),
            vec!["--api-key"]
        );
        assert_eq!(
            headless_missing_flags(Some("openai"), Some("gpt-5"), Some("sk-123"), Some(&remote)),
            Vec::<&str>::new()
        );
        assert_eq!(
            headless_missing_flags(Some("ollama"), Some("llama3"), None, Some(&local)),
            Vec::<&str>::new()
        );
    }

    #[test]
    fn build_submission_borrows_form_and_validation_error_preserves_inputs() {
        let providers = vec![openai_provider()];
        let mut form = Form::with_defaults();
        form.provider = Some(ProviderChoice::Fresh {
            kind: "openai".into(),
            display_name: "OpenAI".into(),
            alias: "default".into(),
            model: "gpt-5".into(),
            fields: std::collections::HashMap::from([(
                "api_key".to_string(),
                "sk-test-123".to_string(),
            )]),
        });
        // Invalid agent alias (uppercase + hyphen) should trigger Agent validation error.
        form.agent = Some(AgentChoice {
            name: "Bad-Alias".into(),
            system_prompt: "Keep my prompt".into(),
            personality_files: Vec::new(),
        });

        let submission = form
            .build_submission(&providers, "unbounded")
            .expect("submission builds from borrowed form");
        let cfg = Config::default();
        let errs = validate_only_with_surface(&submission, &cfg, Surface::Cli)
            .expect_err("invalid alias must fail validation");
        assert_ne!(errs.len(), 0);
        assert_eq!(step_to_checklist_index(errs[0].step), CHECKLIST_IDX_AGENT);

        // Form inputs are completely intact for in-place editing.
        assert_eq!(
            form.agent.as_ref().map(|a| a.system_prompt.as_str()),
            Some("Keep my prompt")
        );

        // Fixing the alias allows validation to succeed.
        if let Some(agent) = form.agent.as_mut() {
            agent.name = "openai".into();
        }
        let fixed = form
            .build_submission(&providers, "unbounded")
            .expect("fixed submission builds");
        validate_only_with_surface(&fixed, &cfg, Surface::Cli)
            .expect("fixed submission must pass validation");
    }

    #[test]
    fn format_next_steps_includes_agent_and_daemon_commands() {
        let text = format_next_steps("openai");
        assert!(text.contains("rei agent -a openai"));
        assert!(text.contains("rei daemon"));
    }
}
