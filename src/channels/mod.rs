pub mod listing;
pub mod session_backend {
    pub use reiclaw_infra::session_backend::*;
}
pub mod session_sqlite {
    pub use reiclaw_infra::session_sqlite::*;
}

pub use reiclaw_api::channel::{Channel, ChannelMessage, SendMessage};
pub use reiclaw_config::multi_agent::{
    ChannelIdentityNormalizer, bind_channel_identity_into, channel_alias_configured,
    channel_identity_normalizer,
};

use crate::config::Config;
use anyhow::{Context, Result};
use std::path::PathBuf;
use std::process::Command;

const SYSTEMD_STATUS_ARGS: [&str; 3] = ["--user", "is-active", "rei.service"];
const SYSTEMD_RESTART_ARGS: [&str; 3] = ["--user", "restart", "rei.service"];
const OPENRC_STATUS_ARGS: [&str; 2] = ["rei", "status"];
const OPENRC_RESTART_ARGS: [&str; 2] = ["rei", "restart"];

pub async fn handle_command(command: crate::ChannelCommands, config: &Config) -> Result<()> {
    match command {
        crate::ChannelCommands::Start => {
            anyhow::bail!("Start must be handled in main.rs (requires async runtime)")
        }
        crate::ChannelCommands::Doctor => {
            anyhow::bail!("Doctor must be handled in main.rs (requires async runtime)")
        }
        crate::ChannelCommands::List { .. } => {
            println!("Channels:");
            println!("  ✅ CLI (always available)");
            for entry in listing::supported_channels(&config.channels) {
                println!(
                    "  {} {}",
                    if entry.configured { "✅" } else { "❌" },
                    entry.name
                );
            }
            let configured = config.channels.channels();
            let mut aliases: Vec<_> = configured
                .iter()
                .flat_map(|channel| {
                    config
                        .get_map_keys(&format!("channels.{}", channel.kind))
                        .unwrap_or_default()
                        .into_iter()
                        .map(move |alias| format!("{}.{alias}", channel.kind))
                })
                .collect();
            aliases.sort();
            for alias in aliases {
                println!("     {alias}");
            }
            let unsupported = listing::configured_unsupported_channels(&config.channels);
            if !unsupported.is_empty() {
                println!();
                println!("  Configured but unsupported by this build:");
                for entry in &unsupported {
                    println!(
                        "  🚫 {name} (configured, owner unavailable)",
                        name = entry.name
                    );
                }
                println!(
                    "  Enable the gateway build feature for webhook ingress. Telegram and ACP run as separate bridge binaries."
                );
            }
            let retired = listing::configured_retired_channels(&config.channels);
            if !retired.is_empty() {
                println!();
                println!("  Configured sections of retired transports (no runner exists):");
                for entry in &retired {
                    println!(
                        "  ⚠️ {name} (section parses, nothing runs; remove it)",
                        name = entry.name
                    );
                }
                println!("  Live surfaces: Telegram bridge, webhook ingress.");
            }
            println!();
            println!("To start channels: rei channel start");
            println!("To check health:    rei channel doctor");
            println!("To configure:      rei config set channels.<name>.<field>=<value>");
            Ok(())
        }
        crate::ChannelCommands::BindTelegram { identity, alias } => {
            Box::pin(bind_telegram_identity(config, &identity, &alias)).await
        }
        crate::ChannelCommands::Send {
            message,
            channel_id,
            recipient,
        } => send_channel_message(config, &channel_id, &recipient, &message).await,
        crate::ChannelCommands::Create { .. }
        | crate::ChannelCommands::Rename { .. }
        | crate::ChannelCommands::Delete { .. } => {
            anyhow::bail!("alias commands must be handled in main.rs (they change the config)")
        }
    }
}

pub async fn bind_telegram_identity(config: &Config, identity: &str, alias: &str) -> Result<()> {
    let normalizer = channel_identity_normalizer("telegram")
        .context("telegram identity normalizer must be registered")?;
    let normalized = normalizer(identity);
    let mut updated = config.clone();

    if !bind_channel_identity_into(&mut updated, "telegram", alias, identity)? {
        println!("✅ Telegram identity already bound to telegram.{alias}: {normalized}");
        return Ok(());
    }

    Box::pin(updated.save()).await?;
    println!("✅ Bound Telegram identity {normalized} to telegram.{alias}");
    println!("   Saved to {}", updated.config_path.display());
    match maybe_restart_managed_daemon_service() {
        Ok(true) => {
            println!("🔄 Detected running managed daemon service; reloaded automatically.");
        }
        Ok(false) => {
            println!(
                "ℹ️ No managed daemon service detected. If `rei daemon`/`channel start` is already running, restart it to load the updated allowlist."
            );
        }
        Err(e) => {
            eprintln!(
                "⚠️ Allowlist saved, but failed to reload daemon service automatically: {e}\n\
                 Restart service manually with `rei service stop && rei service start`."
            );
        }
    }
    Ok(())
}

fn maybe_restart_managed_daemon_service() -> Result<bool> {
    if cfg!(target_os = "macos") {
        let home = directories::UserDirs::new()
            .map(|u| u.home_dir().to_path_buf())
            .context("Could not find home directory")?;
        let plist = home
            .join("Library")
            .join("LaunchAgents")
            .join("com.reiclaw.daemon.plist");
        if !plist.exists() {
            return Ok(false);
        }

        let list_output = Command::new("launchctl")
            .arg("list")
            .output()
            .context("Failed to query launchctl list")?;
        let listed = String::from_utf8_lossy(&list_output.stdout);
        if !listed.contains("com.reiclaw.daemon") {
            return Ok(false);
        }

        let _ = Command::new("launchctl")
            .args(["stop", "com.reiclaw.daemon"])
            .output();
        let start_output = Command::new("launchctl")
            .args(["start", "com.reiclaw.daemon"])
            .output()
            .context("Failed to start launchd daemon service")?;
        if !start_output.status.success() {
            let stderr = String::from_utf8_lossy(&start_output.stderr);
            anyhow::bail!("launchctl start failed: {}", stderr.trim());
        }

        return Ok(true);
    }

    if cfg!(target_os = "linux") {
        // OpenRC (system-wide) takes precedence over systemd (user-level)
        let openrc_init_script = PathBuf::from("/etc/init.d/rei");
        if openrc_init_script.exists()
            && let Ok(status_output) = Command::new("rc-service").args(OPENRC_STATUS_ARGS).output()
            && status_output.status.success()
        {
            let restart_output = Command::new("rc-service")
                .args(OPENRC_RESTART_ARGS)
                .output()
                .context("Failed to restart OpenRC daemon service")?;
            if !restart_output.status.success() {
                let stderr = String::from_utf8_lossy(&restart_output.stderr);
                anyhow::bail!("rc-service restart failed: {}", stderr.trim());
            }
            return Ok(true);
        }

        // Systemd (user-level)
        let home = directories::UserDirs::new()
            .map(|u| u.home_dir().to_path_buf())
            .context("Could not find home directory")?;
        let unit_path: PathBuf = home
            .join(".config")
            .join("systemd")
            .join("user")
            .join("rei.service");
        if !unit_path.exists() {
            return Ok(false);
        }

        let active_output = Command::new("systemctl")
            .args(SYSTEMD_STATUS_ARGS)
            .output()
            .context("Failed to query systemd service state")?;
        let state = String::from_utf8_lossy(&active_output.stdout);
        if !state.trim().eq_ignore_ascii_case("active") {
            return Ok(false);
        }

        let restart_output = Command::new("systemctl")
            .args(SYSTEMD_RESTART_ARGS)
            .output()
            .context("Failed to restart systemd daemon service")?;
        if !restart_output.status.success() {
            let stderr = String::from_utf8_lossy(&restart_output.stderr);
            anyhow::bail!("systemctl restart failed: {}", stderr.trim());
        }

        return Ok(true);
    }

    Ok(false)
}

#[cfg(feature = "agent-runtime")]
#[allow(clippy::unused_async)]
pub async fn send_channel_message(
    config: &Config,
    channel_id: &str,
    recipient: &str,
    message: &str,
) -> Result<()> {
    if config.gateway.bridges.contains_key(channel_id) {
        reiclaw_runtime::cron::scheduler::enqueue_for_bridge(
            config, channel_id, recipient, None, message,
        )
        .with_context(|| format!("Failed to enqueue message for bridge {channel_id}"))?;
        println!("Message queued for bridge {channel_id}.");
        return Ok(());
    }
    anyhow::bail!(
        "Channel `{channel_id}` is not configured under `[gateway.bridges.{channel_id}]` \
         (in-process channels have been retired; outbound delivery runs through gateway bridges)"
    )
}

#[cfg(not(feature = "agent-runtime"))]
#[allow(clippy::unused_async)]
pub async fn send_channel_message(
    _config: &Config,
    channel_id: &str,
    _recipient: &str,
    _message: &str,
) -> Result<()> {
    anyhow::bail!(
        "Channel `{channel_id}` requires the `agent-runtime` feature and a configured gateway bridge"
    )
}

#[cfg(feature = "agent-runtime")]
#[allow(clippy::unused_async)]
pub async fn deliver_announcement(
    config: &Config,
    channel: &str,
    target: &str,
    thread_id: Option<String>,
    output: &str,
) -> Result<()> {
    if config.gateway.bridges.contains_key(channel) {
        return reiclaw_runtime::cron::scheduler::enqueue_for_bridge(
            config,
            channel,
            target,
            thread_id.as_deref(),
            output,
        );
    }
    anyhow::bail!(
        "delivery channel `{channel}` is not configured under `[gateway.bridges.{channel}]` \
         (in-process channels have been retired; outbound delivery runs through gateway bridges)"
    )
}

pub async fn start_channels(
    _config: Config,
    cancel: tokio_util::sync::CancellationToken,
) -> Result<()> {
    #[cfg(feature = "agent-runtime")]
    reiclaw_runtime::health::mark_component_ok("channels");
    println!(
        "In-process channels are retired; run `rei gateway` (or `rei daemon`) \
         and connect channel bridge processes over `/ws/chat` and `/ws/bridge`."
    );
    cancel.cancelled().await;
    Ok(())
}

#[allow(clippy::unused_async)]
pub async fn doctor_channels(config: Config) -> Result<()> {
    if config.gateway.bridges.is_empty() {
        println!("No gateway bridges configured. Run `rei quickstart` to set one up.");
        return Ok(());
    }
    println!("🩺 ReiClaw Channel Bridge Doctor");
    println!();
    for name in config.gateway.bridges.keys() {
        println!("  ✅ {name:<9} bridge configured (`[gateway.bridges.{name}]`)");
    }
    Ok(())
}
