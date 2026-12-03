//! `jackline-gateway`: the Jackline kernel as an HTTP gateway in front of
//! model providers. See `docs/spec/gateway.md`.

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};

use jackline_gateway::{config::Config, journal::Journal, report, server};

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
    },
    /// Check the journal's hash chains.
    Verify {
        #[arg(long)]
        journal: Option<PathBuf>,
        #[arg(long, default_value = "jackline.toml")]
        config: PathBuf,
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
        Command::Serve { config } => {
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
                let listener = tokio::net::TcpListener::bind(listen).await?;
                tracing::info!(%listen, mode = mode.as_str(), "jackline gateway listening");
                axum::serve(listener, server::router(app))
                    .with_graceful_shutdown(async {
                        let _ = tokio::signal::ctrl_c().await;
                    })
                    .await?;
                anyhow::Ok(())
            })
        }
        Command::Report {
            journal,
            config,
            since,
            scope,
            json,
        } => {
            let path = journal_path(journal, &config)?;
            let j = Journal::open_read_only(&path)?;
            let from = server::now_ms().saturating_sub(report::parse_since(&since)?);
            let rows = j.rows_since(from)?;
            let r = report::build(&rows, scope.as_deref(), &since);
            if json {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                print!("{}", report::render_text(&r));
            }
            Ok(())
        }
        Command::Verify { journal, config } => {
            let path = journal_path(journal, &config)?;
            let problems = Journal::open_read_only(&path)?.verify()?;
            if problems.is_empty() {
                println!("ok: every run's chain is intact");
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
