use anyhow::Result;
use clap::{Parser, Subcommand};
use onethy_browser::BrowserManager;
use onethy_core::{summarize_assistant_text, OnethyEngine};
use onethy_protocol::{CreateSessionRequest, EffortLevel, PermissionMode, PromptRequest};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::Command;

#[derive(Parser)]
#[command(
    name = "onethy",
    version,
    about = "OnethyCode - Pure Rust AI Engineering Platform (Zero Electron)"
)]
struct Cli {
    /// Connect TUI to an already running server URL (avoids redb lock)
    #[arg(long, global = true)]
    server: Option<String>,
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
    /// Launch the zero-Electron chromeless OnethyCode Desktop window backed by native Rust server
    Desktop {
        #[arg(long, default_value_t = 0)]
        port: u16,
    },
    /// Run a single prompt headlessly in a workspace
    Run {
        prompt: String,
        #[arg(long)]
        dir: Option<PathBuf>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long, default_value_t = true)]
        autopilot: bool,
    },
    /// Inspect OnethyCode Rust runtime health and paths
    Doctor,
    /// List configured and custom markdown agents
    Agents {
        #[command(subcommand)]
        action: AgentAction,
    },
    /// Discover workspace and global SKILL.md modules
    Skills {
        #[command(subcommand)]
        action: SkillAction,
    },
    /// Inspect native Rust CDP browser integration status
    Browser {
        #[command(subcommand)]
        action: BrowserAction,
    },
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
    /// Import sessions, messages, credentials, projects, and schedules from legacy SQLite DB
    ImportLegacy {
        #[arg(long)]
        path: Option<PathBuf>,
    },
    /// View organized runtime logs (works even while a server holds the DB lock)
    Logs {
        #[arg(long, default_value_t = 120)]
        lines: usize,
        #[arg(long)]
        level: Option<String>,
        #[arg(long)]
        source: Option<String>,
        #[arg(long)]
        search: Option<String>,
        #[arg(short, long)]
        follow: bool,
    },
}

#[derive(Subcommand)]
enum AgentAction {
    List,
}

#[derive(Subcommand)]
enum SkillAction {
    List {
        #[arg(long)]
        dir: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum BrowserAction {
    Status,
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
    let cli = Cli::parse();

    if let Some(Commands::Logs {
        lines,
        level,
        source,
        search,
        follow,
    }) = cli.command
    {
        let log_path = onethy_core::logging::default_log_file_path();
        if !log_path.is_file() {
            println!("No log file yet at {}", log_path.display());
            return Ok(());
        }
        let initial = onethy_core::logging::read_file_logs(
            &log_path,
            source.as_deref(),
            level.as_deref(),
            search.as_deref(),
            lines,
        );
        for line in &initial {
            println!("{line}");
        }
        if !follow {
            return Ok(());
        }
        eprintln!("--- Following {} (Ctrl+C to stop) ---", log_path.display());
        let mut last_len = std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let curr_len = std::fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0);
            if curr_len < last_len {
                last_len = 0;
            }
            if curr_len > last_len {
                use std::io::{BufRead, BufReader, Seek, SeekFrom};
                if let Ok(mut file) = std::fs::File::open(&log_path) {
                    let _ = file.seek(SeekFrom::Start(last_len));
                    let reader = BufReader::new(file);
                    for raw in reader.lines().map_while(Result::ok) {
                        if let Some(ref s) = search {
                            if !raw.to_ascii_lowercase().contains(&s.to_ascii_lowercase()) {
                                continue;
                            }
                        }
                        if let Some(ref l) = level {
                            let lu = l.to_ascii_uppercase();
                            if lu != "ALL" && !raw.contains(&format!("level={lu}")) {
                                continue;
                            }
                        }
                        println!("{raw}");
                    }
                }
                last_len = curr_len;
            }
        }
    }

    let log_source = match &cli.command {
        None => "tui",
        Some(Commands::Serve { .. }) => "server",
        Some(Commands::Desktop { .. }) => "desktop",
        _ => "cli",
    };
    onethy_core::logging::init_logging(log_source);

    if cli.command.is_none() {
        if let Some(live_url) =
            onethy_tui::client::probe_live_server(cli.server.as_deref()).await
        {
            tracing::info!("[boot] Connecting OnethyCode Rust TUI to live server {live_url}");
            let remote = onethy_tui::client::RemoteClient::connect(live_url);
            onethy_tui::run_tui_with_backend(onethy_tui::client::TuiBackend::Remote(remote)).await?;
            return Ok(());
        }
        let engine = OnethyEngine::open_default()?;
        tracing::info!("[boot] Starting OnethyCode Rust TUI (local) v{}", env!("CARGO_PKG_VERSION"));
        onethy_tui::run_tui(engine).await?;
        return Ok(());
    }

    let engine = OnethyEngine::open_default()?;

    match cli.command {
        None => unreachable!(),
        Some(Commands::Serve { host, port }) => {
            let addr = SocketAddr::new(host, port);
            tracing::info!(
                "[boot] OnethyCode Rust server v{} pid={} db={} config={} tools={} agents={} log_file={}",
                env!("CARGO_PKG_VERSION"),
                std::process::id(),
                engine.store_path().display(),
                engine.config_path().display(),
                engine.tool_definitions().len(),
                engine.agents_v2(None).len(),
                onethy_core::logging::hub().file_path().display(),
            );
            eprintln!(
                "OnethyCode Rust server listening on http://{addr} (logs: {})",
                onethy_core::logging::hub().file_path().display()
            );
            engine.refresh_catalog_background();
            onethy_server::serve(engine, addr).await?;
        }
        Some(Commands::Desktop { port }) => {
            tracing::info!(
                "[boot] OnethyCode Rust Desktop v{} pid={} log_file={}",
                env!("CARGO_PKG_VERSION"),
                std::process::id(),
                onethy_core::logging::hub().file_path().display(),
            );
            let (bound, server_task) = onethy_server::spawn_background(
                engine,
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            )
            .await?;
            let url = format!("http://{bound}/");
            eprintln!("OnethyCode Rust Desktop running at {url}");

            if let Some(browser_bin) = BrowserManager::discover_executable() {
                let mut child = Command::new(browser_bin)
                    .arg(format!("--app={url}"))
                    .arg("--window-size=1320,840")
                    .spawn()?;
                let _ = tokio::task::spawn_blocking(move || child.wait()).await;
                server_task.abort();
            } else {
                eprintln!("Edge/Chrome not found automatically; open {url} in your browser.");
                server_task.await?;
            }
        }
        Some(Commands::Run {
            prompt,
            dir,
            agent,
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
                agent_id: agent.clone(),
                effort: Some(EffortLevel::Medium),
            })?;
            let msgs = engine
                .run_prompt(
                    &session.id,
                    PromptRequest {
                        prompt,
                        provider_id: None,
                        model: None,
                        permission_mode: Some(mode),
                        agent_id: agent,
                        effort: None,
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
            let browser = engine.browser().status().await;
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
                "agents": engine.list_agents()?.len(),
                "sessions": engine.list_sessions()?.len(),
                "memory_docs": engine.memory_list()?.len(),
                "browser": browser,
            });
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Some(Commands::Agents { action }) => match action {
            AgentAction::List => {
                println!("{}", serde_json::to_string_pretty(&engine.list_agents()?)?);
            }
        },
        Some(Commands::Skills { action }) => match action {
            SkillAction::List { dir } => {
                let cwd = dir.or_else(|| std::env::current_dir().ok());
                println!(
                    "{}",
                    serde_json::to_string_pretty(&engine.list_skills(cwd.as_deref())?)?
                );
            }
        },
        Some(Commands::Browser { action }) => match action {
            BrowserAction::Status => {
                let status = engine.browser().status().await;
                println!("{}", serde_json::to_string_pretty(&status)?);
            }
        },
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
        Some(Commands::ImportLegacy { path }) => {
            let sqlite_path = path
                .or_else(onethy_storage::legacy_import::default_legacy_db_path)
                .ok_or_else(|| anyhow::anyhow!("No legacy opencode.db found"))?;
            let report = onethy_storage::legacy_import::import_from_sqlite(
                &engine.store,
                &sqlite_path,
            )?;
            let _ = engine.store.put_setting("legacy_sqlite_imported_v1", "1");
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Some(Commands::Logs { .. }) => unreachable!(),
    }

    Ok(())
}
