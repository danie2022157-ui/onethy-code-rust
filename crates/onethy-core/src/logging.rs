use chrono::Local;
use regex::Regex;
use std::collections::VecDeque;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};
use tokio::sync::broadcast;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

const MAX_IN_MEMORY_LOGS: usize = 5_000;
const HYDRATE_LAST_LINES: usize = 500;
const MAX_LOG_FILE_BYTES: u64 = 10 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct LogRecord {
    pub source: String,
    pub level: String,
    pub line: String,
}

pub struct LogHub {
    file_path: PathBuf,
    default_source: RwLock<String>,
    records: RwLock<VecDeque<LogRecord>>,
    tx: broadcast::Sender<String>,
}

static GLOBAL_HUB: OnceLock<Arc<LogHub>> = OnceLock::new();

pub fn default_data_dir() -> PathBuf {
    if let Ok(env_dir) = std::env::var("ONETHY_DATA_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("onethycode")
}

pub fn default_log_file_path() -> PathBuf {
    default_data_dir().join("logs").join("onethy.log")
}

pub fn hub() -> Arc<LogHub> {
    Arc::clone(GLOBAL_HUB.get_or_init(|| Arc::new(LogHub::new(default_log_file_path(), "server"))))
}

pub fn init_logging(default_source: &str) {
    let log_hub = hub();
    if let Ok(mut src) = log_hub.default_source.write() {
        *src = default_source.to_string();
    }

    let filter = if std::env::var("RUST_LOG")
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
    {
        EnvFilter::from_default_env()
    } else if std::env::var("ONETHY_DEBUG")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        EnvFilter::new(
            "onethy_cli=debug,onethy_server=debug,onethy_core=debug,onethy_providers=debug,onethy_tools=debug,onethy_storage=debug,onethy_browser=debug,onethy_tui=debug,tower_http=debug,warn",
        )
    } else {
        EnvFilter::new(
            "onethy_cli=info,onethy_server=info,onethy_core=info,onethy_providers=info,onethy_tools=info,onethy_storage=info,onethy_browser=info,onethy_tui=info,warn",
        )
    };

    if default_source == "tui" {
        let _ = tracing_subscriber::registry()
            .with(filter)
            .with(LogHubLayer)
            .try_init();
        return;
    }

    let fmt_layer = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_ansi(true)
        .with_target(true)
        .compact();

    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(fmt_layer)
        .with(LogHubLayer)
        .try_init();
}

pub fn redact_secrets(input: &str) -> String {
    static PATTERNS: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| {
        vec![
            (Regex::new(r"sk-[A-Za-z0-9_-]{12,}").expect("sk regex"), "[REDACTED]"),
            (Regex::new(r"AIza[A-Za-z0-9_-]{20,}").expect("aiza regex"), "[REDACTED]"),
            (Regex::new(r"gh[po]_[A-Za-z0-9]{16,}").expect("gh regex"), "[REDACTED]"),
            (
                Regex::new(r"(?i)Bearer\s+[A-Za-z0-9._\-]{16,}").expect("bearer regex"),
                "Bearer [REDACTED]",
            ),
            (
                Regex::new(r#"(?i)(api[_-]?key|token|secret|password)\s*([=:])\s*["']?[^\s"',;]{8,}"#)
                    .expect("kv regex"),
                "$1$2[REDACTED]",
            ),
        ]
    });

    let mut out = input.to_string();
    for (re, rep) in patterns {
        out = re.replace_all(&out, *rep).into_owned();
    }
    out
}

impl LogHub {
    pub fn new(file_path: PathBuf, default_source: &str) -> Self {
        if let Some(parent) = file_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let (tx, _) = broadcast::channel(512);
        let mut records = VecDeque::new();
        for raw in read_tail_lines(&file_path, HYDRATE_LAST_LINES) {
            let (source, level) = parse_line_meta(&raw, default_source);
            records.push_back(LogRecord {
                source,
                level,
                line: raw,
            });
        }
        Self {
            file_path,
            default_source: RwLock::new(default_source.to_string()),
            records: RwLock::new(records),
            tx,
        }
    }

    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    pub fn record(&self, source: &str, level: &str, category: &str, message: &str) {
        let lvl = level.to_ascii_uppercase();
        let safe_msg = redact_secrets(message.trim());
        let ts = Local::now().format("%Y-%m-%dT%H:%M:%S%.3f%:z");
        let line = format!("{ts} level={lvl:<5} source={source:<7} [{category}] {safe_msg}");

        if let Ok(mut guard) = self.records.write() {
            guard.push_back(LogRecord {
                source: source.to_string(),
                level: lvl,
                line: line.clone(),
            });
            while guard.len() > MAX_IN_MEMORY_LOGS {
                guard.pop_front();
            }
        }

        let _ = self.tx.send(line.clone());
        self.append_to_disk(&line);
    }

    fn append_to_disk(&self, line: &str) {
        if let Some(parent) = self.file_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(meta) = fs::metadata(&self.file_path) {
            if meta.len() >= MAX_LOG_FILE_BYTES {
                let rotated = self.file_path.with_extension("log.1");
                let _ = fs::rename(&self.file_path, rotated);
            }
        }
        if let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.file_path)
        {
            let _ = writeln!(file, "{line}");
        }
    }

    pub fn read(
        &self,
        source: Option<&str>,
        level: Option<&str>,
        search: Option<&str>,
        lines: usize,
    ) -> (String, Vec<String>) {
        let max_lines = lines.clamp(1, MAX_IN_MEMORY_LOGS);
        let src_filter = source
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
            .map(str::to_ascii_lowercase);
        let lvl_rank = level
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
            .map(level_to_rank);
        let needle = search
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        let matched: Vec<String> = self
            .records
            .read()
            .expect("log records read lock")
            .iter()
            .filter(|rec| {
                if let Some(ref sf) = src_filter {
                    if !matches_source(&rec.source, sf) {
                        return false;
                    }
                }
                if let Some(max_rank) = lvl_rank {
                    if level_to_rank(&rec.level) > max_rank {
                        return false;
                    }
                }
                if let Some(ref q) = needle {
                    if !rec.line.to_ascii_lowercase().contains(q) {
                        return false;
                    }
                }
                true
            })
            .map(|r| r.line.clone())
            .collect();

        let skip = matched.len().saturating_sub(max_lines);
        (
            self.file_path.to_string_lossy().to_string(),
            matched.into_iter().skip(skip).collect(),
        )
    }

    pub fn export_bundle(&self) -> Result<String, String> {
        let dir = self
            .file_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| default_data_dir().join("logs"));
        fs::create_dir_all(&dir).map_err(|e| format!("failed to create logs dir: {e}"))?;
        let stamp = Local::now().format("%Y%m%d-%H%M%S");
        let out_path = dir.join(format!("onethy-debug-{stamp}.log"));
        let lines: Vec<String> = self
            .records
            .read()
            .expect("log records read lock")
            .iter()
            .map(|r| r.line.clone())
            .collect();

        let mut content = format!(
            "# OnethyCode Rust Diagnostic Bundle\n# version={} os={} pid={} data_dir={} lines={}\n# generated={}\n\n",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::process::id(),
            default_data_dir().display(),
            lines.len(),
            Local::now().to_rfc3339(),
        );
        for line in lines {
            content.push_str(&line);
            content.push('\n');
        }
        fs::write(&out_path, content).map_err(|e| format!("failed to write debug bundle: {e}"))?;
        Ok(out_path.to_string_lossy().to_string())
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.records.write() {
            guard.clear();
        }
        let _ = fs::write(&self.file_path, b"");
    }

    pub fn subscribe(&self) -> broadcast::Receiver<String> {
        self.tx.subscribe()
    }
}

pub fn read_file_logs(
    path: &Path,
    source: Option<&str>,
    level: Option<&str>,
    search: Option<&str>,
    lines: usize,
) -> Vec<String> {
    let all = read_tail_lines(path, MAX_IN_MEMORY_LOGS);
    let src_filter = source
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
        .map(str::to_ascii_lowercase);
    let lvl_rank = level
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
        .map(level_to_rank);
    let needle = search
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    let matched: Vec<String> = all
        .into_iter()
        .filter(|line| {
            let (rec_src, rec_lvl) = parse_line_meta(line, "server");
            if let Some(ref sf) = src_filter {
                if !matches_source(&rec_src, sf) {
                    return false;
                }
            }
            if let Some(max_rank) = lvl_rank {
                if level_to_rank(&rec_lvl) > max_rank {
                    return false;
                }
            }
            if let Some(ref q) = needle {
                if !line.to_ascii_lowercase().contains(q) {
                    return false;
                }
            }
            true
        })
        .collect();

    let skip = matched.len().saturating_sub(lines.max(1));
    matched.into_iter().skip(skip).collect()
}

fn read_tail_lines(path: &Path, max_lines: usize) -> Vec<String> {
    let Ok(file) = fs::File::open(path) else {
        return Vec::new();
    };
    let reader = BufReader::new(file);
    let mut ring = VecDeque::with_capacity(max_lines.min(512));
    for line in reader.lines().map_while(Result::ok) {
        if line.trim().is_empty() {
            continue;
        }
        ring.push_back(line);
        while ring.len() > max_lines {
            ring.pop_front();
        }
    }
    ring.into_iter().collect()
}

fn parse_line_meta(line: &str, fallback_source: &str) -> (String, String) {
    let level = if line.contains("level=ERROR") {
        "ERROR"
    } else if line.contains("level=WARN") {
        "WARN"
    } else if line.contains("level=DEBUG") {
        "DEBUG"
    } else if line.contains("level=TRACE") {
        "TRACE"
    } else {
        "INFO"
    };
    let source = line
        .split("source=")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or(fallback_source)
        .to_ascii_lowercase();
    (source, level.to_string())
}

fn level_to_rank(level: &str) -> u8 {
    match level.to_ascii_uppercase().as_str() {
        "ERROR" => 0,
        "WARN" | "WARNING" => 1,
        "INFO" => 2,
        "DEBUG" => 3,
        "TRACE" => 4,
        _ => 2,
    }
}

fn matches_source(record_source: &str, filter: &str) -> bool {
    if record_source.eq_ignore_ascii_case(filter) {
        return true;
    }
    if filter == "server" {
        return matches!(
            record_source,
            "server" | "core" | "providers" | "tools" | "storage" | "browser"
        );
    }
    false
}

struct MessageVisitor {
    message: Option<String>,
    fields: Vec<String>,
}

impl MessageVisitor {
    fn new() -> Self {
        Self {
            message: None,
            fields: Vec::new(),
        }
    }

    fn finish(self) -> String {
        match (self.message, self.fields.is_empty()) {
            (Some(msg), true) => msg,
            (Some(msg), false) => format!("{msg} {}", self.fields.join(" ")),
            (None, false) => self.fields.join(" "),
            (None, true) => String::new(),
        }
    }
}

impl Visit for MessageVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            self.message = Some(format!("{value:?}"));
        } else {
            self.fields.push(format!("{}={value:?}", field.name()));
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = Some(value.to_string());
        } else {
            self.fields.push(format!("{}={value}", field.name()));
        }
    }
}

struct LogHubLayer;

impl<S: Subscriber> Layer<S> for LogHubLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        let target = meta.target();
        let log_hub = hub();
        let source = if target.starts_with("onethy_cli") {
            "cli"
        } else if target.starts_with("onethy_tui") {
            "tui"
        } else if target.starts_with("onethy_desktop") {
            "desktop"
        } else if target.starts_with("onethy_") || target.starts_with("tower_http") {
            "server"
        } else {
            return;
        };

        let level = match *meta.level() {
            Level::ERROR => "ERROR",
            Level::WARN => "WARN",
            Level::INFO => "INFO",
            Level::DEBUG => "DEBUG",
            Level::TRACE => "TRACE",
        };

        let mut visitor = MessageVisitor::new();
        event.record(&mut visitor);
        let raw_msg = visitor.finish();

        let (category, body) = if let Some(stripped) = raw_msg.strip_prefix('[') {
            if let Some((cat, rest)) = stripped.split_once(']') {
                (cat.trim().to_string(), rest.trim().to_string())
            } else {
                (infer_category(target), raw_msg)
            }
        } else {
            (infer_category(target), raw_msg)
        };

        log_hub.record(source, level, &category, &body);
    }
}

fn infer_category(target: &str) -> String {
    if target.contains("git") {
        "git"
    } else if target.contains("pty") {
        "pty"
    } else if target.contains("shell") {
        "shell"
    } else if target.contains("scheduler") {
        "scheduler"
    } else if target.contains("oauth") {
        "oauth"
    } else if target.contains("browser") {
        "browser"
    } else if target.contains("providers") {
        "llm"
    } else if target.contains("tools") {
        "tool"
    } else if target.contains("storage") {
        "storage"
    } else if target.contains("server") {
        "http"
    } else if target.contains("cli") {
        "cli"
    } else if target.contains("tui") {
        "tui"
    } else {
        "core"
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_secrets_and_filters_by_source_level_and_search() {
        let dir = std::env::temp_dir().join(format!("onethy-log-test-{}", uuid::Uuid::new_v4()));
        let file = dir.join("onethy.log");
        let h = LogHub::new(file.clone(), "server");

        h.record("server", "INFO", "http", "GET /api/info -> 200 (1.2ms)");
        h.record(
            "server",
            "ERROR",
            "llm",
            "failed with key sk-1234567890abcdef123456 and Bearer eyJhbGciOiJIUzI1NiJ9.abcdef",
        );
        h.record("cli", "DEBUG", "cli", "doctor check token=my_super_secret_token_99");
        h.record("core", "WARN", "mcp", "server disconnected");

        let (_, all_lines) = h.read(Some("all"), Some("all"), None, 50);
        assert_eq!(all_lines.len(), 4);
        assert!(!all_lines[1].contains("sk-1234567890abcdef123456"));
        assert!(!all_lines[1].contains("eyJhbGciOiJIUzI1NiJ9"));
        assert!(all_lines[1].contains("[REDACTED]"));
        assert!(!all_lines[2].contains("my_super_secret_token_99"));

        let (_, err_lines) = h.read(Some("server"), Some("ERROR"), None, 50);
        assert_eq!(err_lines.len(), 1);
        assert!(err_lines[0].contains("[llm]"));

        let (_, server_warns) = h.read(Some("server"), Some("WARN"), None, 50);
        assert_eq!(server_warns.len(), 2);

        let (_, search_lines) = h.read(Some("all"), Some("all"), Some("disconnected"), 50);
        assert_eq!(search_lines.len(), 1);

        let bundle = h.export_bundle().unwrap();
        assert!(Path::new(&bundle).is_file());
        let bundle_txt = fs::read_to_string(&bundle).unwrap();
        assert!(bundle_txt.contains("OnethyCode Rust Diagnostic Bundle"));

        h.clear();
        assert!(h.read(None, None, None, 10).1.is_empty());
        let _ = fs::remove_dir_all(dir);
    }
}
