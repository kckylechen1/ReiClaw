//! Shared outbound HTTP clients and process proxy application.
//!
//! `zeroclaw-config` owns the persisted proxy schema and validation. This crate
//! owns its runtime application and disposable connection cache; callers refresh
//! that projection from the loaded config at startup and reload.
//!
//! `reqwest::Client::new` / `Client::builder` are banned workspace-wide. This
//! crate implements `RuntimeProxyClientSlot` and the keyed proxy client cache
//! those bans route to, so it alone may call the constructors.

#![allow(
    clippy::disallowed_methods,
    reason = "reiclaw-http owns RuntimeProxyClientSlot and the keyed proxy client cache"
)]

use reiclaw_config::schema::{ProxyConfig, ProxyScope, normalize_proxy_url_option};
use std::collections::{HashMap, VecDeque};
use std::sync::{OnceLock, RwLock};

/// Callers that supply a recipe keep at most this many clients between proxy
/// reloads; the oldest recipe is dropped first.
const CACHED_RECIPE_CLIENTS: usize = 32;

static RUNTIME_PROXY_STATE: OnceLock<RwLock<RuntimeProxyState>> = OnceLock::new();

#[derive(Default)]
struct RuntimeProxyState {
    config: ProxyConfig,
    generation: u64,
    clients: HashMap<String, reqwest::Client>,
    recipe_clients: RecipeClients,
}

/// Clients kept for caller recipes, in publication order, oldest first. The
/// service-key cache above holds one client per service profile, but a recipe
/// arrives once per distinct builder configuration, so this one is bounded.
#[derive(Default)]
struct RecipeClients(VecDeque<(String, reqwest::Client)>);

impl RecipeClients {
    fn get(&self, cache_key: &str) -> Option<reqwest::Client> {
        self.0
            .iter()
            .find(|(key, _)| key == cache_key)
            .map(|(_, client)| client.clone())
    }

    /// Keep `client` for `cache_key` unless one is kept already, and return
    /// the kept client.
    fn keep(&mut self, cache_key: String, client: &reqwest::Client) -> reqwest::Client {
        if let Some(kept) = self.get(&cache_key) {
            return kept;
        }
        self.0.push_back((cache_key, client.clone()));
        while self.0.len() > CACHED_RECIPE_CLIENTS {
            self.0.pop_front();
        }
        client.clone()
    }
}

fn apply_proxy_to_builder(
    config: &ProxyConfig,
    mut builder: reqwest::ClientBuilder,
    service_key: &str,
) -> reqwest::ClientBuilder {
    if !config.should_apply_to_service(service_key) {
        return builder;
    }

    let no_proxy = no_proxy_value(config);

    if let Some(url) = normalize_proxy_url_option(config.all_proxy.as_deref()) {
        match reqwest::Proxy::all(&url) {
            Ok(proxy) => {
                builder = builder.proxy(apply_no_proxy(proxy, no_proxy.clone()));
            }
            Err(error) => {
                ::reiclaw_log::record!(WARN, ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Note).with_outcome(::reiclaw_log::EventOutcome::Unknown).with_attrs(::serde_json::json!({"proxy_url": url, "service_key": service_key, "error": error.to_string()})), "Ignoring invalid all_proxy URL: ");
            }
        }
    }

    if let Some(url) = normalize_proxy_url_option(config.http_proxy.as_deref()) {
        match reqwest::Proxy::http(&url) {
            Ok(proxy) => {
                builder = builder.proxy(apply_no_proxy(proxy, no_proxy.clone()));
            }
            Err(error) => {
                ::reiclaw_log::record!(WARN, ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Note).with_outcome(::reiclaw_log::EventOutcome::Unknown).with_attrs(::serde_json::json!({"proxy_url": url, "service_key": service_key, "error": error.to_string()})), "Ignoring invalid http_proxy URL: ");
            }
        }
    }

    if let Some(url) = normalize_proxy_url_option(config.https_proxy.as_deref()) {
        match reqwest::Proxy::https(&url) {
            Ok(proxy) => {
                builder = builder.proxy(apply_no_proxy(proxy, no_proxy));
            }
            Err(error) => {
                ::reiclaw_log::record!(WARN, ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Note).with_outcome(::reiclaw_log::EventOutcome::Unknown).with_attrs(::serde_json::json!({"proxy_url": url, "service_key": service_key, "error": error.to_string()})), "Ignoring invalid https_proxy URL: ");
            }
        }
    }

    builder
}

fn no_proxy_value(config: &ProxyConfig) -> Option<reqwest::NoProxy> {
    let joined = {
        let list = config.normalized_no_proxy();
        (!list.is_empty()).then(|| list.join(","))
    };
    joined.as_deref().and_then(reqwest::NoProxy::from_string)
}
fn apply_no_proxy(proxy: reqwest::Proxy, no_proxy: Option<reqwest::NoProxy>) -> reqwest::Proxy {
    proxy.no_proxy(no_proxy)
}
fn apply_to_process_env(config: &ProxyConfig) {
    set_proxy_env_pair("HTTP_PROXY", config.http_proxy.as_deref());
    set_proxy_env_pair("HTTPS_PROXY", config.https_proxy.as_deref());
    set_proxy_env_pair("ALL_PROXY", config.all_proxy.as_deref());

    let no_proxy_joined = {
        let list = config.normalized_no_proxy();
        (!list.is_empty()).then(|| list.join(","))
    };
    set_proxy_env_pair("NO_PROXY", no_proxy_joined.as_deref());
}

fn set_proxy_env_pair(key: &str, value: Option<&str>) {
    let lowercase_key = key.to_ascii_lowercase();
    if let Some(value) = value.and_then(|candidate| normalize_proxy_url_option(Some(candidate))) {
        // SAFETY: called during single-threaded config init before async runtime starts.
        unsafe {
            std::env::set_var(key, &value);
            std::env::set_var(lowercase_key, value);
        }
    } else {
        // SAFETY: called during single-threaded config init before async runtime starts.
        unsafe {
            std::env::remove_var(key);
            std::env::remove_var(lowercase_key);
        }
    }
}

fn runtime_proxy_state() -> &'static RwLock<RuntimeProxyState> {
    RUNTIME_PROXY_STATE.get_or_init(|| RwLock::new(RuntimeProxyState::default()))
}

fn runtime_proxy_cache_key(
    service_key: &str,
    timeout_secs: Option<u64>,
    connect_timeout_secs: Option<u64>,
) -> String {
    format!(
        "{}|timeout={}|connect_timeout={}",
        service_key.trim().to_ascii_lowercase(),
        timeout_secs
            .map(|value| value.to_string())
            .unwrap_or_else(|| "none".to_string()),
        connect_timeout_secs
            .map(|value| value.to_string())
            .unwrap_or_else(|| "none".to_string())
    )
}

/// A cached client, or the generation and config snapshot to build one from.
enum ProxyClientLookup {
    Hit(reqwest::Client),
    Miss {
        generation: u64,
        config: ProxyConfig,
    },
}

/// Read from one config snapshot without holding the runtime lock during
/// client construction. A reload invalidates both caches and any pending
/// insertion. Adapted from upstream cda933e6b9937deacbcc0d4d2cd7f1ae5bb4500e;
/// this fork keeps config, generation and cache together in its HTTP runtime
/// owner.
fn lookup_proxy_client(cache_key: &str) -> ProxyClientLookup {
    snapshot(|state| state.clients.get(cache_key).cloned())
}

/// [`lookup_proxy_client`] for a client kept for a caller recipe.
fn lookup_recipe_client(cache_key: &str) -> ProxyClientLookup {
    snapshot(|state| state.recipe_clients.get(cache_key))
}

fn snapshot(find: impl FnOnce(&RuntimeProxyState) -> Option<reqwest::Client>) -> ProxyClientLookup {
    let state = runtime_proxy_state()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(client) = find(&state) {
        return ProxyClientLookup::Hit(client);
    }
    ProxyClientLookup::Miss {
        generation: state.generation,
        config: state.config.clone(),
    }
}

/// Keep a client built for `generation` and return the client to use. A reload
/// during the build leaves it untagged, so the next call rebuilds instead of
/// keeping stale proxy settings. Builders of one key that raced converge on
/// the first published client, so a pool in use is never replaced.
fn publish_proxy_client(
    cache_key: String,
    generation: u64,
    client: &reqwest::Client,
) -> reqwest::Client {
    let mut state = runtime_proxy_state()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if state.generation != generation {
        return client.clone();
    }
    state
        .clients
        .entry(cache_key)
        .or_insert_with(|| client.clone())
        .clone()
}

/// [`publish_proxy_client`] for a client kept for a caller recipe.
fn publish_recipe_client(
    cache_key: String,
    generation: u64,
    client: &reqwest::Client,
) -> reqwest::Client {
    let mut state = runtime_proxy_state()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if state.generation != generation {
        return client.clone();
    }
    state.recipe_clients.keep(cache_key, client)
}

fn build_cached_proxy_client(
    cache_key: String,
    build: impl FnOnce(&ProxyConfig) -> reqwest::Client,
) -> reqwest::Client {
    let (generation, config) = match lookup_proxy_client(&cache_key) {
        ProxyClientLookup::Hit(client) => return client,
        ProxyClientLookup::Miss { generation, config } => (generation, config),
    };
    let client = build(&config);
    publish_proxy_client(cache_key, generation, &client)
}

/// One reusable client for a caller whose builder recipe (headers, CA, timeouts)
/// is fixed for the caller's lifetime, so it cannot share the keyed global cache.
/// The client is rebuilt after a runtime proxy reload. Clones share the cache.
#[derive(Clone)]
pub struct RuntimeProxyClientSlot {
    cached: std::sync::Arc<std::sync::Mutex<Option<(u64, reqwest::Client)>>>,
}

impl Default for RuntimeProxyClientSlot {
    fn default() -> Self {
        Self {
            cached: std::sync::Arc::new(std::sync::Mutex::new(None)),
        }
    }
}

impl RuntimeProxyClientSlot {
    /// Return the cached client, or build one with `build`, which must apply the
    /// runtime proxy itself. Concurrent first callers build once. A failed build
    /// is not cached.
    pub fn get_or_build(
        &self,
        build: impl FnOnce() -> Result<reqwest::Client, reqwest::Error>,
    ) -> Result<reqwest::Client, reqwest::Error> {
        let mut cached = self
            .cached
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Read the generation before building: a reload during the build leaves the
        // entry tagged stale, so the next call rebuilds instead of keeping old proxy
        // settings under a current tag.
        let generation = runtime_proxy_state()
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .generation;
        if let Some((cached_generation, client)) = cached.as_ref()
            && *cached_generation == generation
        {
            return Ok(client.clone());
        }
        let client = build()?;
        *cached = Some((generation, client.clone()));
        Ok(client)
    }

    /// Build through [`build_runtime_proxy_client_configured`], caching until a
    /// runtime proxy reload. Prefer this over calling `reqwest::Client::builder`
    /// in the caller.
    pub fn get_or_build_proxied(
        &self,
        service_key: &str,
        configure: impl FnOnce(reqwest::ClientBuilder) -> reqwest::ClientBuilder,
    ) -> Result<reqwest::Client, reqwest::Error> {
        self.get_or_build(|| build_runtime_proxy_client_configured(service_key, configure))
    }

    /// Like [`Self::get_or_build_proxied`] but does not apply the runtime proxy
    /// (for callers that set `.no_proxy()` or otherwise own proxy policy).
    pub fn get_or_build_configured(
        &self,
        configure: impl FnOnce(reqwest::ClientBuilder) -> reqwest::ClientBuilder,
    ) -> Result<reqwest::Client, reqwest::Error> {
        self.get_or_build(|| build_client_configured(configure))
    }
}

pub fn set_runtime_proxy_config(config: ProxyConfig) {
    let mut state = runtime_proxy_state()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    state.config = config;
    state.generation = state.generation.wrapping_add(1);
    state.clients.clear();
    state.recipe_clients = RecipeClients::default();
}

pub fn runtime_proxy_config() -> ProxyConfig {
    runtime_proxy_state()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .config
        .clone()
}

/// Reapply the persisted canonical `[proxy]` config at process startup.
///
/// The model-visible `proxy_config` tool no longer registers, so the
/// persisted config file is the only way proxy state changes; the daemon
/// must therefore make the loaded file effective on its own:
///
/// - the runtime proxy global (read by every proxy-aware client builder)
///   is seeded unconditionally, whatever the scope, and
/// - process proxy environment variables are broadcast only when the
///   config is enabled with `scope = "environment"`, matching the
///   condition the retired `apply_env` action enforced.
///
/// A config that fails `validate()` is applied disabled (mirroring the
/// original config-load behavior): the global gets the explicit default
/// and no environment variable is written. Callers must invoke this once
/// per process boot, before the multi-threaded async runtime (and any
/// task that reads proxy environment variables) starts — process-env
/// mutation is only sound there. A daemon reload refreshes only the
/// runtime global (`set_runtime_proxy_config`), keeping live-env
/// application restart-only.
pub fn apply_persisted_proxy_on_boot(proxy: &ProxyConfig) {
    let mut effective = proxy.clone();
    if let Err(error) = effective.validate() {
        ::reiclaw_log::record!(
            WARN,
            ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Note)
                .with_outcome(::reiclaw_log::EventOutcome::Unknown)
                .with_attrs(::serde_json::json!({"error": error.to_string()})),
            "Invalid persisted proxy configuration ignored at startup; applying disabled proxy"
        );
        effective.enabled = false;
    }
    set_runtime_proxy_config(effective.clone());
    if effective.enabled && effective.scope == ProxyScope::Environment {
        apply_to_process_env(&effective);
    }
}

pub fn apply_runtime_proxy_to_builder(
    builder: reqwest::ClientBuilder,
    service_key: &str,
) -> reqwest::ClientBuilder {
    apply_proxy_to_builder(&runtime_proxy_config(), builder, service_key)
}

/// Start from `reqwest::Client::builder()`, apply `configure`, then the runtime
/// proxy for `service_key`. Use for one-shot or DNS-pinned clients that cannot
/// share the keyed cache recipe. Long-lived callers with a fixed recipe should
/// prefer [`RuntimeProxyClientSlot::get_or_build_proxied`].
pub fn build_runtime_proxy_client_configured(
    service_key: &str,
    configure: impl FnOnce(reqwest::ClientBuilder) -> reqwest::ClientBuilder,
) -> Result<reqwest::Client, reqwest::Error> {
    let builder = configure(reqwest::Client::builder());
    apply_runtime_proxy_to_builder(builder, service_key).build()
}

/// Start from `reqwest::Client::builder()` and apply `configure` without the
/// runtime proxy. Use when the caller sets `.no_proxy()` or owns proxy policy.
pub fn build_client_configured(
    configure: impl FnOnce(reqwest::ClientBuilder) -> reqwest::ClientBuilder,
) -> Result<reqwest::Client, reqwest::Error> {
    configure(reqwest::Client::builder()).build()
}

/// Build like [`build_runtime_proxy_client_configured`] and keep the client
/// for `service_key` and `recipe` until the next runtime proxy reload.
///
/// For an owner that is rebuilt often while its builder recipe never changes,
/// such as a per-session model provider: a fresh client reloads the trust store
/// and drops its pooled connections. `recipe` must change whenever the builder
/// would (headers, CA, timeouts), so two recipes never share a client; it is
/// keyed under the normalized `service_key`, so services never share one
/// either. At most `CACHED_RECIPE_CLIENTS` recipes are kept. A failed build
/// is not cached.
pub fn build_cached_runtime_proxy_client_configured(
    service_key: &str,
    recipe: &str,
    configure: impl FnOnce(reqwest::ClientBuilder) -> reqwest::ClientBuilder,
) -> Result<reqwest::Client, reqwest::Error> {
    let cache_key = recipe_cache_key(service_key, recipe);
    let (generation, config) = match lookup_recipe_client(&cache_key) {
        ProxyClientLookup::Hit(client) => return Ok(client),
        ProxyClientLookup::Miss { generation, config } => (generation, config),
    };
    let client =
        apply_proxy_to_builder(&config, configure(reqwest::Client::builder()), service_key)
            .build()?;
    Ok(publish_recipe_client(cache_key, generation, &client))
}

fn recipe_cache_key(service_key: &str, recipe: &str) -> String {
    format!(
        "{}|recipe={recipe}",
        runtime_proxy_cache_key(service_key, None, None)
    )
}

pub fn build_runtime_proxy_client(service_key: &str) -> reqwest::Client {
    let cache_key = runtime_proxy_cache_key(service_key, None, None);
    build_cached_proxy_client(cache_key, |config| {
        let builder = apply_proxy_to_builder(config, reqwest::Client::builder(), service_key);
        builder.build().unwrap_or_else(|error| {
            ::reiclaw_log::record!(
                WARN,
                ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Note)
                    .with_outcome(::reiclaw_log::EventOutcome::Unknown)
                    .with_attrs(
                        ::serde_json::json!({"service_key": service_key, "error": error.to_string()})
                    ),
                "Failed to build proxied client: "
            );
            reqwest::Client::new()
        })
    })
}

pub fn build_runtime_proxy_client_with_timeouts(
    service_key: &str,
    timeout_secs: u64,
    connect_timeout_secs: u64,
) -> reqwest::Client {
    build_runtime_proxy_client_with_timeouts_inner(
        service_key,
        timeout_secs,
        connect_timeout_secs,
        false,
    )
}

pub fn build_runtime_proxy_client_with_timeouts_no_redirect(
    service_key: &str,
    timeout_secs: u64,
    connect_timeout_secs: u64,
) -> reqwest::Client {
    build_runtime_proxy_client_with_timeouts_inner(
        service_key,
        timeout_secs,
        connect_timeout_secs,
        true,
    )
}

fn build_runtime_proxy_client_with_timeouts_inner(
    service_key: &str,
    timeout_secs: u64,
    connect_timeout_secs: u64,
    no_redirect: bool,
) -> reqwest::Client {
    let base_key =
        runtime_proxy_cache_key(service_key, Some(timeout_secs), Some(connect_timeout_secs));
    let cache_key = if no_redirect {
        format!("{base_key}|redirect=none")
    } else {
        base_key
    };
    build_cached_proxy_client(cache_key, |config| {
        let mut builder = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(timeout_secs))
            .connect_timeout(std::time::Duration::from_secs(connect_timeout_secs));
        if no_redirect {
            builder = builder.redirect(reqwest::redirect::Policy::none());
        }
        let builder = apply_proxy_to_builder(config, builder, service_key);
        builder.build().unwrap_or_else(|error| {
            ::reiclaw_log::record!(
                WARN,
                ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Note)
                    .with_outcome(::reiclaw_log::EventOutcome::Unknown)
                    .with_attrs(
                        ::serde_json::json!({"service_key": service_key, "error": error.to_string()})
                    ),
                "Failed to build proxied timeout client: "
            );
            let mut fallback = reqwest::Client::builder();
            if no_redirect {
                fallback = fallback.redirect(reqwest::redirect::Policy::none());
            }
            fallback.build().unwrap_or_else(|_| reqwest::Client::new())
        })
    })
}

/// Build an HTTP client for a channel, using an explicit per-channel proxy URL
/// when configured. Falls back to the global runtime proxy when `proxy_url` is
/// `None` or empty.
pub fn build_channel_proxy_client(service_key: &str, proxy_url: Option<&str>) -> reqwest::Client {
    match normalize_proxy_url_option(proxy_url) {
        Some(url) => build_explicit_proxy_client(service_key, &url, None, None),
        None => build_runtime_proxy_client(service_key),
    }
}

/// Build an HTTP client for a channel with custom timeouts, using an explicit
/// per-channel proxy URL when configured. Falls back to the global runtime
/// proxy when `proxy_url` is `None` or empty.
pub fn build_channel_proxy_client_with_timeouts(
    service_key: &str,
    proxy_url: Option<&str>,
    timeout_secs: u64,
    connect_timeout_secs: u64,
) -> reqwest::Client {
    match normalize_proxy_url_option(proxy_url) {
        Some(url) => build_explicit_proxy_client(
            service_key,
            &url,
            Some(timeout_secs),
            Some(connect_timeout_secs),
        ),
        None => build_runtime_proxy_client_with_timeouts(
            service_key,
            timeout_secs,
            connect_timeout_secs,
        ),
    }
}

/// Apply an explicit proxy URL to a `reqwest::ClientBuilder`, returning the
/// modified builder. Used by channels that specify a per-channel `proxy_url`.
pub fn apply_channel_proxy_to_builder(
    builder: reqwest::ClientBuilder,
    service_key: &str,
    proxy_url: Option<&str>,
) -> reqwest::ClientBuilder {
    match normalize_proxy_url_option(proxy_url) {
        Some(url) => apply_explicit_proxy_to_builder(builder, service_key, &url),
        None => apply_runtime_proxy_to_builder(builder, service_key),
    }
}

/// Build a client with a single explicit proxy URL (http+https via `Proxy::all`).
fn build_explicit_proxy_client(
    service_key: &str,
    proxy_url: &str,
    timeout_secs: Option<u64>,
    connect_timeout_secs: Option<u64>,
) -> reqwest::Client {
    let cache_key = format!(
        "explicit|{}|{}|timeout={}|connect_timeout={}",
        service_key.trim().to_ascii_lowercase(),
        proxy_url,
        timeout_secs
            .map(|v| v.to_string())
            .unwrap_or_else(|| "none".to_string()),
        connect_timeout_secs
            .map(|v| v.to_string())
            .unwrap_or_else(|| "none".to_string()),
    );
    build_cached_proxy_client(cache_key, |_| {
        let mut builder = reqwest::Client::builder();
        if let Some(t) = timeout_secs {
            builder = builder.timeout(std::time::Duration::from_secs(t));
        }
        if let Some(ct) = connect_timeout_secs {
            builder = builder.connect_timeout(std::time::Duration::from_secs(ct));
        }
        builder = apply_explicit_proxy_to_builder(builder, service_key, proxy_url);
        builder.build().unwrap_or_else(|error| {
            ::reiclaw_log::record!(WARN, ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Note).with_outcome(::reiclaw_log::EventOutcome::Unknown).with_attrs(::serde_json::json!({"service_key": service_key, "proxy_url": proxy_url, "error": error.to_string()})), "Failed to build channel proxy client: ");
            reqwest::Client::new()
        })
    })
}

/// Apply a single explicit proxy URL to a builder via `Proxy::all`.
fn apply_explicit_proxy_to_builder(
    mut builder: reqwest::ClientBuilder,
    service_key: &str,
    proxy_url: &str,
) -> reqwest::ClientBuilder {
    match reqwest::Proxy::all(proxy_url) {
        Ok(proxy) => {
            builder = builder.proxy(proxy);
        }
        Err(error) => {
            ::reiclaw_log::record!(WARN, ::reiclaw_log::Event::new(module_path!(), ::reiclaw_log::Action::Note).with_outcome(::reiclaw_log::EventOutcome::Unknown).with_attrs(::serde_json::json!({"proxy_url": proxy_url, "service_key": service_key, "error": error.to_string()})), "Ignoring invalid channel proxy_url: ");
        }
    }
    builder
}

/// Read a response without retaining more than the configured byte budget.
/// Adapted from upstream a6bd19174bb028c7f3236ea9a389a2305e40c880.
/// `None` preserves the explicit unlimited setting. Known oversize bodies fail
/// before polling; unknown-length bodies stop at the cap without waiting for EOF.
pub async fn read_bounded_body(
    mut response: reqwest::Response,
    limit: Option<usize>,
) -> Result<(Vec<u8>, bool), Box<dyn std::error::Error + Send + Sync>> {
    let content_length = response.content_length();
    if let Some(cap) = limit
        && response
            .content_length()
            .is_some_and(|length| length > cap as u64)
    {
        return Err(std::io::Error::other("Response Content-Length exceeds size limit").into());
    }
    let mut bytes = Vec::new();
    loop {
        if limit.is_some_and(|cap| bytes.len() >= cap) {
            let complete = content_length.is_some_and(|length| length == bytes.len() as u64);
            return Ok((bytes, !complete));
        }
        let Some(chunk) = response.chunk().await? else {
            return Ok((bytes, false));
        };
        let take = limit.map_or(chunk.len(), |cap| chunk.len().min(cap - bytes.len()));
        bytes.extend_from_slice(&chunk[..take]);
    }
}

#[cfg(test)]
mod tests;
