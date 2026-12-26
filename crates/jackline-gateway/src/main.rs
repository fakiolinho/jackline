//! `jackline-gateway`: the Jackline kernel as an HTTP gateway in front of
//! model providers. See `docs/spec/gateway.md`.

#![forbid(unsafe_code)]

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use jackline_gateway::journal::Erase;
use jackline_gateway::redact::Redactor;
use jackline_gateway::replay::{Replay, Source};
use jackline_gateway::{anchor, audit, config::Config, evidence, journal::Journal, report, server};

#[derive(Parser)]
#[command(
    name = "jackline-gateway",
    version,
    about = "Budgets, shadow mode and a journal for any agent, in front of the model provider."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the gateway.
    Serve {
        #[arg(long, default_value = "jackline.toml")]
        config: PathBuf,
        /// Detached Ed25519 policy signature file; requires the public key env.
        #[arg(long)]
        policy_signature: Option<PathBuf>,
        /// Environment variable (or *_FILE) with the Ed25519 public key (hex or base64).
        #[arg(long, default_value = "JACKLINE_POLICY_PUBLIC_KEY")]
        policy_public_key_env: String,
    },
    /// What enforcing would have refused, cost per scope, and added latency.
    Report {
        /// The journal file (default: the one in the config).
        #[arg(long)]
        journal: Option<PathBuf>,
        #[arg(long, default_value = "jackline.toml")]
        config: PathBuf,
        /// How far back: 7d, 24h, 30m.
        #[arg(long, default_value = "7d")]
        since: String,
        /// Only this scope and the scopes under it.
        #[arg(long)]
        scope: Option<String>,
        #[arg(long)]
        json: bool,
        /// Only what the guardrails stopped: refused spend, blocked tool calls, redactions.
        #[arg(long)]
        saves: bool,
        /// A rich timeline for one run: model calls, tool calls, approvals,
        /// latency and things that deserve attention.
        #[arg(long)]
        run: Option<String>,
    },
    /// Evidence for an auditor: post-quantum key exchange on agent egress.
    Evidence {
        #[command(subcommand)]
        command: EvidenceCommand,
    },
    /// Reconstruct a run's conversation from stored full request/response payloads.
    Trace {
        /// The journal file (default: the one in the config).
        #[arg(long)]
        journal: Option<PathBuf>,
        #[arg(long, default_value = "jackline.toml")]
        config: PathBuf,
        /// The run to reconstruct.
        #[arg(long)]
        run: String,
        #[arg(long)]
        json: bool,
    },
    /// A short note on a scope's limits and policy, for the model's system prompt.
    Describe {
        #[arg(long, default_value = "jackline.toml")]
        config: PathBuf,
        /// The scope the agent works as, like agents/task:1.
        #[arg(long, default_value = "default")]
        scope: String,
        /// The policy to describe (default: the one a request on this scope gets).
        #[arg(long)]
        policy: Option<String>,
    },
    /// External journal run-head anchors.
    Anchor {
        #[command(subcommand)]
        command: AnchorCommand,
    },
    /// Audit evidence: policy versions and admin actions in a time window.
    Audit {
        #[command(subcommand)]
        command: AuditCommand,
    },
    /// Policy version, recorded history and drift check for a config.
    Policy {
        #[command(subcommand)]
        command: PolicyCommand,
    },
    /// Check the journal's hash chains and its log of erasures.
    Verify {
        #[arg(long)]
        journal: Option<PathBuf>,
        #[arg(long, default_value = "jackline.toml")]
        config: PathBuf,
    },
    /// Move an old gateway journal (`jackline-gateway-2`) to the shared
    /// Jackline run journal format in a new file.
    Migrate {
        /// The old journal file to read.
        #[arg(long)]
        journal: PathBuf,
        /// The new journal file to create; it must not exist yet.
        #[arg(long)]
        out: PathBuf,
    },
    /// Delete stored prompts and outputs for a scope (and the scopes under it)
    /// or a run. The erasure is recorded; the hash chains stay verifiable.
    Erase {
        #[arg(long, default_value = "jackline.toml")]
        config: PathBuf,
        #[arg(long, conflicts_with = "run", required_unless_present = "run")]
        scope: Option<String>,
        #[arg(long)]
        run: Option<String>,
        /// Also delete the calls themselves (their whole runs), not only payloads.
        #[arg(long)]
        entries: bool,
    },
    /// Write a run's recorded calls as JSON lines, for `replay --fixtures`.
    Export {
        #[arg(long)]
        journal: Option<PathBuf>,
        #[arg(long, default_value = "jackline.toml")]
        config: PathBuf,
        #[arg(long)]
        run: String,
    },
    /// Serve recorded responses for offline tests (from a journal recorded in
    /// full payload mode, or from exported fixtures).
    Replay {
        #[arg(long, conflicts_with = "fixtures")]
        journal: Option<PathBuf>,
        /// A directory of `.jsonl` files from `export`.
        #[arg(long)]
        fixtures: Option<PathBuf>,
        /// Used for its journal path and redaction rules, if it exists.
        #[arg(long, default_value = "jackline.toml")]
        config: PathBuf,
        #[arg(long, default_value = "127.0.0.1:8090")]
        listen: std::net::SocketAddr,
    },
    /// Apply the retention rules now (the gateway also does this every hour).
    Prune {
        #[arg(long, default_value = "jackline.toml")]
        config: PathBuf,
    },
    /// Set, clear or inspect a journal legal hold (retention pauses while held).
    Hold {
        #[command(subcommand)]
        command: HoldCommand,
        #[arg(long, global = true, default_value = "jackline.toml")]
        config: PathBuf,
        #[arg(long, global = true)]
        journal: Option<PathBuf>,
    },
    /// Review and decide tool-call approvals held by the gateway.
    Approvals {
        #[command(subcommand)]
        command: ApprovalsCommand,
        /// The running gateway's base URL.
        #[arg(long, global = true, default_value = "http://127.0.0.1:8080")]
        url: String,
        /// Environment variable holding the admin key.
        #[arg(long, global = true, default_value = "JACKLINE_ADMIN_KEY")]
        admin_key_env: String,
    },
    /// Emergency kill switch: freeze the gateway or suspend one agent key.
    Kill {
        #[command(subcommand)]
        command: KillCommand,
        /// The running gateway's base URL.
        #[arg(long, global = true, default_value = "http://127.0.0.1:8080")]
        url: String,
        /// Environment variable holding the admin key.
        #[arg(long, global = true, default_value = "JACKLINE_ADMIN_KEY")]
        admin_key_env: String,
    },
    /// Mint or revoke short-lived scoped gateway keys (task credentials).
    Keys {
        #[command(subcommand)]
        command: KeysCommand,
        /// The running gateway's base URL.
        #[arg(long, global = true, default_value = "http://127.0.0.1:8080")]
        url: String,
        /// Environment variable holding the admin key.
        #[arg(long, global = true, default_value = "JACKLINE_ADMIN_KEY")]
        admin_key_env: String,
    },
}

#[derive(Subcommand)]
enum AnchorCommand {
    /// Export a signed manifest of every run head for off-host storage.
    Export {
        #[arg(long)]
        journal: Option<PathBuf>,
        #[arg(long, default_value = "jackline.toml")]
        config: PathBuf,
        /// Environment variable (or *_FILE) with the HMAC anchor key.
        #[arg(long, default_value = "JACKLINE_ANCHOR_KEY")]
        key_env: String,
        /// Write the anchor JSON to this file (default: stdout).
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Verify a journal against a stored anchor, detecting deleted/rewritten runs.
    Verify {
        #[arg(long)]
        journal: Option<PathBuf>,
        #[arg(long, default_value = "jackline.toml")]
        config: PathBuf,
        #[arg(long)]
        anchor: PathBuf,
        #[arg(long, default_value = "JACKLINE_ANCHOR_KEY")]
        key_env: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum HoldCommand {
    /// Place a legal hold on the journal; retention pruning is suspended.
    Set {
        #[arg(long)]
        reason: String,
        #[arg(long, default_value = "local")]
        by: String,
        #[arg(long)]
        json: bool,
    },
    /// Clear the journal legal hold.
    Clear {
        #[arg(long, default_value = "local")]
        by: String,
        #[arg(long)]
        json: bool,
    },
    /// Print the current legal hold.
    Status {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum AuditCommand {
    /// Export policy versions and admin audit actions in a window, with
    /// journal verification. Exits 1 if the journal fails verification.
    Export {
        #[arg(long)]
        journal: Option<PathBuf>,
        #[arg(long, default_value = "jackline.toml")]
        config: PathBuf,
        /// Start of the window: 2026-11-01, 2026-11-01T09:30:00Z or epoch milliseconds.
        #[arg(long)]
        from: String,
        /// End of the window, not included.
        #[arg(long)]
        to: String,
        /// JSON instead of text.
        #[arg(long)]
        json: bool,
        /// One JSON event per line for SIEM ingestion.
        #[arg(long, conflicts_with = "json")]
        jsonl: bool,
    },
}

#[derive(Subcommand)]
enum PolicyCommand {
    /// Promote a verified signed config as the store's current bundle.
    Promote {
        #[arg(long, default_value = "jackline.toml")]
        config: PathBuf,
        #[arg(long)]
        signature: PathBuf,
        #[arg(long)]
        store: PathBuf,
        /// Environment variable (or *_FILE) with the public key (hex or base64).
        #[arg(long, default_value = "JACKLINE_POLICY_PUBLIC_KEY")]
        public_key_env: String,
        #[arg(long, default_value = "local")]
        by: String,
        /// Optional recorded journal to simulate the candidate against before promoting.
        #[arg(long)]
        journal: Option<PathBuf>,
        /// With --journal, refuse promotion when more recorded calls would newly be refused.
        #[arg(long, default_value_t = 0)]
        max_new_refusals: u64,
        #[arg(long)]
        json: bool,
    },
    /// Roll back the store to the previous (or named) verified bundle.
    Rollback {
        #[arg(long)]
        store: PathBuf,
        /// Policy version to restore (default: previous distinct version).
        #[arg(long)]
        to: Option<String>,
        #[arg(long, default_value = "JACKLINE_POLICY_PUBLIC_KEY")]
        public_key_env: String,
        #[arg(long, default_value = "local")]
        by: String,
        #[arg(long)]
        json: bool,
    },
    /// List bundles and promotion/rollback history in a store.
    List {
        #[arg(long)]
        store: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Generate an Ed25519 key pair for signing policy bundles.
    Keygen {
        #[arg(long)]
        json: bool,
    },
    /// Sign a config file, writing the detached signature JSON.
    Sign {
        #[arg(long, default_value = "jackline.toml")]
        config: PathBuf,
        /// Environment variable (or *_FILE) with the private key (hex or base64).
        #[arg(long, default_value = "JACKLINE_POLICY_SIGNING_KEY")]
        key_env: String,
        /// Signature output file (default: stdout).
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Verify a detached policy signature with the public key.
    Verify {
        #[arg(long, default_value = "jackline.toml")]
        config: PathBuf,
        #[arg(long)]
        signature: PathBuf,
        /// Environment variable (or *_FILE) with the public key (hex or base64).
        #[arg(long, default_value = "JACKLINE_POLICY_PUBLIC_KEY")]
        public_key_env: String,
    },
    /// Compare the safety-relevant policy fields of two configs.
    Diff {
        #[arg(long)]
        from: PathBuf,
        #[arg(long)]
        to: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Print the semantic policy version of a config file.
    Version {
        #[arg(long, default_value = "jackline.toml")]
        config: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// List policy versions recorded in a journal, newest first.
    History {
        #[arg(long, default_value = "jackline.toml")]
        config: PathBuf,
        #[arg(long)]
        journal: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Check that a config matches the journal's latest recorded policy
    /// version; exits 1 on drift.
    Check {
        #[arg(long, default_value = "jackline.toml")]
        config: PathBuf,
        #[arg(long)]
        journal: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Simulate a candidate policy over recorded gateway tool calls without
    /// forwarding anything.
    Simulate {
        #[arg(long, default_value = "jackline.toml")]
        config: PathBuf,
        #[arg(long)]
        journal: Option<PathBuf>,
        /// Start of the window: 2026-11-01, 2026-11-01T09:30:00Z or epoch milliseconds.
        #[arg(long)]
        from: Option<String>,
        /// End of the window, not included (default: now).
        #[arg(long)]
        to: Option<String>,
        /// Only calls in this scope (including nested scopes).
        #[arg(long)]
        scope: Option<String>,
        /// Exit 1 when the candidate would newly refuse a previously allowed call.
        #[arg(long)]
        fail_on_new_refusals: bool,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum KeysCommand {
    /// Issue a short-lived key bound to an optional scope/run.
    Issue {
        #[arg(long)]
        scope: Option<String>,
        #[arg(long)]
        run: Option<String>,
        #[arg(long, default_value_t = 3600)]
        ttl_seconds: u64,
    },
    /// Revoke an issued key immediately.
    Revoke { key_id: String },
}

#[derive(Subcommand)]
enum ApprovalsCommand {
    /// List pending and recent approval requests.
    List,
    /// Show one approval with votes, escalations and audit entries.
    Show { id: String },
    /// Approve one exact pending call by its request id.
    Approve {
        id: String,
        #[arg(long)]
        by: Option<String>,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Deny one exact pending call by its request id.
    Deny {
        id: String,
        #[arg(long)]
        by: Option<String>,
        #[arg(long)]
        reason: Option<String>,
    },
}

#[derive(Subcommand)]
enum KillCommand {
    /// Freeze every model call and proxy connection immediately.
    Freeze {
        #[arg(long)]
        reason: Option<String>,
    },
    /// Lift the gateway freeze.
    Unfreeze,
    /// Suspend one agent key immediately.
    #[command(alias = "revoke")]
    Suspend {
        key_id: String,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Resume a suspended key.
    Resume { key_id: String },
    /// Show the freeze, suspensions and configured key ids.
    Status,
}

fn admin_call(
    url: &str,
    admin_key_env: &str,
    method: reqwest::Method,
    path: &str,
    body: Option<serde_json::Value>,
) -> Result<()> {
    let key = jackline_gateway::secrets::required(admin_key_env)?;
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async move {
        let client = reqwest::Client::new();
        let mut req = client
            .request(method, format!("{}{}", url.trim_end_matches('/'), path))
            .bearer_auth(key.trim());
        if let Some(body) = body {
            req = req
                .header("content-type", "application/json")
                .body(body.to_string());
        }
        let resp = req.send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            anyhow::bail!("admin API returned {status}: {text}");
        }
        match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(v) => println!("{}", serde_json::to_string_pretty(&v)?),
            Err(_) => print!("{text}"),
        }
        anyhow::Ok(())
    })
}

#[derive(Subcommand)]
enum EvidenceCommand {
    /// The calls in a window with their key exchange, row hashes and run heads,
    /// the chains' verification, and a summary against NIST IR 8547, the EU
    /// PQC roadmap and CNSA 2.0. Exits 1 if verification finds a problem.
    Export {
        #[arg(long)]
        journal: Option<PathBuf>,
        #[arg(long, default_value = "jackline.toml")]
        config: PathBuf,
        /// Start of the window: 2026-11-01, 2026-11-01T09:30:00Z or epoch milliseconds.
        #[arg(long)]
        from: String,
        /// End of the window, not included.
        #[arg(long)]
        to: String,
        /// Only this scope and the scopes under it.
        #[arg(long)]
        scope: Option<String>,
        /// JSON instead of Markdown.
        #[arg(long)]
        json: bool,
    },
}

fn journal_path(journal: Option<PathBuf>, config: &std::path::Path) -> Result<PathBuf> {
    match journal {
        Some(j) => Ok(j),
        None => Ok(Config::load(config)?.journal),
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Serve {
            config,
            policy_signature,
            policy_public_key_env,
        } => {
            if let Some(signature_path) = policy_signature {
                let public_key = jackline_gateway::secrets::required(&policy_public_key_env)
                    .context("a policy signature was supplied, but its public key isn't set")?;
                let config_text = std::fs::read_to_string(&config)
                    .with_context(|| format!("can't read {}", config.display()))?;
                let signature_text = std::fs::read_to_string(&signature_path)
                    .with_context(|| format!("can't read {}", signature_path.display()))?;
                let version = jackline_gateway::policy_bundle::verify_policy(
                    &config_text,
                    &signature_text,
                    &public_key,
                )
                .with_context(|| {
                    format!(
                        "policy signature check failed for {} ({})",
                        config.display(),
                        signature_path.display()
                    )
                })?;
                eprintln!("policy signature verified: {version}");
            }
            tracing_subscriber::fmt()
                .with_env_filter(
                    tracing_subscriber::EnvFilter::try_from_default_env()
                        .unwrap_or_else(|_| "info".into()),
                )
                .json()
                .init();
            let config = Config::load(&config)?;
            let listen = config.listen;
            let mode = config.mode;
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(async move {
                let app = server::App::new(config).await?;
                server::spawn_retention(app.clone());
                let proxy = tokio::spawn(jackline_gateway::proxy::serve(app.clone()));
                let listener = tokio::net::TcpListener::bind(listen).await?;
                tracing::info!(%listen, mode = mode.as_str(), "jackline gateway listening");
                axum::serve(listener, server::router(app))
                    .with_graceful_shutdown(async {
                        let _ = tokio::signal::ctrl_c().await;
                    })
                    .await?;
                proxy.abort();
                anyhow::Ok(())
            })
        }
        Command::Report {
            journal,
            config,
            since,
            scope,
            json,
            saves,
            run,
        } => {
            let path = journal_path(journal, &config)?;
            let j = Journal::open_read_only(&path)?;
            if let Some(run_id) = run {
                let rows = j.rows_since(0)?;
                let approvals = j.approvals_for_run(&run_id)?;
                let r = report::build_run(&rows, &approvals, &run_id);
                if json {
                    println!("{}", serde_json::to_string_pretty(&r)?);
                } else {
                    print!("{}", report::render_run(&r));
                }
                return Ok(());
            }
            let from = server::now_ms().saturating_sub(report::parse_since(&since)?);
            let rows = j.rows_since(from)?;
            let r = report::build(&rows, scope.as_deref(), &since);
            match (json, saves) {
                (true, true) => println!("{}", serde_json::to_string_pretty(&r["saves"])?),
                (true, false) => println!("{}", serde_json::to_string_pretty(&r)?),
                (false, true) => print!("{}", report::render_saves(&r)),
                (false, false) => print!("{}", report::render_text(&r)),
            }
            Ok(())
        }
        Command::Trace {
            journal,
            config,
            run,
            json,
        } => {
            let path = journal_path(journal, &config)?;
            let j = Journal::open_read_only(&path)?;
            let t = jackline_gateway::trace::build(&j, &run)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&t)?);
            } else {
                print!("{}", jackline_gateway::trace::render(&t));
            }
            Ok(())
        }
        Command::Evidence {
            command:
                EvidenceCommand::Export {
                    journal,
                    config,
                    from,
                    to,
                    scope,
                    json,
                },
        } => {
            let window = evidence::Window {
                from_ms: evidence::parse_time(&from)?,
                to_ms: evidence::parse_time(&to)?,
                scope,
            };
            let path = journal_path(journal, &config)?;
            let j = Journal::open_read_only(&path)?;
            let e = evidence::build(&j, &window, server::now_ms())?;
            if json {
                println!("{}", serde_json::to_string_pretty(&e)?);
            } else {
                print!("{}", evidence::render_markdown(&e));
            }
            if e["verification"]["intact"].as_bool() != Some(true) {
                eprintln!("the journal failed verification for runs in this slice; see the Verification section");
                std::process::exit(1);
            }
            Ok(())
        }
        Command::Erase {
            config,
            scope,
            run,
            entries,
        } => {
            let config = Config::load(&config)?;
            let journal = Journal::open(&config.journal)?;
            let filter = match (scope, run) {
                (Some(s), _) => Erase::Scope(s),
                (None, Some(r)) => Erase::Run(r),
                (None, None) => unreachable!("clap requires one"),
            };
            let (payloads, calls) = journal.erase(&filter, entries, server::now_ms())?;
            println!("erased {payloads} payloads and {calls} calls");
            Ok(())
        }
        Command::Export {
            journal,
            config,
            run,
        } => {
            let path = journal_path(journal, &config)?;
            let calls = Journal::open_read_only(&path)?.recorded_run(&run)?;
            if calls.is_empty() {
                anyhow::bail!("no recorded calls for run {run}");
            }
            for c in calls {
                println!("{}", serde_json::to_string(&c)?);
            }
            Ok(())
        }
        Command::Replay {
            journal,
            fixtures,
            config,
            listen,
        } => {
            let loaded = config.exists().then(|| Config::load(&config)).transpose()?;
            let redaction = loaded
                .as_ref()
                .map(|c| c.redaction.clone())
                .unwrap_or_default();
            let source = match (fixtures, journal) {
                (Some(dir), _) => Source::fixtures(&dir)?,
                (None, Some(j)) => Source::Journal(Journal::open_read_only(&j)?),
                (None, None) => match &loaded {
                    Some(c) => Source::Journal(Journal::open_read_only(&c.journal)?),
                    None => anyhow::bail!("give --journal or --fixtures"),
                },
            };
            let replay = Replay::new(source, Redactor::new(&redaction)?);
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::bind(listen).await?;
                eprintln!("jackline replay listening on {listen}");
                axum::serve(listener, jackline_gateway::replay::router(replay))
                    .with_graceful_shutdown(async {
                        let _ = tokio::signal::ctrl_c().await;
                    })
                    .await?;
                anyhow::Ok(())
            })
        }
        Command::Prune { config } => {
            let config = Config::load(&config)?;
            let journal = Journal::open(&config.journal)?;
            if journal.legal_hold()?.is_some() {
                println!("legal hold active: retention pruning skipped");
                return Ok(());
            }
            let (payloads, calls) = journal.prune(server::now_ms(), |scope| {
                let s = jackline_gateway::scope::Scope::parse(scope)
                    .unwrap_or_else(|_| jackline_gateway::scope::Scope::default_scope());
                config.payload_policy(&s)
            })?;
            println!("pruned {payloads} payloads and {calls} calls");
            Ok(())
        }
        Command::Hold {
            command,
            config,
            journal,
        } => {
            let path = journal_path(journal, &config)?;
            let journal = Journal::open(&path)?;
            let now = server::now_ms();
            match command {
                HoldCommand::Set { reason, by, json } => {
                    let reason = reason.trim();
                    if reason.is_empty() || reason.len() > 512 {
                        anyhow::bail!("legal hold reason must be 1-512 characters");
                    }
                    let by = by.trim();
                    if by.is_empty() || by.len() > 256 {
                        anyhow::bail!("legal hold actor must be 1-256 characters");
                    }
                    let hold = journal.set_legal_hold(reason, by, now)?;
                    journal.record_admin_audit(
                        now,
                        by,
                        "admin",
                        "hold.set",
                        Some("journal"),
                        Some(reason),
                    )?;
                    if json {
                        println!("{}", serde_json::to_string_pretty(&hold)?);
                    } else {
                        println!("legal hold active: {reason} (by {by})");
                    }
                }
                HoldCommand::Clear { by, json } => {
                    let cleared = journal.clear_legal_hold()?;
                    let by = by.trim();
                    if by.is_empty() || by.len() > 256 {
                        anyhow::bail!("legal hold actor must be 1-256 characters");
                    }
                    journal.record_admin_audit(
                        now,
                        by,
                        "admin",
                        "hold.clear",
                        Some("journal"),
                        None,
                    )?;
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({
                                "cleared": cleared, "legal_hold": null
                            }))?
                        );
                    } else if cleared {
                        println!("legal hold cleared by {by}");
                    } else {
                        println!("no legal hold was active");
                    }
                }
                HoldCommand::Status { json } => {
                    let hold = journal.legal_hold()?;
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({
                                "legal_hold": hold
                            }))?
                        );
                    } else if let Some(h) = hold {
                        println!(
                            "legal hold active: {} (by {}, at_ms {})",
                            h["reason"].as_str().unwrap_or("?"),
                            h["by"].as_str().unwrap_or("?"),
                            h["at_ms"].as_u64().unwrap_or(0)
                        );
                    } else {
                        println!("no legal hold");
                    }
                }
            }
            Ok(())
        }
        Command::Approvals {
            command,
            url,
            admin_key_env,
        } => {
            let (method, path, body) = match command {
                ApprovalsCommand::List => (
                    reqwest::Method::GET,
                    "/jackline/v1/admin/approvals".to_string(),
                    None,
                ),
                ApprovalsCommand::Show { id } => (
                    reqwest::Method::GET,
                    format!("/jackline/v1/admin/approvals/{id}"),
                    None,
                ),
                ApprovalsCommand::Approve { id, by, reason } => (
                    reqwest::Method::POST,
                    format!("/jackline/v1/admin/approvals/{id}/approve"),
                    Some(serde_json::json!({"by": by, "reason": reason})),
                ),
                ApprovalsCommand::Deny { id, by, reason } => (
                    reqwest::Method::POST,
                    format!("/jackline/v1/admin/approvals/{id}/deny"),
                    Some(serde_json::json!({"by": by, "reason": reason})),
                ),
            };
            admin_call(&url, &admin_key_env, method, &path, body)
        }
        Command::Kill {
            command,
            url,
            admin_key_env,
        } => {
            let (method, path, body) = match command {
                KillCommand::Freeze { reason } => (
                    reqwest::Method::POST,
                    "/jackline/v1/admin/freeze".to_string(),
                    Some(match reason {
                        Some(reason) => serde_json::json!({"reason": reason}),
                        None => serde_json::json!({}),
                    }),
                ),
                KillCommand::Unfreeze => (
                    reqwest::Method::POST,
                    "/jackline/v1/admin/unfreeze".to_string(),
                    None,
                ),
                KillCommand::Suspend { key_id, reason } => (
                    reqwest::Method::POST,
                    format!("/jackline/v1/admin/keys/{key_id}/suspend"),
                    Some(match reason {
                        Some(reason) => serde_json::json!({"reason": reason}),
                        None => serde_json::json!({}),
                    }),
                ),
                KillCommand::Resume { key_id } => (
                    reqwest::Method::POST,
                    format!("/jackline/v1/admin/keys/{key_id}/resume"),
                    None,
                ),
                KillCommand::Status => (
                    reqwest::Method::GET,
                    "/jackline/v1/admin/status".to_string(),
                    None,
                ),
            };
            admin_call(&url, &admin_key_env, method, &path, body)
        }
        Command::Keys {
            command,
            url,
            admin_key_env,
        } => {
            let (method, path, body) = match command {
                KeysCommand::Issue {
                    scope,
                    run,
                    ttl_seconds,
                } => (
                    reqwest::Method::POST,
                    "/jackline/v1/admin/keys/issue".to_string(),
                    Some(serde_json::json!({
                        "scope": scope,
                        "run": run,
                        "ttl_seconds": ttl_seconds
                    })),
                ),
                KeysCommand::Revoke { key_id } => (
                    reqwest::Method::POST,
                    format!("/jackline/v1/admin/keys/{key_id}/revoke"),
                    None,
                ),
            };
            admin_call(&url, &admin_key_env, method, &path, body)
        }
        Command::Migrate { journal, out } => {
            let s = jackline_gateway::journal::migrate_legacy(&journal, &out)?;
            println!(
                "migrated {} calls in {} runs, {} payloads, {} erasures and {} approvals to {}",
                s.calls,
                s.runs,
                s.payloads,
                s.erasures,
                s.approvals,
                out.display()
            );
            Ok(())
        }
        Command::Describe {
            config,
            scope,
            policy,
        } => {
            let config = Config::load(&config)?;
            let scope = jackline_gateway::scope::Scope::parse(&scope)?;
            println!(
                "{}",
                jackline_gateway::describe::describe(&config, &scope, policy.as_deref())?
            );
            Ok(())
        }
        Command::Anchor { command } => match command {
            AnchorCommand::Export {
                journal,
                config,
                key_env,
                out,
            } => {
                let path = journal_path(journal, &config)?;
                let j = Journal::open_read_only(&path)?;
                let secret = jackline_gateway::secrets::required(&key_env)?;
                let doc = anchor::export(&j, &secret, server::now_ms())?;
                let rendered = format!("{}\n", serde_json::to_string_pretty(&doc)?);
                if let Some(out) = out {
                    std::fs::write(&out, rendered)
                        .with_context(|| format!("can't write {}", out.display()))?;
                    eprintln!(
                        "wrote anchor for {} runs to {}",
                        doc["runs"].as_array().map(|a| a.len()).unwrap_or(0),
                        out.display()
                    );
                } else {
                    print!("{rendered}");
                }
                Ok(())
            }
            AnchorCommand::Verify {
                journal,
                config,
                anchor: anchor_path,
                key_env,
                json,
            } => {
                let path = journal_path(journal, &config)?;
                let j = Journal::open_read_only(&path)?;
                let secret = jackline_gateway::secrets::required(&key_env)?;
                let text = std::fs::read_to_string(&anchor_path)
                    .with_context(|| format!("can't read {}", anchor_path.display()))?;
                let report = anchor::verify(&j, &text, &secret, server::now_ms())?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&report)?);
                } else {
                    print!("{}", anchor::render_verify_text(&report));
                }
                if report["ok"].as_bool() != Some(true) {
                    std::process::exit(1);
                }
                Ok(())
            }
        },
        Command::Audit {
            command:
                AuditCommand::Export {
                    journal,
                    config,
                    from,
                    to,
                    json,
                    jsonl,
                },
        } => {
            let window = audit::Window {
                from_ms: evidence::parse_time(&from)?,
                to_ms: evidence::parse_time(&to)?,
            };
            let path = journal_path(journal, &config)?;
            let j = Journal::open_read_only(&path)?;
            let e = audit::build(&j, &window, server::now_ms())?;
            if jsonl {
                print!("{}", audit::render_jsonl(&e));
            } else if json {
                println!("{}", serde_json::to_string_pretty(&e)?);
            } else {
                print!("{}", audit::render_text(&e));
            }
            if e["journal"]["intact"].as_bool() != Some(true) {
                eprintln!("the journal failed verification; see the journal section");
                std::process::exit(1);
            }
            Ok(())
        }
        Command::Policy { command } => match command {
            PolicyCommand::Promote {
                config,
                signature,
                store,
                public_key_env,
                by,
                journal,
                max_new_refusals,
                json,
            } => {
                let config_text = std::fs::read_to_string(&config)
                    .with_context(|| format!("can't read {}", config.display()))?;
                let signature_text = std::fs::read_to_string(&signature)
                    .with_context(|| format!("can't read {}", signature.display()))?;
                let public = jackline_gateway::secrets::required(&public_key_env)?;
                let now = server::now_ms();
                let mut simulation = None;
                if let Some(journal_path) = journal {
                    let candidate = Config::parse(&config_text)?;
                    let j = Journal::open_read_only(&journal_path)?;
                    let report = jackline_gateway::policy_simulate::simulate(
                        &j,
                        &candidate,
                        &jackline_gateway::policy_simulate::Window {
                            from_ms: 0,
                            to_ms: now.saturating_add(1),
                            scope: None,
                        },
                        now,
                    )?;
                    let newly_blocked = report["summary"]["newly_blocked"].as_u64().unwrap_or(0);
                    if newly_blocked > max_new_refusals {
                        anyhow::bail!(
                            "promotion refused: candidate would newly refuse {newly_blocked} recorded call(s) (limit {max_new_refusals})"
                        );
                    }
                    simulation = Some(serde_json::json!({
                        "journal": journal_path.display().to_string(),
                        "calls_evaluated": report["summary"]["calls_evaluated"],
                        "newly_blocked": newly_blocked,
                        "newly_requiring_approval": report["summary"]["newly_requiring_approval"],
                        "max_new_refusals": max_new_refusals,
                    }));
                }
                let mut out = jackline_gateway::policy_store::promote(
                    &store,
                    &config_text,
                    &signature_text,
                    &public,
                    &by,
                    now,
                )?;
                if let Some(sim) = simulation {
                    out["simulation"] = sim;
                }
                if json {
                    println!("{}", serde_json::to_string_pretty(&out)?);
                } else {
                    println!(
                        "promoted {} (previous {}) in {}",
                        out["policy_version"].as_str().unwrap_or("?"),
                        out["previous_version"].as_str().unwrap_or("none"),
                        store.display()
                    );
                    if let Some(sim) = out.get("simulation") {
                        println!(
                            "simulation: {} calls, {} newly refused (limit {})",
                            sim["calls_evaluated"], sim["newly_blocked"], sim["max_new_refusals"]
                        );
                    }
                }
                Ok(())
            }
            PolicyCommand::Rollback {
                store,
                to,
                public_key_env,
                by,
                json,
            } => {
                let public = jackline_gateway::secrets::required(&public_key_env)?;
                let out = jackline_gateway::policy_store::rollback(
                    &store,
                    to.as_deref(),
                    &public,
                    &by,
                    server::now_ms(),
                )?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&out)?);
                } else {
                    println!(
                        "rolled back {} -> {} in {}",
                        out["previous_version"].as_str().unwrap_or("none"),
                        out["policy_version"].as_str().unwrap_or("?"),
                        store.display()
                    );
                }
                Ok(())
            }
            PolicyCommand::List { store, json } => {
                let out = jackline_gateway::policy_store::list(&store)?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&out)?);
                } else {
                    print!("{}", jackline_gateway::policy_store::render_list_text(&out));
                }
                Ok(())
            }
            PolicyCommand::Diff { from, to, json } => {
                let from_text = std::fs::read_to_string(&from)
                    .with_context(|| format!("can't read {}", from.display()))?;
                let to_text = std::fs::read_to_string(&to)
                    .with_context(|| format!("can't read {}", to.display()))?;
                let d = jackline_gateway::policy_diff::diff(&from_text, &to_text)?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&d)?);
                } else {
                    print!("{}", jackline_gateway::policy_diff::render_text(&d));
                }
                Ok(())
            }
            PolicyCommand::Keygen { json } => {
                let (private, public) = jackline_gateway::policy_bundle::generate_keypair()?;
                if json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "algorithm": "ed25519",
                            "private_key": private,
                            "public_key": public
                        }))?
                    );
                } else {
                    println!("algorithm: ed25519");
                    println!("private_key: {private}");
                    println!("public_key: {public}");
                }
                Ok(())
            }
            PolicyCommand::Sign {
                config,
                key_env,
                out,
            } => {
                let text = std::fs::read_to_string(&config)
                    .with_context(|| format!("can't read {}", config.display()))?;
                let private = jackline_gateway::secrets::required(&key_env)?;
                let signature = jackline_gateway::policy_bundle::sign_policy(&text, &private)?;
                let rendered = format!("{}\n", serde_json::to_string_pretty(&signature)?);
                if let Some(path) = out {
                    std::fs::write(&path, rendered)
                        .with_context(|| format!("can't write {}", path.display()))?;
                    eprintln!(
                        "signed {} -> {} (policy {})",
                        config.display(),
                        path.display(),
                        signature["policy_version"].as_str().unwrap_or("?")
                    );
                } else {
                    print!("{rendered}");
                }
                Ok(())
            }
            PolicyCommand::Verify {
                config,
                signature,
                public_key_env,
            } => {
                let text = std::fs::read_to_string(&config)
                    .with_context(|| format!("can't read {}", config.display()))?;
                let signature_text = std::fs::read_to_string(&signature)
                    .with_context(|| format!("can't read {}", signature.display()))?;
                let public = jackline_gateway::secrets::required(&public_key_env)?;
                let version = jackline_gateway::policy_bundle::verify_policy(
                    &text,
                    &signature_text,
                    &public,
                )?;
                println!("ok: policy signature verified for {version}");
                Ok(())
            }
            PolicyCommand::Version { config, json } => {
                let path = config.display().to_string();
                let config = Config::load(&config)?;
                if json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "policy_version": config.policy_version,
                            "config": path
                        }))?
                    );
                } else {
                    println!("{}", config.policy_version);
                }
                Ok(())
            }
            PolicyCommand::History {
                config,
                journal,
                json,
            } => {
                let path = journal_path(journal, &config)?;
                let rows = Journal::open_read_only(&path)?.policy_history(100)?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&rows)?);
                } else if rows.is_empty() {
                    println!("No policy versions recorded.");
                } else {
                    for row in rows {
                        println!("{} {}", row.recorded_ms, row.version);
                    }
                }
                Ok(())
            }
            PolicyCommand::Check {
                config,
                journal,
                json,
            } => {
                let config_path = config;
                let config = Config::load(&config_path)?;
                let path = journal_path(journal, &config_path)?;
                let latest = Journal::open_read_only(&path)?.latest_policy_version()?;
                let matches = latest.as_deref() == Some(config.policy_version.as_str());
                if json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "policy_version": config.policy_version,
                            "journal_version": latest,
                            "matches": matches
                        }))?
                    );
                } else if matches {
                    println!(
                        "ok: config matches journal policy {}",
                        config.policy_version
                    );
                } else {
                    eprintln!(
                        "drift: config policy {} != journal policy {}",
                        config.policy_version,
                        latest.as_deref().unwrap_or("none")
                    );
                }
                if !matches {
                    std::process::exit(1);
                }
                Ok(())
            }
            PolicyCommand::Simulate {
                config,
                journal,
                from,
                to,
                scope,
                fail_on_new_refusals,
                json,
            } => {
                let candidate = Config::load(&config)?;
                let path = match journal {
                    Some(path) => path,
                    None => candidate.journal.clone(),
                };
                let now = jackline_gateway::server::now_ms();
                let from_ms = match from {
                    Some(t) => jackline_gateway::evidence::parse_time(&t)?,
                    None => 0,
                };
                let to_ms = match to {
                    Some(t) => jackline_gateway::evidence::parse_time(&t)?,
                    None => now.saturating_add(1),
                };
                let journal = Journal::open_read_only(&path)?;
                let out = jackline_gateway::policy_simulate::simulate(
                    &journal,
                    &candidate,
                    &jackline_gateway::policy_simulate::Window {
                        from_ms,
                        to_ms,
                        scope,
                    },
                    now,
                )?;
                if json {
                    println!("{}", serde_json::to_string_pretty(&out)?);
                } else {
                    print!("{}", jackline_gateway::policy_simulate::render_text(&out));
                }
                let newly_blocked = out["summary"]["newly_blocked"].as_u64().unwrap_or(0);
                if fail_on_new_refusals && newly_blocked > 0 {
                    std::process::exit(1);
                }
                Ok(())
            }
        },
        Command::Verify { journal, config } => {
            let path = journal_path(journal, &config)?;
            let problems = Journal::open_read_only(&path)?.verify()?;
            let journal = Journal::open_read_only(&path)?;
            let erasures = journal.erasures()?;
            if !erasures.is_empty() {
                let payloads: u64 = erasures.iter().map(|e| e.payloads).sum();
                let calls: u64 = erasures.iter().map(|e| e.calls).sum();
                println!(
                    "{} erasures removed {payloads} payloads and {calls} calls (recorded, not tampering)",
                    erasures.len()
                );
            }
            if problems.is_empty() {
                println!("ok: every run's chain and the erasure log are intact");
                Ok(())
            } else {
                for p in &problems {
                    eprintln!("{p}");
                }
                std::process::exit(1);
            }
        }
    }
}
