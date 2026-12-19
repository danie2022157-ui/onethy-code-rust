use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub async fn format_file_if_supported(path: &Path) {
    if !path.is_file() {
        return;
    }
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase);
    let path_str = path.to_string_lossy().to_string();

    let candidates: Vec<(&str, Vec<String>)> = match ext.as_deref() {
        Some("rs") => vec![("rustfmt", vec!["--edition".into(), "2021".into(), path_str])],
        Some("ts") | Some("tsx") | Some("js") | Some("jsx") | Some("json") => vec![
            ("biome", vec!["format".into(), "--write".into(), path_str.clone()]),
            ("prettier", vec!["--write".into(), path_str]),
        ],
        Some("py") => vec![("ruff", vec!["format".into(), path_str])],
        _ => return,
    };

    for (bin, args) in candidates {
        let mut cmd = Command::new(bin);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let Ok(mut child) = cmd.spawn() else {
            continue;
        };
        let res = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
        match res {
            Ok(Ok(status)) if status.success() => {
                tracing::debug!("[formatter] Formatted {} with {}", path.display(), bin);
                return;
            }
            Err(_) => {
                let _ = child.kill().await;
                tracing::debug!("[formatter] Timed out {} on {}", bin, path.display());
                return;
            }
            _ => continue,
        }
    }
}
