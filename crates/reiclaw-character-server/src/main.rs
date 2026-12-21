use clap::Parser;
use reiclaw_character::affect::{AffectContext, AffectMode};
use reiclaw_character_mcp::CharacterMcpRouter;
use reiclaw_character_service::{CharacterService, HostPolicy};
use reiclaw_character_store::CharacterStore;
use std::{io, path::PathBuf};

/// Serve one owner's character over MCP on stdin and stdout.
#[derive(Parser)]
struct Args {
    #[arg(long)]
    data_dir: PathBuf,
    #[arg(long)]
    owner_id: Option<String>,
    #[arg(long, default_value = "default")]
    agent_id: String,
    #[arg(long,default_value="companion",value_parser=AffectMode::parse)]
    affect_mode: AffectMode,
    #[arg(long)]
    explicit_desire_allowed: bool,
    #[arg(long)]
    device_bound: bool,
    /// Enable permanent review decisions only on a trusted owner connection.
    #[arg(long)]
    allow_owner_review: bool,
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    let store = match args.owner_id {
        Some(id) => CharacterStore::open_owner(args.data_dir, id)?,
        None => CharacterStore::open_dir(args.data_dir)?,
    };
    let policy = HostPolicy {
        affect_context: AffectContext {
            mode: args.affect_mode,
            interactive: true,
            device_bound: args.device_bound,
            explicit_desire_allowed: args.explicit_desire_allowed,
        },
        owner_review_enabled: args.allow_owner_review,
        ..Default::default()
    };
    let service = CharacterService::new(store, &args.agent_id, policy)?;
    CharacterMcpRouter::new(service).serve_stdio(io::stdin().lock(), io::stdout().lock())?;
    Ok(())
}
