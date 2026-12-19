use onethy_protocol::v2::{
    FileDiffInfoV2, GitDiffResultV2, GitFileEntryV2, GitSummaryV2, VcsBaseInfoV2, VcsBranchInfoV2,
    VcsInfoV2, VcsStatusEntryV2,
};
use serde_json::{json, Value};
use std::path::Path;
use std::process::Stdio;
use tokio::process::Command;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

async fn git_cmd(cwd: &Path, args: &[&str]) -> Result<(i32, String, String), String> {
    let mut cmd = Command::new("git");
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().await.map_err(|e| e.to_string())?;
    Ok((
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    ))
}

async fn is_git_repo(cwd: &Path) -> bool {
    matches!(
        git_cmd(cwd, &["rev-parse", "--is-inside-work-tree"]).await,
        Ok((0, stdout, _)) if stdout.trim() == "true"
    )
}

pub async fn vcs_info(cwd: &Path) -> VcsInfoV2 {
    if !is_git_repo(cwd).await {
        return VcsInfoV2 {
            provider: None,
            branch: VcsBranchInfoV2 {
                current: None,
                default: None,
            },
        };
    }
    let current = git_cmd(cwd, &["rev-parse", "--abbrev-ref", "HEAD"])
        .await
        .ok()
        .filter(|(c, _, _)| *c == 0)
        .map(|(_, s, _)| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let default_branch = git_cmd(cwd, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])
        .await
        .ok()
        .filter(|(c, _, _)| *c == 0)
        .map(|(_, s, _)| {
            s.trim()
                .strip_prefix("origin/")
                .unwrap_or(s.trim())
                .to_string()
        })
        .or_else(|| current.clone());
    VcsInfoV2 {
        provider: Some("git".to_string()),
        branch: VcsBranchInfoV2 {
            current,
            default: default_branch,
        },
    }
}

pub async fn vcs_base(cwd: &Path) -> Option<VcsBaseInfoV2> {
    let info = vcs_info(cwd).await;
    let name = info.branch.default.or(info.branch.current)?;
    Some(VcsBaseInfoV2 {
        git_ref: name.clone(),
        name,
        source: "default".to_string(),
    })
}

pub async fn vcs_branches(cwd: &Path, search: Option<&str>, limit: usize) -> Vec<String> {
    let Ok((0, stdout, _)) =
        git_cmd(cwd, &["for-each-ref", "--format=%(refname:short)", "refs/heads"]).await
    else {
        return Vec::new();
    };
    let needle = search.unwrap_or_default().to_lowercase();
    stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && (needle.is_empty() || line.to_lowercase().contains(&needle)))
        .take(limit)
        .map(ToString::to_string)
        .collect()
}

pub async fn vcs_status(cwd: &Path) -> Vec<VcsStatusEntryV2> {
    let summary = git_summary(cwd).await;
    let mut entries = Vec::new();
    for item in summary.staged.into_iter().chain(summary.unstaged) {
        let status = match item.code.as_str() {
            "A" | "?" => "added",
            "D" => "deleted",
            _ => "modified",
        };
        entries.push(VcsStatusEntryV2 {
            file: item.path,
            additions: item.additions,
            deletions: item.deletions,
            status: status.to_string(),
        });
    }
    entries
}

pub async fn vcs_diff(cwd: &Path, mode: &str, base: Option<&str>) -> Vec<FileDiffInfoV2> {
    let mut args = vec!["diff", "--patch"];
    if mode == "branch" {
        if let Some(b) = base {
            args.push(b);
        }
    } else if mode == "committed" {
        args.push("HEAD~1..HEAD");
    }
    let Ok((_, patch_all, _)) = git_cmd(cwd, &args).await else {
        return Vec::new();
    };
    split_unified_diff(&patch_all)
}

pub async fn vcs_init(cwd: &Path) -> Result<(), String> {
    let (code, _, stderr) = git_cmd(cwd, &["init"]).await?;
    if code != 0 {
        return Err(stderr);
    }
    Ok(())
}

pub async fn git_summary(cwd: &Path) -> GitSummaryV2 {
    if !is_git_repo(cwd).await {
        return GitSummaryV2::default();
    }

    let root = git_cmd(cwd, &["rev-parse", "--show-toplevel"])
        .await
        .ok()
        .filter(|(c, _, _)| *c == 0)
        .map(|(_, s, _)| s.trim().replace('\\', "/"));

    let mut summary = GitSummaryV2 {
        is_repo: true,
        root,
        merging: cwd.join(".git/MERGE_HEAD").exists(),
        rebasing: cwd.join(".git/rebase-merge").exists() || cwd.join(".git/rebase-apply").exists(),
        ..Default::default()
    };

    if let Ok((0, out, _)) = git_cmd(cwd, &["status", "--porcelain=v2", "--branch"]).await {
        for line in out.lines() {
            if let Some(rest) = line.strip_prefix("# branch.head ") {
                let h = rest.trim();
                if h == "(detached)" {
                    summary.detached = true;
                } else {
                    summary.branch = Some(h.to_string());
                }
            } else if let Some(rest) = line.strip_prefix("# branch.upstream ") {
                summary.upstream = Some(rest.trim().to_string());
            } else if let Some(rest) = line.strip_prefix("# branch.ab ") {
                for part in rest.split_whitespace() {
                    if let Some(a) = part.strip_prefix('+') {
                        summary.ahead = a.parse().unwrap_or(0);
                    } else if let Some(b) = part.strip_prefix('-') {
                        summary.behind = b.parse().unwrap_or(0);
                    }
                }
            } else if let Some(rest) = line.strip_prefix("? ") {
                let p = rest.trim().to_string();
                summary.unstaged.push(GitFileEntryV2 {
                    path: p,
                    original_path: None,
                    index_status: "?".to_string(),
                    worktree_status: "?".to_string(),
                    code: "A".to_string(),
                    staged: false,
                    untracked: true,
                    conflicted: false,
                    additions: 0,
                    deletions: 0,
                });
            } else if let Some(rest) = line.strip_prefix("u ") {
                if let Some(path) = rest.split_whitespace().last() {
                    summary.conflicted.push(GitFileEntryV2 {
                        path: path.to_string(),
                        original_path: None,
                        index_status: "U".to_string(),
                        worktree_status: "U".to_string(),
                        code: "U".to_string(),
                        staged: false,
                        untracked: false,
                        conflicted: true,
                        additions: 0,
                        deletions: 0,
                    });
                }
            } else if line.starts_with("1 ") || line.starts_with("2 ") {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 9 {
                    let xy = parts[1];
                    let x = xy.chars().next().unwrap_or('.');
                    let y = xy.chars().nth(1).unwrap_or('.');
                    let path = parts.last().copied().unwrap_or_default().to_string();
                    if x != '.' {
                        summary.staged.push(GitFileEntryV2 {
                            path: path.clone(),
                            original_path: None,
                            index_status: x.to_string(),
                            worktree_status: y.to_string(),
                            code: x.to_string(),
                            staged: true,
                            untracked: false,
                            conflicted: false,
                            additions: 0,
                            deletions: 0,
                        });
                    }
                    if y != '.' {
                        summary.unstaged.push(GitFileEntryV2 {
                            path,
                            original_path: None,
                            index_status: x.to_string(),
                            worktree_status: y.to_string(),
                            code: y.to_string(),
                            staged: false,
                            untracked: false,
                            conflicted: false,
                            additions: 0,
                            deletions: 0,
                        });
                    }
                }
            }
        }
    }

    if let Ok((0, stashes, _)) = git_cmd(cwd, &["stash", "list"]).await {
        summary.stash_count = stashes.lines().count() as u64;
    }

    summary
}

pub async fn git_diff_file(cwd: &Path, path: &str, staged: bool) -> GitDiffResultV2 {
    let args: Vec<&str> = if staged {
        vec!["diff", "--cached", "--", path]
    } else {
        vec!["diff", "--", path]
    };
    let patch = git_cmd(cwd, &args)
        .await
        .ok()
        .map(|(_, out, _)| out)
        .unwrap_or_default();
    let (additions, deletions) = count_patch_lines(&patch);
    GitDiffResultV2 {
        file: path.to_string(),
        staged,
        binary: patch.contains("Binary files "),
        truncated: false,
        patch,
        additions,
        deletions,
    }
}

pub async fn git_log(cwd: &Path, limit: usize) -> Value {
    let fmt = "%H%x1f%h%x1f%s%x1f%an%x1f%ae%x1f%at";
    let limit_arg = format!("-n{limit}");
    let Ok((0, out, _)) = git_cmd(cwd, &["log", &limit_arg, &format!("--format={fmt}")]).await
    else {
        return json!([]);
    };
    let entries: Vec<Value> = out
        .lines()
        .filter_map(|line| {
            let cols: Vec<&str> = line.split('\x1f').collect();
            if cols.len() < 6 {
                return None;
            }
            Some(json!({
                "hash": cols[0],
                "shortHash": cols[1],
                "subject": cols[2],
                "authorName": cols[3],
                "authorEmail": cols[4],
                "timestamp": cols[5].parse::<i64>().unwrap_or(0) * 1000
            }))
        })
        .collect();
    Value::Array(entries)
}

pub async fn git_branches_detailed(cwd: &Path) -> Value {
    let Ok((0, out, _)) = git_cmd(
        cwd,
        &[
            "for-each-ref",
            "--format=%(HEAD)%x1f%(refname:short)%x1f%(upstream:short)",
            "refs/heads",
        ],
    )
    .await
    else {
        return json!([]);
    };
    let items: Vec<Value> = out
        .lines()
        .filter_map(|line| {
            let cols: Vec<&str> = line.split('\x1f').collect();
            if cols.len() < 2 {
                return None;
            }
            Some(json!({
                "current": cols[0] == "*",
                "name": cols[1],
                "upstream": cols.get(2).filter(|s| !s.is_empty())
            }))
        })
        .collect();
    Value::Array(items)
}

pub async fn git_stashes(cwd: &Path) -> Value {
    let Ok((0, out, _)) = git_cmd(cwd, &["stash", "list", "--format=%gd%x1f%gs"]).await else {
        return json!([]);
    };
    let items: Vec<Value> = out
        .lines()
        .enumerate()
        .filter_map(|(idx, line)| {
            let (ref_name, msg) = line.split_once('\x1f')?;
            Some(json!({ "index": idx, "ref": ref_name, "message": msg }))
        })
        .collect();
    Value::Array(items)
}

pub async fn git_remotes(cwd: &Path) -> Value {
    let Ok((0, out, _)) = git_cmd(cwd, &["remote", "-v"]).await else {
        return json!([]);
    };
    let items: Vec<Value> = out
        .lines()
        .filter_map(|line| {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() < 2 {
                return None;
            }
            Some(json!({ "name": parts[0], "url": parts[1] }))
        })
        .collect();
    Value::Array(items)
}

pub async fn git_run_simple(cwd: &Path, args: &[String]) -> Result<String, String> {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let (code, stdout, stderr) = git_cmd(cwd, &refs).await?;
    if code != 0 {
        return Err(if stderr.trim().is_empty() { stdout } else { stderr });
    }
    Ok(stdout)
}

pub async fn git_commit_detail(cwd: &Path, hash: &str) -> Result<Value, String> {
    let (code, meta_out, stderr) = git_cmd(
        cwd,
        &[
            "show",
            "--no-patch",
            "--format=%H%x1f%h%x1f%P%x1f%an%x1f%ae%x1f%ct%x1f%s%x1f%b%x1f%D",
            hash,
        ],
    )
    .await?;
    if code != 0 {
        return Err(if stderr.trim().is_empty() {
            format!("git show failed for {hash}")
        } else {
            stderr
        });
    }
    let fields: Vec<&str> = meta_out.trim_end_matches(['\r', '\n']).split('\x1f').collect();
    let full_hash = fields.first().copied().unwrap_or(hash);
    let short_hash = fields.get(1).copied().unwrap_or(hash);
    let parents: Vec<&str> = fields
        .get(2)
        .copied()
        .unwrap_or("")
        .split_whitespace()
        .collect();
    let author_name = fields.get(3).copied().unwrap_or("");
    let author_email = fields.get(4).copied().unwrap_or("");
    let date_ms = fields
        .get(5)
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0)
        * 1000;
    let subject = fields.get(6).copied().unwrap_or("");
    let body_raw = fields.get(7).copied().unwrap_or("").trim();
    let refs: Vec<&str> = fields
        .get(8)
        .copied()
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();

    let mut status_map = std::collections::HashMap::<String, String>::new();
    if let Ok((0, ns_out, _)) = git_cmd(cwd, &["show", "--name-status", "--format=", hash]).await {
        for line in ns_out.lines() {
            let mut parts = line.split('\t');
            if let (Some(st), Some(path)) = (parts.next(), parts.next_back()) {
                if !path.trim().is_empty() {
                    status_map.insert(path.trim().to_string(), st.trim().to_string());
                }
            }
        }
    }

    let mut files = Vec::new();
    if let Ok((0, num_out, _)) = git_cmd(cwd, &["show", "--numstat", "--format=", hash]).await {
        for line in num_out.lines() {
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() >= 3 {
                let additions = parts[0].parse::<u64>().unwrap_or(0);
                let deletions = parts[1].parse::<u64>().unwrap_or(0);
                let path = parts[2].trim().to_string();
                let status = status_map
                    .get(&path)
                    .cloned()
                    .unwrap_or_else(|| "M".to_string());
                files.push(json!({
                    "path": path,
                    "status": status,
                    "additions": additions,
                    "deletions": deletions,
                }));
            }
        }
    }

    let raw_patch = git_cmd(cwd, &["show", "--format=", hash])
        .await
        .map(|(_, out, _)| out)
        .unwrap_or_default();
    const MAX_PATCH_BYTES: usize = 200_000;
    let truncated = raw_patch.len() > MAX_PATCH_BYTES;
    let patch = if truncated {
        let mut end = MAX_PATCH_BYTES;
        while end > 0 && !raw_patch.is_char_boundary(end) {
            end -= 1;
        }
        raw_patch[..end].to_string()
    } else {
        raw_patch
    };

    let mut commit = json!({
        "hash": full_hash,
        "shortHash": short_hash,
        "parents": parents,
        "authorName": author_name,
        "authorEmail": author_email,
        "date": date_ms,
        "subject": subject,
        "refs": refs,
    });
    if !body_raw.is_empty() {
        commit["body"] = json!(body_raw);
    }

    Ok(json!({
        "commit": commit,
        "files": files,
        "patch": patch,
        "truncated": truncated,
    }))
}

fn split_unified_diff(raw: &str) -> Vec<FileDiffInfoV2> {
    let mut diffs = Vec::new();
    let mut current_patch = String::new();
    let mut current_file = String::new();

    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if !current_file.is_empty() {
                let (additions, deletions) = count_patch_lines(&current_patch);
                let status = if current_patch.contains("new file mode") {
                    "added"
                } else if current_patch.contains("deleted file mode") {
                    "deleted"
                } else {
                    "modified"
                };
                diffs.push(FileDiffInfoV2 {
                    file: current_file.clone(),
                    patch: std::mem::take(&mut current_patch),
                    additions,
                    deletions,
                    status: status.to_string(),
                    more: None,
                });
            }
            current_file = rest
                .split(" b/")
                .nth(1)
                .unwrap_or(rest)
                .trim()
                .to_string();
        }
        current_patch.push_str(line);
        current_patch.push('\n');
    }

    if !current_file.is_empty() {
        let (additions, deletions) = count_patch_lines(&current_patch);
        let status = if current_patch.contains("new file mode") {
            "added"
        } else if current_patch.contains("deleted file mode") {
            "deleted"
        } else {
            "modified"
        };
        diffs.push(FileDiffInfoV2 {
            file: current_file,
            patch: current_patch,
            additions,
            deletions,
            status: status.to_string(),
            more: None,
        });
    }

    diffs
}

fn count_patch_lines(patch: &str) -> (u64, u64) {
    let mut add = 0u64;
    let mut del = 0u64;
    for line in patch.lines() {
        if line.starts_with('+') && !line.starts_with("+++") {
            add += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            del += 1;
        }
    }
    (add, del)
}
