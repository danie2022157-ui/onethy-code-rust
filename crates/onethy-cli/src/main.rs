use anyhow::Result;
use clap::{Parser, Subcommand};
use onethy_core::{summarize_assistant_text, OnethyEngine};
use onethy_protocol::{CreateSessionRequest, PermissionMode, PromptRequest};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    name = "onethy",
    version,
    about = "OnethyCode - Pure Rust AI Engineering Platform (Zero Electron)"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Start the native HTTP + SSE + Web UI server
    Serve {
        #[arg(long, default_value = "127.0.0.1")]
        host: IpAddr,
        #[arg(long, default_value_t = 4096)]
        port: u16,
    },
    /// Run a single prompt headlessly in a workspace
    Run {
        prompt: String,
        #[arg(long)]
        dir: Option<PathBuf>,
        #[arg(long, default_value_t = true)]
        autopilot: bool,
    },
    /// Inspect OnethyCode Rust runtime health and paths
    Doctor,
    /// Manage the Global Memory Bank markdown files
    Memory {
        #[command(subcommand)]
        action: MemoryAction,
    },
    /// Inspect configuration paths and active settings
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
}

#[derive(Subcommand)]
enum MemoryAction {
    List,
    Get { name: String },
    Set { name: String, content: String },
    Rm { name: String },
}

#[derive(Subcommand)]
enum ConfigAction {
    Show,
    Path,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    let engine = OnethyEngine::open_default()?;

    match cli.command {
        None => {
            onethy_tui::run_tui(engine).await?;
        }
        Some(Commands::Serve { host, port }) => {
            let addr = SocketAddr::new(host, port);
            eprintln!("OnethyCode Rust server listening on http://{addr}");
            onethy_server::serve(engine, addr).await?;
        }
        Some(Commands::Run {
            prompt,
            dir,
            autopilot,
        }) => {
            let mode = if autopilot {
                PermissionMode::Autopilot
            } else {
                PermissionMode::Interactive
            };
            let session = engine.create_session(CreateSessionRequest {
                title: None,
                directory: dir.map(|p| p.to_string_lossy().to_string()),
                provider_id: None,
                model: None,
                permission_mode: Some(mode),
            })?;
            let msgs = engine
                .run_prompt(
                    &session.id,
                    PromptRequest {
                        prompt,
                        provider_id: None,
                        model: None,
                        permission_mode: Some(mode),
                    },
                    None,
                )
                .await?;
            for text in summarize_assistant_text(&msgs).into_values() {
                println!("{text}");
            }
        }
        Some(Commands::Doctor) => {
            let cfg = engine.config();
            let report = serde_json::json!({
                "status": "ok",
                "runtime": "rust",
                "version": env!("CARGO_PKG_VERSION"),
                "database": engine.store_path().display().to_string(),
                "config": engine.config_path().display().to_string(),
                "memory_dir": engine.memory_dir().display().to_string(),
                "default_provider": cfg.default_provider,
                "default_model": cfg.default_model,
                "permission_mode": cfg.permission_mode,
                "tools": engine.tool_definitions().len(),
                "sessions": engine.list_sessions()?.len(),
                "memory_docs": engine.memory_list()?.len(),
            });
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Some(Commands::Memory { action }) => match action {
            MemoryAction::List => {
                println!("{}", serde_json::to_string_pretty(&engine.memory_list()?)?);
            }
            MemoryAction::Get { name } => match engine.memory_read(&name)? {
                Some(doc) => println!("{}", doc.content),
                None => anyhow::bail!("Memory document `{name}` not found"),
            },
            MemoryAction::Set { name, content } => {
                let doc = engine.memory_write(&name, &content)?;
                println!("Saved {} ({} bytes)", doc.name, doc.content.len());
            }
            MemoryAction::Rm { name } => {
                let removed = engine.memory_delete(&name)?;
                println!("{}", if removed { "Removed" } else { "Not found" });
            }
        },
        Some(Commands::Config { action }) => match action {
            ConfigAction::Show => {
                println!("{}", serde_json::to_string_pretty(&engine.config())?);
            }
            ConfigAction::Path => {
                println!("{}", engine.config_path().display());
            }
        },
    }

    Ok(())
}
