use super::*;
use crate::cron::{
    CronJobPatch, claim_job, clear_stale_locks, list_runs, pause_job, remove_job, resume_job,
    sync_declarative_jobs, update_job,
};
use jiff::Timestamp;
use reiclaw_config::schema::{
    AliasedAgentConfig, CronJobDecl, HyperionWakeConfig, McpBundleConfig, McpServerConfig,
    McpTransport, RiskProfileConfig,
};
use tempfile::TempDir;

const JOB: &str = "review";
const AGENT: &str = "copilot";
const PROFILE: &str = "hyperion_trading";
const START: &str = "w1:0123456789abcdef0123456789abcdef:9007199254740993";

fn fixture(tmp: &TempDir) -> Config {
    let mut cfg = Config {
        data_dir: tmp.path().join("data"),
        config_path: tmp.path().join("config.toml"),
        ..Default::default()
    };
    cfg.scheduler.enabled = true;
    cfg.gateway.hyperion_wake = Some(HyperionWakeConfig {
        hmac_secret: "synthetic-fixture".into(),
        job_id: JOB.into(),
        mcp_server: "ledger".into(),
        initial_cursor: START.into(),
    });
    cfg.mcp.enabled = true;
    cfg.mcp.servers.push(McpServerConfig {
        name: "ledger".into(),
        transport: McpTransport::Http,
        url: Some("http://127.0.0.1:1/mcp".into()),
        ..Default::default()
    });
    cfg.mcp_bundles.insert(
        "reads".into(),
        McpBundleConfig {
            servers: vec!["ledger".into()],
            ..Default::default()
        },
    );
    let tools = Some(vec!["ledger__hapi_risk".to_owned()]);
    cfg.risk_profiles.insert(
        PROFILE.into(),
        RiskProfileConfig {
            level: AutonomyLevel::Supervised,
            allowed_tools: tools.clone(),
            auto_approve: vec![],
            ..Default::default()
        },
    );
    cfg.runtime_profiles
        .insert(AGENT.into(), Default::default());
    cfg.providers
        .models
        .openai
        .insert(AGENT.into(), Default::default());
    cfg.providers
        .models
        .openai
        .get_mut(AGENT)
        .unwrap()
        .base
        .model = Some("fixture-model".into());
    cfg.agents.insert(
        AGENT.into(),
        AliasedAgentConfig {
            model_provider: format!("openai.{AGENT}").into(),
            risk_profile: PROFILE.into(),
            runtime_profile: AGENT.into(),
            cron_jobs: vec![JOB.into()],
            mcp_bundles: vec!["reads".into()],
            ..Default::default()
        },
    );
    cfg.cron.insert(
        JOB.into(),
        CronJobDecl {
            job_type: "agent".into(),
            uses_memory: false,
            prompt: Some("Identify missing evidence.".into()),
            schedule: CronScheduleDecl::Every {
                every_ms: 86_400_000,
            },
            allowed_tools: tools,
            ..Default::default()
        },
    );
    sync_declarative_jobs(&cfg, &cfg.cron).unwrap();
    cfg
}

#[test]
fn disabled_mismatched_or_expanded_grants_never_schedule_reads() {
    let tmp = TempDir::new().unwrap();
    let cfg = fixture(&tmp);
    binding(&cfg).unwrap();
    for i in 0..15 {
        let mut c = cfg.clone();
        let profile = c.risk_profiles.get_mut(PROFILE).unwrap();
        let job = c.cron.get_mut(JOB).unwrap();
        match i {
            0 => c.gateway.hyperion_wake = None,
            1 => c.scheduler.enabled = false,
            2 => c.agents.get_mut(AGENT).unwrap().mcp_bundles.clear(),
            3 => {
                c.agents.insert("second".into(), c.agents[AGENT].clone());
            }
            4 => profile.allowed_tools.as_mut().unwrap().push("shell".into()),
            5 => profile.excluded_tools = vec!["ledger__hapi_risk".into()],
            6 => profile.auto_approve.push("ledger__hapi_risk".into()),
            7 => profile.mcp_discovered_tool_policy = McpDiscoveredToolPolicy::AutoAdmit,
            8 => job.allowed_tools = Some(vec![]),
            9 => job.uses_memory = true,
            10 => job.session_target = Some("main".into()),
            11 => job.enabled = false,
            12 => profile.always_ask = vec!["ledger__hapi_risk".into()],
            13 => profile.always_ask = vec!["*".into()],
            _ => job.prompt = Some("different".into()),
        }
        assert!(request_catch_up(&c).is_err(), "case {i}");
    }
    update_job(
        &cfg,
        JOB,
        CronJobPatch {
            prompt: Some("edited".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(request_catch_up(&cfg).is_err());
    let db = rusqlite::Connection::open(cfg.data_dir.join("cron/jobs.db")).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name='hyperion_checkpoint'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
}

#[test]
fn newer_hint_survives_an_empty_read_and_stale_pages_cannot_overwrite_progress() {
    let tmp = TempDir::new().unwrap();
    let cfg = fixture(&tmp);
    request_catch_up(&cfg).unwrap();
    let first = checkpoint::pending(&cfg).unwrap().unwrap();
    assert_eq!(first.cursor, START);
    request_catch_up(&cfg).unwrap();
    checkpoint::advance(&cfg, &first, START, false, None).unwrap();
    let second = checkpoint::pending(&cfg).unwrap().unwrap();
    checkpoint::advance(&cfg, &second, "page2", true, None).unwrap();
    let (job, _) = binding(&cfg).unwrap();
    assert!(
        checkpoint::advance(&cfg, &first, "old", false, Some((&job, "stale", None)))
            .unwrap()
            .is_none()
    );
    let next = checkpoint::pending(&cfg).unwrap().unwrap();
    assert_eq!(next.cursor, "page2");
    checkpoint::advance(&cfg, &next, "end", false, None).unwrap();
    assert!(checkpoint::pending(&cfg).unwrap().is_none());
    assert!(list_runs(&cfg, JOB, 10).unwrap().is_empty());
}

#[test]
fn pause_busy_and_crash_do_not_lose_or_replay_an_admitted_event() {
    let tmp = TempDir::new().unwrap();
    let cfg = fixture(&tmp);
    let (job, _) = binding(&cfg).unwrap();
    request_catch_up(&cfg).unwrap();
    let first = checkpoint::pending(&cfg).unwrap().unwrap();
    let admit = || {
        checkpoint::advance(&cfg, &first, "committed", false, Some((&job, "ref1", None))).unwrap()
    };
    pause_job(&cfg, JOB).unwrap();
    assert!(admit().is_none());
    resume_job(&cfg, JOB).unwrap();
    assert!(claim_job(&cfg, JOB, Timestamp::now()).unwrap());
    assert!(admit().is_none());
    assert_eq!(checkpoint::pending(&cfg).unwrap().unwrap().cursor, START);
    clear_stale_locks(&cfg).unwrap();
    assert!(admit().is_some());
    assert!(admit().is_none());
    // Simulate process loss between admission and terminal receipt.
    clear_stale_locks(&cfg).unwrap();
    sync_declarative_jobs(&cfg, &cfg.cron).unwrap();
    request_catch_up(&cfg).unwrap();
    assert!(admit().is_none());
    let runs = list_runs(&cfg, JOB, 10).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].execution_status.as_deref(), Some("unknown"));
    assert_eq!(runs[0].output.as_deref(), Some("ref1"));
    remove_job(&cfg, JOB).unwrap();
    sync_declarative_jobs(&cfg, &cfg.cron).unwrap();
    request_catch_up(&cfg).unwrap();
    let pending = checkpoint::pending(&cfg).unwrap().unwrap();
    assert_eq!(pending.cursor, "committed");
    let (new_job, _) = binding(&cfg).unwrap();
    let claim = checkpoint::advance(
        &cfg,
        &pending,
        "next",
        false,
        Some((&new_job, "ref2", None)),
    )
    .unwrap()
    .unwrap();
    checkpoint::complete(&cfg, &new_job, claim, "ref2", false).unwrap();
    let last = list_runs(&cfg, JOB, 1).unwrap().remove(0);
    assert_eq!(last.execution_status.as_deref(), Some("failed"));
    assert_eq!(last.delivery_status.as_deref(), Some("not_requested"));
    assert_eq!(last.status, "error");
    assert_eq!(get_job(&cfg, JOB).unwrap().next_run, new_job.next_run);
    assert!(claim_job(&cfg, JOB, Timestamp::now()).unwrap());
}

#[test]
fn model_must_resolve_before_the_job_can_consume_events() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = fixture(&tmp);
    cfg.providers
        .models
        .openai
        .get_mut(AGENT)
        .unwrap()
        .base
        .model = None;
    assert!(request_catch_up(&cfg).is_err());
    cfg.cron.get_mut(JOB).unwrap().model = Some("override".into());
    sync_declarative_jobs(&cfg, &cfg.cron).unwrap();
    binding(&cfg).unwrap();
    cfg.providers
        .models
        .openai
        .get_mut(AGENT)
        .unwrap()
        .base
        .model = Some("default".into());
    cfg.cron.get_mut(JOB).unwrap().model = Some(" ".into());
    sync_declarative_jobs(&cfg, &cfg.cron).unwrap();
    assert!(binding(&cfg).is_err());
}

#[tokio::test]
async fn exhausted_action_window_survives_new_hints_and_leaves_work_pending() {
    let tmp = TempDir::new().unwrap();
    let mut cfg = fixture(&tmp);
    cfg.runtime_profiles
        .get_mut(AGENT)
        .unwrap()
        .max_actions_per_hour = 1;
    let identities = TaskIdentity::capture_all(&cfg);
    let mut poll = WakePoll::default();
    // Simulate the previous run_agent_job charge. Reaching the fixture's
    // deliberately unavailable MCP endpoint would fail either tick.
    assert!(poll.budget.record_for_current(1));
    for _ in 0..2 {
        request_catch_up(&cfg).unwrap();
        tick(&cfg, &identities, &mut poll).await.unwrap();
        assert_eq!(checkpoint::pending(&cfg).unwrap().unwrap().cursor, START);
        assert!(list_runs(&cfg, JOB, 10).unwrap().is_empty());
    }
}

mod attention;
