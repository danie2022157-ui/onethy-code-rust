use anyhow::Result;
use clap::{Parser, Subcommand};
use onethy_core::{summarize_assistant_text, OnethyEngine};
use onethy_protocol::{CreateSessionRequest, EffortLevel, PermissionMode, PromptRequest};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::Command;

#[derive(Parser)]
#[command(
    name = "onethy",
    version,
    about = "OnethyCode - AI Engineering Platform"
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
    /// Launch the chromeless OnethyCode Desktop window backed by the local server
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
    /// Check for, download, and apply OnethyCode updates from GitHub Releases
    Update {
        /// Only check if a newer version is available without downloading or applying
        #[arg(long)]
        check: bool,
        /// Do not relaunch OnethyCode Desktop after applying the update
        #[arg(long)]
        no_restart: bool,
    },
    /// Inspect OnethyCode runtime health and paths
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
    /// Inspect or provision the OnethyCode native browser engine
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
    /// Manage the elected background OnethyCode service daemon (service.json)
    Service {
        #[command(subcommand)]
        action: ServiceAction,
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
    /// Print browser runtime & provisioning status
    Status,
    /// Download and verify the CEF runtime into OnethyCode's cache from manifest
    Install {
        #[arg(long)]
        manifest_url: Option<String>,
    },
    /// Import a local CEF engine directory into OnethyCode's own independent cache
    ImportLocal {
        #[arg(long)]
        source: PathBuf,
        #[arg(long, default_value = "158.0.7")]
        version: String,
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
enum ServiceAction {
    /// Inspect the currently elected background service
    Status,
    /// Start the background service daemon if not already running
    Start {
        #[arg(long, default_value = "127.0.0.1")]
        host: IpAddr,
        #[arg(long, default_value_t = 4096)]
        port: u16,
    },
    /// Stop the elected background service
    Stop,
    /// Restart the elected background service
    Restart {
        #[arg(long, default_value = "127.0.0.1")]
        host: IpAddr,
        #[arg(long, default_value_t = 4096)]
        port: u16,
    },
    /// Print the URL of the elected background service
    Url,
}

#[derive(Subcommand)]
enum ConfigAction {
    Show,
    Path,
}

/// Find an installed Chromium-based browser to host the desktop app window
/// (`--app=` mode). This is only a window host; the agent's browser is the
/// built-in native WebView controlled by the `browser_*` tools.
fn discover_chromium_executable() -> Option<PathBuf> {
    let names: &[&str] = if cfg!(windows) {
        &["msedge.exe", "chrome.exe", "brave.exe"]
    } else if cfg!(target_os = "macos") {
        &["Microsoft Edge", "Google Chrome", "Brave Browser"]
    } else {
        &["microsoft-edge", "google-chrome", "chromium", "chromium-browser", "brave-browser"]
    };
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    let fixed: &[&str] = if cfg!(windows) {
        &[
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        ]
    } else if cfg!(target_os = "macos") {
        &[
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
        ]
    } else {
        &["/usr/bin/microsoft-edge", "/usr/bin/google-chrome", "/usr/bin/chromium"]
    };
    fixed.iter().map(PathBuf::from).find(|p| p.is_file())
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    if let Some(Commands::Service { action }) = cli.command {
        return handle_service_command(action).await;
    }

    if let Some(Commands::Update { check, no_restart }) = cli.command {
        let info = onethy_core::v2_engine::check_github_updates_v2().await;
        let current = info["current"].as_str().unwrap_or(env!("CARGO_PKG_VERSION"));
        let latest = info["latest"].as_str().unwrap_or(current);
        let available = info["updateAvailable"].as_bool().unwrap_or(false);
        println!("OnethyCode current: v{current} | latest: v{latest}");
        if !available {
            println!("OnethyCode is already up to date.");
            return Ok(());
        }
        if let Some(url) = info["url"].as_str() {
            println!("Release: {url}");
        }
        if check {
            println!("Update available: v{current} -> v{latest}. Run `onethy update` to install.");
            return Ok(());
        }
        println!("Downloading update v{latest}...");
        let dl = onethy_core::v2_engine::download_github_update_v2()
            .await
            .map_err(|e| anyhow::anyhow!(e))?;
        let verified = dl["verifiedSha256"].as_bool().unwrap_or(false);
        println!(
            "Downloaded {} bytes (SHA-256 verified: {}). Applying update...",
            dl["bytes"].as_u64().unwrap_or(0),
            if verified { "yes" } else { "not provided" }
        );
        let res = onethy_core::v2_engine::apply_github_update_v2(!no_restart)
            .await
            .map_err(|e| anyhow::anyhow!(e))?;
        println!(
            "Update scheduled for {} (restart: {}).",
            res["installDir"].as_str().unwrap_or("install dir"),
            !no_restart
        );
        return Ok(());
    }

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
            tracing::info!("[boot] Connecting OnethyCode TUI to live server {live_url}");
            let remote = onethy_tui::client::RemoteClient::connect(live_url);
            onethy_tui::run_tui_with_backend(onethy_tui::client::TuiBackend::Remote(remote)).await?;
            return Ok(());
        }
        let engine = OnethyEngine::open_default()?;
        tracing::info!("[boot] Starting OnethyCode TUI (local) v{}", env!("CARGO_PKG_VERSION"));
        onethy_tui::run_tui(engine).await?;
        return Ok(());
    }

    let engine = OnethyEngine::open_default()?;

    match cli.command {
        None => unreachable!(),
        Some(Commands::Serve { host, port }) => {
            let addr = SocketAddr::new(host, port);
            let url = format!("http://{addr}");
            std::env::set_var("ONETHY_CODEMODE_URL", &url);
            let _ = onethy_core::daemon::write_service_record(&host.to_string(), port);
            tracing::info!(
                "[boot] OnethyCode server v{} pid={} db={} config={} tools={} agents={} log_file={}",
                env!("CARGO_PKG_VERSION"),
                std::process::id(),
                engine.store_path().display(),
                engine.config_path().display(),
                engine.tool_definitions().len(),
                engine.agents_v2(None).len(),
                onethy_core::logging::hub().file_path().display(),
            );
            eprintln!(
                "OnethyCode server listening on {url} (logs: {})",
                onethy_core::logging::hub().file_path().display()
            );
            engine.refresh_catalog_background();
            let serve_res = tokio::select! {
                res = onethy_server::serve(engine, addr) => res,
                _ = tokio::signal::ctrl_c() => {
                    tracing::info!("[shutdown] Ctrl+C received; releasing elected service record");
                    Ok(addr)
                }
            };
            onethy_core::daemon::clear_service_record_if_owner();
            serve_res?;
        }
        Some(Commands::Desktop { port }) => {
            tracing::info!(
                "[boot] OnethyCode Desktop v{} pid={} log_file={}",
                env!("CARGO_PKG_VERSION"),
                std::process::id(),
                onethy_core::logging::hub().file_path().display(),
            );
            let force_browser = std::env::var("ONETHY_DESKTOP_SHELL")
                .map(|v| v.eq_ignore_ascii_case("browser") || v.eq_ignore_ascii_case("chrome"))
                .unwrap_or(false);
            if !force_browser {
                let mut native_candidates: Vec<std::path::PathBuf> = Vec::new();
                if std::env::var_os("ONETHY_DEV_MODE").is_some() {
                    native_candidates.push(std::path::PathBuf::from(
                        r"C:\Users\Public\onethy-target-dev\debug\onethy-desktop.exe",
                    ));
                }
                if let Ok(exe) = std::env::current_exe() {
                    if let Some(dir) = exe.parent() {
                        native_candidates.push(dir.join("OnethyCode.exe"));
                        native_candidates.push(dir.join("onethy-desktop.exe"));
                    }
                }
                if let Some(local_app) = std::env::var_os("LOCALAPPDATA") {
                    native_candidates.push(
                        std::path::PathBuf::from(local_app)
                            .join("Programs")
                            .join("OnethyCode")
                            .join("OnethyCode.exe"),
                    );
                }
                if let Some(native_exe) = native_candidates.into_iter().find(|p| p.is_file()) {
                    // Release our DB handle before spawning the native Tauri desktop app
                    // so it can open the embedded engine without a redb lock conflict.
                    drop(engine);
                    let mut cmd = Command::new(&native_exe);
                    if port != 0 {
                        cmd.env("ONETHY_DESKTOP_PORT", port.to_string());
                    }
                    eprintln!("Launching native OnethyCode Desktop: {}", native_exe.display());
                    let mut child = cmd.spawn()?;
                    let _ = tokio::task::spawn_blocking(move || child.wait()).await;
                    return Ok(());
                }
            }
            let (bound, server_task) = onethy_server::spawn_background(
                engine,
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            )
            .await?;
            let url = format!("http://{bound}/");
            eprintln!("OnethyCode Desktop running at {url}");

            if let Some(browser_bin) = discover_chromium_executable() {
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
                "browser": engine.browser_status(),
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
                println!("{}", serde_json::to_string_pretty(&engine.browser_status())?);
            }
            BrowserAction::Install { manifest_url } => {
                let exe = engine
                    .browser()
                    .provisioner()
                    .install_from_manifest(manifest_url.as_deref())
                    .await?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "installed": true,
                        "executable": exe.display().to_string(),
                    }))?
                );
            }
            BrowserAction::ImportLocal { source, version } => {
                let exe = engine
                    .browser()
                    .provisioner()
                    .import_local_bundle(&source, &version)?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "imported": true,
                        "version": version,
                        "executable": exe.display().to_string(),
                    }))?
                );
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
                .ok_or_else(|| anyhow::anyhow!("No legacy database found"))?;
            let report = onethy_storage::legacy_import::import_from_sqlite(
                &engine.store,
                &sqlite_path,
            )?;
            let _ = engine.store.put_setting("legacy_sqlite_imported_v1", "1");
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        Some(Commands::Logs { .. })
        | Some(Commands::Service { .. })
        | Some(Commands::Update { .. }) => unreachable!(),
    }

    Ok(())
}

async fn handle_service_command(action: ServiceAction) -> Result<()> {
    match action {
        ServiceAction::Status => {
            let live = onethy_core::daemon::probe_elected_service().await;
            let raw = onethy_core::daemon::read_service_record();
            let report = serde_json::json!({
                "running": live.is_some(),
                "elected": live.or(raw),
                "serviceFile": onethy_core::daemon::service_file_path().display().to_string(),
            });
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        ServiceAction::Url => {
            if let Some(rec) = onethy_core::daemon::probe_elected_service().await {
                println!("{}", rec.url);
            } else {
                anyhow::bail!("Nenhum serviço OnethyCode ativo encontrado.");
            }
        }
        ServiceAction::Stop => {
            stop_elected_service();
            println!("Serviço OnethyCode encerrado.");
        }
        ServiceAction::Start { host, port } => {
            if let Some(rec) = onethy_core::daemon::probe_elected_service().await {
                println!("Serviço OnethyCode já ativo em {} (PID {})", rec.url, rec.pid);
                return Ok(());
            }
            start_detached_service(host, port).await?;
        }
        ServiceAction::Restart { host, port } => {
            stop_elected_service();
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            start_detached_service(host, port).await?;
        }
    }
    Ok(())
}

fn stop_elected_service() {
    if let Some(rec) = onethy_core::daemon::read_service_record() {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let _ = Command::new("taskkill")
                .args(["/PID", &rec.pid.to_string(), "/T", "/F"])
                .creation_flags(0x0800_0000)
                .output();
        }
        #[cfg(not(windows))]
        {
            let _ = Command::new("kill")
                .args(["-TERM", &rec.pid.to_string()])
                .output();
        }
    }
    let _ = std::fs::remove_file(onethy_core::daemon::service_file_path());
}

async fn start_detached_service(host: IpAddr, port: u16) -> Result<()> {
    let exe = std::env::current_exe()?;
    let mut cmd = Command::new(exe);
    cmd.args(["serve", "--host", &host.to_string(), "--port", &port.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let child = cmd.spawn()?;
    for _ in 0..25 {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        if let Some(rec) = onethy_core::daemon::probe_elected_service().await {
            println!("Serviço OnethyCode iniciado em {} (PID {})", rec.url, rec.pid);
            return Ok(());
        }
    }
    println!(
        "Serviço OnethyCode disparado (PID {}); aguardando inicialização em http://{}:{}",
        child.id(),
        host,
        port
    );
    Ok(())
}
