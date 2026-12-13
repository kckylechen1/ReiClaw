use reiclaw_macros::Configurable;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use super::schema::{
    AssemblyAiTranscriptionProviderConfig, DeepgramTranscriptionProviderConfig,
    GoogleTranscriptionProviderConfig, GroqTranscriptionProviderConfig,
    LocalWhisperTranscriptionProviderConfig, OpenAiTranscriptionProviderConfig,
};
use super::schema::{
    EdgeTtsProviderConfig, ElevenLabsTtsProviderConfig, GoogleTtsProviderConfig,
    OpenAITtsProviderConfig, PiperTtsProviderConfig, TtsProviderConfig as TtsBaseConfig,
};
use super::schema::{ModelProviderConfig, OpenAIModelProviderConfig};

#[macro_export]
macro_rules! define_provider_ref {
    ($name:ident, $category_doc:literal $(, $validator:path)?) => {
        #[doc = concat!("Reference to a configured `[", $category_doc, ".<type>.<alias>]` entry.")]
        /// Empty value means "no preference" (opt-out). Non-empty values must
        /// resolve to a configured alias; `Config::validate()` enforces this.
        #[derive(
            Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize,
        )]
        #[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let value = <String as serde::Deserialize>::deserialize(deserializer)?;
                $( $validator(&value).map_err(serde::de::Error::custom)?; )?
                Ok(Self(value))
            }
        }

        impl $name {
            #[must_use]
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }

            #[must_use]
            pub fn is_empty(&self) -> bool {
                self.0.is_empty()
            }

            #[must_use]
            pub fn into_inner(self) -> String {
                self.0
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                std::fmt::Display::fmt(&self.0, f)
            }
        }

        impl std::ops::Deref for $name {
            type Target = str;
            fn deref(&self) -> &str {
                &self.0
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl From<String> for $name {
            fn from(v: String) -> Self {
                Self(v)
            }
        }

        impl From<&str> for $name {
            fn from(v: &str) -> Self {
                Self(v.to_string())
            }
        }

        impl From<$name> for String {
            fn from(v: $name) -> Self {
                v.0
            }
        }

        impl PartialEq<str> for $name {
            fn eq(&self, other: &str) -> bool {
                self.0 == other
            }
        }

        impl PartialEq<&str> for $name {
            fn eq(&self, other: &&str) -> bool {
                self.0 == *other
            }
        }

        impl PartialEq<String> for $name {
            fn eq(&self, other: &String) -> bool {
                &self.0 == other
            }
        }
    };
}

define_provider_ref!(
    ModelProviderRef,
    "providers.models",
    reject_retired_model_provider
);
define_provider_ref!(TtsProviderRef, "providers.tts");
define_provider_ref!(TranscriptionProviderRef, "providers.transcription");
define_provider_ref!(ChannelRef, "channels");
define_provider_ref!(RiskProfileRef, "risk_profiles");
define_provider_ref!(RuntimeProfileRef, "runtime_profiles");
define_provider_ref!(PersonaRef, "personas");
define_provider_ref!(CardRef, "cards");

pub const MAX_FALLBACK_DEPTH: usize = 3;

/// Old names are recognized for migration diagnostics without creating a provider.
pub const RETIRED_MODEL_PROVIDERS: &[&str] = &[
    "01ai",
    "ai21",
    "ai21-labs",
    "aihubmix",
    "aliyun",
    "aliyun-bailian",
    "anthropic",
    "anthropic-custom",
    "anyscale",
    "arcee",
    "ark",
    "astrai",
    "atomic-chat",
    "atomic_chat",
    "avian",
    "aws-bedrock",
    "azure",
    "azure-openai",
    "azure_openai",
    "baichuan",
    "baidu",
    "bailian",
    "baseten",
    "bedrock",
    "bigmodel",
    "build.nvidia.com",
    "cerebras",
    "claude",
    "claude-code",
    "cloudflare",
    "cloudflare-ai",
    "codex",
    "cohere",
    "compatible",
    "copilot",
    "custom",
    "dashscope",
    "dashscope-cn",
    "dashscope-international",
    "dashscope-intl",
    "dashscope-us",
    "deep-infra",
    "deep-myst",
    "deepinfra",
    "deepmyst",
    "deepseek",
    "doubao",
    "doubao-cn",
    "featherless",
    "fireworks",
    "fireworks-ai",
    "friendli",
    "friendliai",
    "gemini",
    "gemini-cli",
    "gemini_cli",
    "github-copilot",
    "github-models",
    "github_models",
    "glm",
    "glm-cn",
    "glm-global",
    "google",
    "google-gemini",
    "grok",
    "groq",
    "hf",
    "huggingface",
    "hunyuan",
    "hyperbolic",
    "inception",
    "kilo",
    "kilo-cli",
    "kilocli",
    "kimi",
    "kimi-cn",
    "kimi-code",
    "kimi-global",
    "kimi-intl",
    "kimi_coding",
    "kimi_for_coding",
    "lambda-ai",
    "lambda_ai",
    "lepton",
    "lepton-ai",
    "lingyiwanwu",
    "lite-llm",
    "litellm",
    "llama.cpp",
    "llamacpp",
    "lm-studio",
    "lmstudio",
    "manifest",
    "minimax",
    "minimax-cn",
    "minimax-global",
    "minimax-intl",
    "minimax-io",
    "minimax-oauth",
    "minimax-oauth-cn",
    "minimax-oauth-global",
    "minimax-portal",
    "minimax-portal-cn",
    "minimax-portal-global",
    "minimaxi",
    "mistral",
    "moonshot",
    "moonshot-cn",
    "moonshot-global",
    "moonshot-intl",
    "morph",
    "nearai",
    "nebius",
    "novita",
    "nscale",
    "nvidia",
    "nvidia-nim",
    "ollama",
    "ollama-cloud",
    "openai-codex",
    "openai-compatible",
    "openai_codex",
    "openai_compatible",
    "opencode",
    "opencode-go",
    "opencode-zen",
    "openrouter",
    "osaurus",
    "ovh",
    "ovhcloud",
    "perplexity",
    "qianfan",
    "qwen",
    "qwen-cn",
    "qwen-code",
    "qwen-international",
    "qwen-intl",
    "qwen-oauth",
    "qwen-us",
    "qwen_oauth",
    "reka",
    "sambanova",
    "sglang",
    "silicon-flow",
    "siliconflow",
    "step",
    "step-intl",
    "stepfun",
    "stepfun-intl",
    "synthetic",
    "telnyx",
    "tencent",
    "together",
    "together-ai",
    "upstage",
    "venice",
    "vercel",
    "vercel-ai",
    "vllm",
    "volcengine",
    "xai",
    "yi",
    "z.ai",
    "z.ai-cn",
    "z.ai-global",
    "zai",
    "zai-cn",
    "zai-global",
    "zhipu",
    "zhipu-cn",
    "zhipu-global",
];

pub const RESPONSES_MIGRATION: &str = "Configure [providers.models.openai.<alias>] with wire_api = \"responses\" and set base_url to your OpenAI Responses-compatible endpoint. Set that endpoint's api_key explicitly.";

/// A pre-write configuration refusal. Callers must not restore an earlier
/// snapshot after this error: the guard has not changed the on-disk file.
#[derive(Debug)]
pub struct RetiredModelProviderError(&'static str);

impl std::fmt::Display for RetiredModelProviderError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "Model provider `{}` is retired. {RESPONSES_MIGRATION}",
            self.0
        )
    }
}

impl std::error::Error for RetiredModelProviderError {}

pub fn retired_model_provider_names() -> impl Iterator<Item = &'static str> {
    RETIRED_MODEL_PROVIDERS.iter().copied()
}

pub fn require_openai_model_provider(name: &str) -> anyhow::Result<()> {
    reject_retired_model_provider(name)?;
    anyhow::ensure!(
        name == "openai",
        "Unknown model provider or alias. {RESPONSES_MIGRATION}"
    );
    Ok(())
}

pub fn reject_responses_wire_api(wire_api: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        wire_api == "responses",
        "Unsupported model provider wire_api. {RESPONSES_MIGRATION}"
    );
    Ok(())
}

pub fn reject_retired_openai_auth() -> anyhow::Error {
    RetiredModelProviderError("openai-codex").into()
}

pub(crate) fn validate_responses_kind(kind: &str) -> anyhow::Result<()> {
    if kind == "tachi" {
        return Ok(());
    }
    require_openai_model_provider(kind)
}

impl ModelProviderConfig {
    /// Send this alias through the owner-local Tachi Responses broker.
    pub fn uses_tachi_broker(&self) -> bool {
        self.kind.as_deref().map(str::trim) == Some("tachi")
    }
}

pub fn validate_responses_entry(entry: &ModelProviderConfig) -> anyhow::Result<()> {
    if entry.uses_tachi_broker() {
        anyhow::ensure!(
            entry.api_key.is_none()
                && entry.uri.is_none()
                && entry.extra_headers.is_empty()
                && entry.tls_ca_cert_path.is_none(),
            "Tachi owns this alias's credentials and endpoint. Remove api_key, uri, headers and TLS settings."
        );
        anyhow::ensure!(
            entry.fallback.is_empty() && entry.fallback_models.is_empty(),
            "Tachi inference aliases cannot configure provider or model fallback."
        );
        anyhow::ensure!(
            entry.vision != Some(true),
            "Tachi inference supports text and function tools only."
        );
        anyhow::ensure!(
            entry.max_tokens.is_none_or(|v| (1..=8192).contains(&v))
                && entry.timeout_secs.is_none_or(|v| (1..=60).contains(&v)),
            "Tachi inference requires max_tokens in 1..=8192 and timeout_secs in 1..=60."
        );
        return Ok(());
    }
    if let Some(kind) = entry
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|kind| !kind.is_empty())
    {
        require_openai_model_provider(kind)?;
    }
    Ok(())
}

pub fn reject_retired_model_provider(name: &str) -> anyhow::Result<()> {
    // References may include an alias or a legacy endpoint suffix. Never echo
    // either: endpoints and alias values can contain private information.
    // Whole-name match plus every separator-delimited prefix: spellings such
    // as `z.ai` contain the alias separator themselves.
    let name = name.trim().to_ascii_lowercase();
    let candidates = std::iter::once(name.as_str()).chain(
        name.match_indices(['.', ':'])
            .map(|(index, _)| &name[..index]),
    );
    for candidate in candidates {
        if let Some(retired) = retired_model_provider_names().find(|retired| *retired == candidate)
        {
            return Err(RetiredModelProviderError(retired).into());
        }
    }
    Ok(())
}

pub(crate) fn check_model_provider_prop(path: &str, value: &str) -> anyhow::Result<()> {
    if let Some(suffix) = path
        .strip_prefix("providers.models.")
        .or_else(|| path.strip_prefix("model_providers."))
        .or_else(|| path.strip_prefix("model_provider."))
    {
        reject_retired_model_provider(suffix)?;
        if suffix.starts_with("openai.") {
            return match suffix.rsplit('.').next() {
                Some("wire_api") if !value.is_empty() => reject_responses_wire_api(value),
                Some("requires_openai_auth") => Err(reject_retired_openai_auth()),
                Some("kind") if !value.trim().is_empty() => validate_responses_kind(value.trim()),
                _ => Ok(()),
            };
        }
    }
    match path.rsplit('.').next() {
        Some(
            "model_provider"
            | "vision_model_provider"
            | "classifier_provider"
            | "summary_provider"
            | "default_provider"
            | "default_model_provider",
        ) => reject_retired_model_provider(value),
        Some("advisor") => {
            reject_retired_model_provider(value.trim().strip_prefix("model:").unwrap_or_default())
        }
        _ => Ok(()),
    }
}

/// Inspect only provider selectors and family keys, never arbitrary string
/// values such as model IDs, credentials, headers, or operator-chosen aliases.
pub fn reject_retired_model_provider_config(value: &toml::Value) -> anyhow::Result<()> {
    fn check_selector(value: Option<&toml::Value>) -> anyhow::Result<()> {
        if let Some(name) = value.and_then(toml::Value::as_str) {
            reject_retired_model_provider(name)?;
        }
        Ok(())
    }
    for key in [
        "default_provider",
        "model_provider",
        "default_model_provider",
    ] {
        check_selector(value.get(key))?;
    }
    for map in [
        value.get("model_provider"),
        value.get("model_providers"),
        value.get("providers").and_then(|v| v.get("models")),
    ] {
        if let Some(table) = map.and_then(toml::Value::as_table) {
            for (family, entries) in table {
                reject_retired_model_provider(family)?;
                if let Some(aliases) = entries.as_table() {
                    for alias in aliases.values() {
                        if let Some(kind) = alias.get("kind").and_then(toml::Value::as_str)
                            && !kind.trim().is_empty()
                        {
                            validate_responses_kind(kind.trim())?;
                        }
                        if let Some(wire) = alias.get("wire_api").and_then(toml::Value::as_str) {
                            reject_responses_wire_api(wire)?;
                        }
                        if alias
                            .get("requires_openai_auth")
                            .is_some_and(|value| value.as_bool() != Some(false))
                        {
                            return Err(reject_retired_openai_auth());
                        }
                        if let Some(fallbacks) =
                            alias.get("fallback").and_then(toml::Value::as_array)
                        {
                            for fallback in fallbacks {
                                check_selector(Some(fallback))?;
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some(providers) = value.get("providers") {
        check_selector(providers.get("default_provider"))?;
        if let Some(fields) = providers.as_table() {
            for family in fields.keys() {
                reject_retired_model_provider(family)?;
            }
        }
    }
    if let Some(services) = value
        .get("proxy")
        .and_then(|proxy| proxy.get("services"))
        .and_then(toml::Value::as_array)
    {
        for family in services
            .iter()
            .filter_map(|service| service.as_str()?.trim().strip_prefix("model_provider."))
        {
            reject_retired_model_provider(family)?;
        }
    }
    if let Some(agents) = value.get("agents").and_then(toml::Value::as_table) {
        for agent in agents.values() {
            check_selector(agent.get("vision_model_provider"))?;
            check_selector(agent.get("provider"))?;
            check_selector(agent.get("model_provider"))?;
            check_selector(agent.get("classifier_provider"))?;
            check_selector(agent.get("summary_provider"))?;
            if let Some(advisor) = agent.get("advisor").and_then(toml::Value::as_str) {
                check_model_provider_prop("advisor", advisor)?;
            }
        }
    }
    if let Some(profiles) = value
        .get("runtime_profiles")
        .and_then(toml::Value::as_table)
    {
        for profile in profiles.values() {
            check_selector(
                profile
                    .get("context_compression")
                    .and_then(|value| value.get("summary_provider")),
            )?;
        }
    }
    if let Some(rates) = value
        .get("cost")
        .and_then(|v| v.get("rates"))
        .and_then(|v| v.get("providers"))
        .and_then(|v| v.get("models"))
        .and_then(toml::Value::as_table)
    {
        for family in rates.keys() {
            reject_retired_model_provider(family)?;
        }
    }
    check_selector(
        value
            .get("multimodal")
            .and_then(|v| v.get("vision_model_provider")),
    )?;
    for routes in [
        value.get("model_routes"),
        value.get("embedding_routes"),
        value.get("providers").and_then(|v| v.get("model_routes")),
    ] {
        if let Some(routes) = routes.and_then(toml::Value::as_array) {
            for route in routes {
                check_selector(route.get("provider"))?;
                check_selector(route.get("model_provider"))?;
            }
        }
    }
    Ok(())
}

#[macro_export]
macro_rules! for_each_model_provider_slot {
    ($mac:ident) => {
        $mac! {
            (openai, "openai", OpenAIModelProviderConfig),
        }
    };
}

macro_rules! emit_model_providers_struct {
    ($(($field:ident, $type_str:literal, $cfg_ty:ty)),+ $(,)?) => {
        /// Typed model provider container with one alias map per provider family.
        #[derive(Debug, Clone, Default, Serialize, Configurable)]
        #[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
        #[prefix = "providers.models"]
        pub struct ModelProviders {
            $(
                #[serde(default, skip_serializing_if = "HashMap::is_empty")]
                #[nested]
                pub $field: HashMap<String, $cfg_ty>,
            )+
        }

        impl<'de> Deserialize<'de> for ModelProviders {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                #[derive(Deserialize)]
                struct Slots {
                    $(
                        #[serde(default)]
                        $field: HashMap<String, $cfg_ty>,
                    )+
                    #[serde(flatten)]
                    unknown: HashMap<String, serde::de::IgnoredAny>,
                }
                let slots = Slots::deserialize(deserializer)?;
                for family in slots.unknown.keys() {
                    reject_retired_model_provider(family).map_err(serde::de::Error::custom)?;
                }
                let providers = Self { $( $field: slots.$field, )+ };
                for (_, _, entry) in providers.iter_entries() {
                    validate_responses_entry(entry).map_err(serde::de::Error::custom)?;
                }
                Ok(providers)
            }
        }
    };
}
for_each_model_provider_slot!(emit_model_providers_struct);

impl ModelProviders {
    pub fn iter_entries(&self) -> impl Iterator<Item = (&'static str, &str, &ModelProviderConfig)> {
        let mut out: Vec<(&'static str, &str, &ModelProviderConfig)> = Vec::new();
        macro_rules! emit_iter {
            ($(($field:ident, $type_str:literal, $cfg_ty:ty)),+ $(,)?) => {
                $(
                    for (alias, cfg) in &self.$field {
                        out.push(($type_str, alias.as_str(), &cfg.base));
                    }
                )+
            };
        }
        for_each_model_provider_slot!(emit_iter);
        out.into_iter()
    }

    /// Iterate every entry mutably across every typed slot.
    pub fn iter_entries_mut(
        &mut self,
    ) -> impl Iterator<Item = (&'static str, &str, &mut ModelProviderConfig)> {
        let mut out: Vec<(&'static str, &str, &mut ModelProviderConfig)> = Vec::new();
        macro_rules! emit_iter_mut {
            ($(($field:ident, $type_str:literal, $cfg_ty:ty)),+ $(,)?) => {
                $(
                    for (alias, cfg) in self.$field.iter_mut() {
                        out.push(($type_str, alias.as_str(), &mut cfg.base));
                    }
                )+
            };
        }
        for_each_model_provider_slot!(emit_iter_mut);
        out.into_iter()
    }

    /// Look up the shared base config for a given `<provider_type>.<alias>`
    /// pair. Returns `None` when the family isn't recognized OR when
    /// the alias doesn't exist in that family's typed slot.
    pub fn find(&self, family: &str, alias: &str) -> Option<&ModelProviderConfig> {
        macro_rules! emit_get {
            ($(($field:ident, $type_str:literal, $cfg_ty:ty)),+ $(,)?) => {
                match family {
                    $( $type_str => self.$field.get(alias).map(|cfg| &cfg.base), )+
                    _ => None,
                }
            };
        }
        for_each_model_provider_slot!(emit_get)
    }

    pub fn find_by_name(&self, name: &str) -> Option<(&'static str, String, &ModelProviderConfig)> {
        if let Some((kind, alias)) = name.split_once('.') {
            macro_rules! emit_dotted {
                ($(($field:ident, $type_str:literal, $cfg_ty:ty)),+ $(,)?) => {
                    match kind {
                        $( $type_str => self.$field.get(alias).map(|c| ($type_str, alias.to_string(), &c.base)), )+
                        _ => None,
                    }
                };
            }
            return for_each_model_provider_slot!(emit_dotted);
        }
        self.openai
            .get(name)
            .map(|entry| ("openai", name.to_string(), &entry.base))
    }

    pub fn ensure(&mut self, family: &str, alias: &str) -> Option<&mut ModelProviderConfig> {
        macro_rules! emit_ensure {
            ($(($field:ident, $type_str:literal, $cfg_ty:ty)),+ $(,)?) => {
                match family {
                    $(
                        $type_str => Some(
                            &mut self
                                .$field
                                .entry(alias.to_string())
                                .or_default()
                                .base,
                        ),
                    )+
                    _ => None,
                }
            };
        }
        for_each_model_provider_slot!(emit_ensure)
    }

    /// True when `family`'s typed slot has at least one configured
    /// alias entry. Returns `false` for unknown families.
    pub fn contains_model_provider_type(&self, family: &str) -> bool {
        macro_rules! emit_contains {
            ($(($field:ident, $type_str:literal, $cfg_ty:ty)),+ $(,)?) => {
                match family {
                    $( $type_str => !self.$field.is_empty(), )+
                    _ => false,
                }
            };
        }
        for_each_model_provider_slot!(emit_contains)
    }

    /// Iterate the alias keys for a given model_provider type. Returns an empty
    /// iterator for unknown model_provider types.
    pub fn aliases_of<'a>(&'a self, family: &str) -> Box<dyn Iterator<Item = &'a str> + 'a> {
        macro_rules! emit_aliases {
            ($(($field:ident, $type_str:literal, $cfg_ty:ty)),+ $(,)?) => {
                match family {
                    $( $type_str => Box::new(self.$field.keys().map(String::as_str)), )+
                    _ => Box::new(std::iter::empty()),
                }
            };
        }
        for_each_model_provider_slot!(emit_aliases)
    }

    /// Canonical family slot names, straight from
    /// `for_each_model_provider_slot!`. Use this to distinguish "unknown
    /// family" from "known family, missing alias" in validation messages,
    /// and to detect raw-TOML sections that deserialization silently drops.
    #[must_use]
    pub fn slot_names() -> &'static [&'static str] {
        macro_rules! emit_slot_names {
            ($(($field:ident, $type_str:literal, $cfg_ty:ty)),+ $(,)?) => {
                &[$($type_str),+]
            };
        }
        const NAMES: &[&str] = for_each_model_provider_slot!(emit_slot_names);
        NAMES
    }

    /// Remove the entry for `<provider_type>.<alias>`, returning whether it
    /// existed. Returns `false` for unknown families.
    pub fn remove_alias(&mut self, family: &str, alias: &str) -> bool {
        macro_rules! emit_remove {
            ($(($field:ident, $type_str:literal, $cfg_ty:ty)),+ $(,)?) => {
                match family {
                    $( $type_str => self.$field.remove(alias).is_some(), )+
                    _ => false,
                }
            };
        }
        for_each_model_provider_slot!(emit_remove)
    }

    /// True when no slot has any entry.
    pub fn is_empty(&self) -> bool {
        macro_rules! emit_is_empty {
            ($(($field:ident, $type_str:literal, $cfg_ty:ty)),+ $(,)?) => {
                $( self.$field.is_empty() && )+ true
            };
        }
        for_each_model_provider_slot!(emit_is_empty)
    }

    /// Total number of (provider_type, alias) entries across all slots.
    pub fn len(&self) -> usize {
        macro_rules! emit_len {
            ($(($field:ident, $type_str:literal, $cfg_ty:ty)),+ $(,)?) => {
                0 $( + self.$field.len() )+
            };
        }
        for_each_model_provider_slot!(emit_len)
    }
}

/// Typed TTS-provider container — one slot per TTS family. Mirrors
/// `ModelProviders` but smaller (TTS has a closed set of 5 families:
/// openai, elevenlabs, google, edge, piper). No catch-all needed.
#[derive(Debug, Clone, Default, Serialize, Deserialize, Configurable)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[prefix = "providers.tts"]
pub struct TtsProviders {
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    #[nested]
    pub openai: HashMap<String, OpenAITtsProviderConfig>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    #[nested]
    pub elevenlabs: HashMap<String, ElevenLabsTtsProviderConfig>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    #[nested]
    pub google: HashMap<String, GoogleTtsProviderConfig>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    #[nested]
    pub edge: HashMap<String, EdgeTtsProviderConfig>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    #[nested]
    pub piper: HashMap<String, PiperTtsProviderConfig>,
}

impl TtsProviders {
    /// Iterate every TTS entry across every typed slot, yielding
    /// `(family, alias, &base)` triples.
    pub fn iter_entries(
        &self,
    ) -> Box<dyn Iterator<Item = (&'static str, &str, &TtsBaseConfig)> + '_> {
        Box::new(
            std::iter::empty()
                .chain(
                    self.openai
                        .iter()
                        .map(|(a, c)| ("openai", a.as_str(), &c.base)),
                )
                .chain(
                    self.elevenlabs
                        .iter()
                        .map(|(a, c)| ("elevenlabs", a.as_str(), &c.base)),
                )
                .chain(
                    self.google
                        .iter()
                        .map(|(a, c)| ("google", a.as_str(), &c.base)),
                )
                .chain(self.edge.iter().map(|(a, c)| ("edge", a.as_str(), &c.base)))
                .chain(
                    self.piper
                        .iter()
                        .map(|(a, c)| ("piper", a.as_str(), &c.base)),
                ),
        )
    }

    /// Iterate every TTS entry mutably across every typed slot.
    pub fn iter_entries_mut(
        &mut self,
    ) -> Box<dyn Iterator<Item = (&'static str, &str, &mut TtsBaseConfig)> + '_> {
        Box::new(
            std::iter::empty()
                .chain(
                    self.openai
                        .iter_mut()
                        .map(|(a, c)| ("openai", a.as_str(), &mut c.base)),
                )
                .chain(
                    self.elevenlabs
                        .iter_mut()
                        .map(|(a, c)| ("elevenlabs", a.as_str(), &mut c.base)),
                )
                .chain(
                    self.google
                        .iter_mut()
                        .map(|(a, c)| ("google", a.as_str(), &mut c.base)),
                )
                .chain(
                    self.edge
                        .iter_mut()
                        .map(|(a, c)| ("edge", a.as_str(), &mut c.base)),
                )
                .chain(
                    self.piper
                        .iter_mut()
                        .map(|(a, c)| ("piper", a.as_str(), &mut c.base)),
                ),
        )
    }

    /// True when no slot has any entry.
    pub fn is_empty(&self) -> bool {
        self.openai.is_empty()
            && self.elevenlabs.is_empty()
            && self.google.is_empty()
            && self.edge.is_empty()
            && self.piper.is_empty()
    }
}

/// Typed transcription-provider container — one slot per STT family.
/// Mirrors `ModelProviders` / `TtsProviders`. Closed set of 6 families:
/// groq, openai, deepgram, assemblyai, google, local_whisper.
#[derive(Debug, Clone, Default, Serialize, Deserialize, Configurable)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[prefix = "providers.transcription"]
pub struct TranscriptionProviders {
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    #[nested]
    pub groq: HashMap<String, GroqTranscriptionProviderConfig>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    #[nested]
    pub openai: HashMap<String, OpenAiTranscriptionProviderConfig>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    #[nested]
    pub deepgram: HashMap<String, DeepgramTranscriptionProviderConfig>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    #[nested]
    pub assemblyai: HashMap<String, AssemblyAiTranscriptionProviderConfig>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    #[nested]
    pub google: HashMap<String, GoogleTranscriptionProviderConfig>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    #[nested]
    pub local_whisper: HashMap<String, LocalWhisperTranscriptionProviderConfig>,
}

pub enum TranscriptionProviderEntry<'a> {
    Groq(&'a GroqTranscriptionProviderConfig),
    OpenAi(&'a OpenAiTranscriptionProviderConfig),
    Deepgram(&'a DeepgramTranscriptionProviderConfig),
    AssemblyAi(&'a AssemblyAiTranscriptionProviderConfig),
    Google(&'a GoogleTranscriptionProviderConfig),
    LocalWhisper(&'a LocalWhisperTranscriptionProviderConfig),
}

impl TranscriptionProviders {
    /// True when no slot has any entry.
    pub fn is_empty(&self) -> bool {
        self.groq.is_empty()
            && self.openai.is_empty()
            && self.deepgram.is_empty()
            && self.assemblyai.is_empty()
            && self.google.is_empty()
            && self.local_whisper.is_empty()
    }

    /// Iterate every configured (family, alias) pair across all six slots.
    pub fn iter_aliases(&self) -> impl Iterator<Item = (&'static str, &str)> {
        let mut out: Vec<(&'static str, &str)> = Vec::new();
        for k in self.groq.keys() {
            out.push(("groq", k.as_str()));
        }
        for k in self.openai.keys() {
            out.push(("openai", k.as_str()));
        }
        for k in self.deepgram.keys() {
            out.push(("deepgram", k.as_str()));
        }
        for k in self.assemblyai.keys() {
            out.push(("assemblyai", k.as_str()));
        }
        for k in self.google.keys() {
            out.push(("google", k.as_str()));
        }
        for k in self.local_whisper.keys() {
            out.push(("local_whisper", k.as_str()));
        }
        out.into_iter()
    }

    pub fn iter_entries(
        &self,
    ) -> Box<dyn Iterator<Item = (&'static str, &str, TranscriptionProviderEntry<'_>)> + '_> {
        Box::new(
            std::iter::empty()
                .chain(self.groq.iter().map(|(alias, config)| {
                    (
                        "groq",
                        alias.as_str(),
                        TranscriptionProviderEntry::Groq(config),
                    )
                }))
                .chain(self.openai.iter().map(|(alias, config)| {
                    (
                        "openai",
                        alias.as_str(),
                        TranscriptionProviderEntry::OpenAi(config),
                    )
                }))
                .chain(self.deepgram.iter().map(|(alias, config)| {
                    (
                        "deepgram",
                        alias.as_str(),
                        TranscriptionProviderEntry::Deepgram(config),
                    )
                }))
                .chain(self.assemblyai.iter().map(|(alias, config)| {
                    (
                        "assemblyai",
                        alias.as_str(),
                        TranscriptionProviderEntry::AssemblyAi(config),
                    )
                }))
                .chain(self.google.iter().map(|(alias, config)| {
                    (
                        "google",
                        alias.as_str(),
                        TranscriptionProviderEntry::Google(config),
                    )
                }))
                .chain(self.local_whisper.iter().map(|(alias, config)| {
                    (
                        "local_whisper",
                        alias.as_str(),
                        TranscriptionProviderEntry::LocalWhisper(config),
                    )
                })),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tachi_kind_keeps_custody_and_retries_out_of_body_config() {
        for forbidden in [
            r#"api_key = "vault:FIXTURE""#,
            r#"base_url = "https://local.invalid""#,
            r#"fallback = ["openai.direct"]"#,
            r#"extra_headers = { Authorization = "fixture" }"#,
            r#"fallback_models = ["other"]"#,
            "vision = true",
        ] {
            let config = format!("[openai.pilot]\nkind = 'tachi'\n{forbidden}");
            assert!(
                toml::from_str::<ModelProviders>(&config).is_err(),
                "{forbidden}"
            );
        }
        let aliases = toml::from_str::<ModelProviders>(
            "[openai.pilot]\nkind='tachi'\nmodel='fixture'\n[openai.direct]\nmodel='fixture'\napi_key='direct-fixture'"
        ).unwrap();
        assert!(aliases.openai["pilot"].base.uses_tachi_broker());
        assert!(!aliases.openai["direct"].base.uses_tachi_broker());
    }

    fn live_model_provider_slots() -> Vec<&'static str> {
        macro_rules! collect_slot_names {
            ($(($field:ident, $type_str:literal, $cfg_ty:ty)),+ $(,)?) => {
                vec![$($type_str),+]
            };
        }
        for_each_model_provider_slot!(collect_slot_names)
    }

    #[test]
    fn retired_spellings_never_collide_with_a_live_slot() {
        let live = live_model_provider_slots();
        for name in retired_model_provider_names() {
            assert!(
                !live.contains(&name),
                "{name} is both retired and a live slot"
            );
        }
        for slot in live {
            assert!(
                reject_retired_model_provider(&format!("{slot}.some_alias")).is_ok(),
                "live slot {slot} must not be refused"
            );
        }
    }

    #[test]
    fn retired_spellings_name_the_responses_replacement_without_echoing_the_alias() {
        let mut checked = 0;
        for retired in retired_model_provider_names() {
            for reference in [retired.to_string(), format!("{retired}.private_alias")] {
                let error = reject_retired_model_provider(&reference)
                    .expect_err("retired model provider must be refused")
                    .to_string();
                assert!(
                    error.contains(&format!("`{retired}` is retired")),
                    "{reference}: {error}"
                );
                assert!(error.contains("providers.models.openai.<alias>"), "{error}");
                assert!(error.contains("base_url"), "{error}");
                assert!(!error.contains("private_alias"), "{error}");
            }
            checked += 1;
        }
        assert!(checked >= 55, "only {checked} retired provider spellings");
    }

    #[test]
    fn spellings_that_contain_the_alias_separator_are_still_refused() {
        for name in ["z.ai", "z.ai-cn", "build.nvidia.com", "z.ai.private_alias"] {
            assert!(reject_retired_model_provider(name).is_err(), "{name}");
        }
    }

    #[test]
    fn config_scan_refuses_retired_compat_selectors_everywhere_a_reference_resolves() {
        for body in [
            "[providers.models.mistral.home]\napi_key = 'private-test-key'\n",
            "[agents.owner]\nmodel_provider = 'deepseek.home'\n",
            "[agents.owner]\nsummary_provider = 'xai.home'\n",
            "[providers.models.openai.home]\nfallback = ['groq_like', 'together.home']\n",
            "[[model_routes]]\nhint = 'fast'\nmodel_provider = 'cerebras.home'\nmodel = 'm'\n",
            "[multimodal]\nvision_model_provider = 'moonshot.home'\n",
        ] {
            let value: toml::Value = toml::from_str(body).unwrap();
            let error = reject_retired_model_provider_config(&value)
                .expect_err(body)
                .to_string();
            assert!(error.contains("is retired"), "{body}: {error}");
            assert!(error.contains("providers.models.openai.<alias>"), "{error}");
            assert!(!error.contains("private-test-key"), "{error}");
        }
    }

    #[test]
    fn transcription_iter_entries_walks_every_typed_slot() {
        let mut providers = TranscriptionProviders::default();
        providers
            .groq
            .insert("fast".into(), GroqTranscriptionProviderConfig::default());
        providers.openai.insert(
            "whisper".into(),
            OpenAiTranscriptionProviderConfig::default(),
        );
        providers.deepgram.insert(
            "nova".into(),
            DeepgramTranscriptionProviderConfig::default(),
        );
        providers.assemblyai.insert(
            "default".into(),
            AssemblyAiTranscriptionProviderConfig::default(),
        );
        providers.google.insert(
            "speech".into(),
            GoogleTranscriptionProviderConfig::default(),
        );
        providers.local_whisper.insert(
            "lan".into(),
            LocalWhisperTranscriptionProviderConfig::default(),
        );

        let entries: Vec<(&str, String, &str)> = providers
            .iter_entries()
            .map(|(family, alias, entry)| {
                let variant = match entry {
                    TranscriptionProviderEntry::Groq(_) => "groq",
                    TranscriptionProviderEntry::OpenAi(_) => "openai",
                    TranscriptionProviderEntry::Deepgram(_) => "deepgram",
                    TranscriptionProviderEntry::AssemblyAi(_) => "assemblyai",
                    TranscriptionProviderEntry::Google(_) => "google",
                    TranscriptionProviderEntry::LocalWhisper(_) => "local_whisper",
                };
                (family, alias.to_string(), variant)
            })
            .collect();

        assert_eq!(
            entries,
            vec![
                ("groq", "fast".into(), "groq"),
                ("openai", "whisper".into(), "openai"),
                ("deepgram", "nova".into(), "deepgram"),
                ("assemblyai", "default".into(), "assemblyai"),
                ("google", "speech".into(), "google"),
                ("local_whisper", "lan".into(), "local_whisper"),
            ]
        );
    }
}

/// Top-level wrapper for every configured provider category.
#[derive(Debug, Clone, Default, Serialize, Deserialize, Configurable)]
#[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
#[prefix = "providers"]
pub struct Providers {
    /// Model providers — `[providers.models.<type>.<alias>]`.
    #[serde(default)]
    #[nested]
    pub models: ModelProviders,

    /// Text-to-speech providers — `[providers.tts.<type>.<alias>]`.
    #[serde(default)]
    #[nested]
    pub tts: TtsProviders,

    /// Transcription / speech-to-text providers — `[providers.transcription.<type>.<alias>]`.
    #[serde(default)]
    #[nested]
    pub transcription: TranscriptionProviders,
}

macro_rules! emit_model_cost_rates_struct {
    ($(($field:ident, $type_str:literal, $cfg_ty:ty)),+ $(,)?) => {
        /// `[cost.rates.providers.models.<type>.<model>]` — token-cost rates
        /// per (provider type, model). One slot per provider type; each
        /// slot is a `HashMap<model_id, ModelCostRates>`. The slot list
        /// matches `ModelProviders` byte-for-byte (same source macro).
        #[derive(Debug, Clone, Default, Serialize, Deserialize, Configurable)]
        #[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
        #[prefix = "cost.rates.providers.models"]
        pub struct ModelCostRatesByProvider {
            $(
                #[serde(default, skip_serializing_if = "HashMap::is_empty")]
                #[nested]
                #[resource_key]
                pub $field: HashMap<String, super::schema::ModelCostRates>,
            )+
        }

        impl ModelCostRatesByProvider {
            /// Lookup rates by `(provider_type, model_id)`.
            #[must_use]
            pub fn get(
                &self,
                provider_type: &str,
                model_id: &str,
            ) -> Option<&super::schema::ModelCostRates> {
                match provider_type {
                    $(
                        $type_str => self.$field.get(model_id),
                    )+
                    _ => None,
                }
            }

            /// Iterate every priced model across every slot, yielding
            /// `(provider_type, model_id, &rates)` triples. Mirrors
            /// `ModelProviders::iter_entries` so callers can walk both
            /// the providers and the rate sheet with the same loop shape.
            pub fn iter_entries(
                &self,
            ) -> impl Iterator<Item = (&'static str, &str, &super::schema::ModelCostRates)> {
                let mut out: Vec<(&'static str, &str, &super::schema::ModelCostRates)> = Vec::new();
                $(
                    for (model_id, rates) in &self.$field {
                        out.push(($type_str, model_id.as_str(), rates));
                    }
                )+
                out.into_iter()
            }

            /// True when no slot has any priced model.
            pub fn is_empty(&self) -> bool {
                $(self.$field.is_empty())&&+
            }
        }
    };
}
for_each_model_provider_slot!(emit_model_cost_rates_struct);

/// Slot list for TTS providers. Single source of truth shared between
/// the typed-provider wrapper and the cost-rates wrapper — adding a TTS
/// family is a one-line edit here.
#[macro_export]
macro_rules! for_each_tts_provider_slot {
    ($mac:ident, $rate_ty:ty) => {
        $mac! {
            $rate_ty,
            (openai, "openai"),
            (elevenlabs, "elevenlabs"),
            (google, "google"),
            (edge, "edge"),
            (piper, "piper"),
        }
    };
}

/// Slot list for transcription providers.
#[macro_export]
macro_rules! for_each_transcription_provider_slot {
    ($mac:ident, $rate_ty:ty) => {
        $mac! {
            $rate_ty,
            (groq, "groq"),
            (openai, "openai"),
            (deepgram, "deepgram"),
            (assemblyai, "assemblyai"),
            (google, "google"),
            (local_whisper, "local_whisper"),
        }
    };
}

/// Collect the `$type_str` names out of a rate-typed slot macro
/// (`for_each_tts_provider_slot!` / `for_each_transcription_provider_slot!`).
/// The `$rate_ty` head is consumed and ignored; the macro exists so
/// `slot_names()` derives from the same source the structs are built from.
macro_rules! collect_rate_slot_names {
    ($rate_ty:ty, $(($field:ident, $type_str:literal)),+ $(,)?) => {
        &[$($type_str),+]
    };
}

impl TtsProviders {
    /// Canonical TTS family slot names, derived from
    /// `for_each_tts_provider_slot!`.
    #[must_use]
    pub fn slot_names() -> &'static [&'static str] {
        const NAMES: &[&str] = for_each_tts_provider_slot!(collect_rate_slot_names, ());
        NAMES
    }
}

impl TranscriptionProviders {
    /// Canonical transcription family slot names, derived from
    /// `for_each_transcription_provider_slot!`.
    #[must_use]
    pub fn slot_names() -> &'static [&'static str] {
        const NAMES: &[&str] = for_each_transcription_provider_slot!(collect_rate_slot_names, ());
        NAMES
    }
}

/// Emit a `<Family>CostRatesByProvider` struct from a slot list. Used
/// by both the TTS and transcription cost-rate wrappers — every field,
/// every dispatch arm, every iter row expands from one slot list. No
/// hand-typed `match "openai" => self.openai` tables anywhere.
macro_rules! emit_simple_cost_rates_struct {
    (
        $struct_name:ident,
        $rate_ty:ty,
        $prefix:literal,
        $resource_doc:literal,
        $(($field:ident, $type_str:literal)),+ $(,)?
    ) => {
        #[doc = concat!("`", $prefix, ".<type>.<", $resource_doc, ">`")]
        ///  — per-(provider type, resource) cost rates.
        #[derive(Debug, Clone, Default, Serialize, Deserialize, Configurable)]
        #[cfg_attr(feature = "schema-export", derive(schemars::JsonSchema))]
        #[prefix = $prefix]
        pub struct $struct_name {
            $(
                #[serde(default, skip_serializing_if = "HashMap::is_empty")]
                #[nested]
                #[resource_key]
                pub $field: HashMap<String, $rate_ty>,
            )+
        }

        impl $struct_name {
            /// Lookup rates by `(provider_type, resource_id)`.
            #[must_use]
            pub fn get(&self, provider_type: &str, resource_id: &str) -> Option<&$rate_ty> {
                match provider_type {
                    $($type_str => self.$field.get(resource_id),)+
                    _ => None,
                }
            }

            /// Iterate `(provider_type, resource_id, &rates)` across every
            /// slot.
            pub fn iter_entries(
                &self,
            ) -> impl Iterator<Item = (&'static str, &str, &$rate_ty)> {
                let mut out: Vec<(&'static str, &str, &$rate_ty)> = Vec::new();
                $(
                    for (resource_id, rates) in &self.$field {
                        out.push(($type_str, resource_id.as_str(), rates));
                    }
                )+
                out.into_iter()
            }

            /// True when no slot has any priced resource.
            pub fn is_empty(&self) -> bool {
                $(self.$field.is_empty())&&+
            }
        }
    };
}

macro_rules! emit_tts_cost_rates_struct {
    ($rate_ty:ty, $($slot:tt),+ $(,)?) => {
        emit_simple_cost_rates_struct! {
            TtsCostRatesByProvider,
            $rate_ty,
            "cost.rates.providers.tts",
            "voice",
            $($slot),+
        }
    };
}
for_each_tts_provider_slot!(emit_tts_cost_rates_struct, super::schema::TtsCostRates);

macro_rules! emit_transcription_cost_rates_struct {
    ($rate_ty:ty, $($slot:tt),+ $(,)?) => {
        emit_simple_cost_rates_struct! {
            TranscriptionCostRatesByProvider,
            $rate_ty,
            "cost.rates.providers.transcription",
            "model",
            $($slot),+
        }
    };
}
for_each_transcription_provider_slot!(
    emit_transcription_cost_rates_struct,
    super::schema::TranscriptionCostRates
);
