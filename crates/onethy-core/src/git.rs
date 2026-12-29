use onethy_protocol::v2::{
    FileDiffInfoV2, GitDiffResultV2, GitFileEntryV2, GitSummaryV2, VcsBaseInfoV2, VcsBranchInfoV2,
    VcsInfoV2, VcsStatusEntryV2,
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const MAX_DIFF_BYTES: usize = 200_000;
const MAX_UNTRACKED_BYTES: usize = 256 * 1024;

async fn git_cmd(cwd: &Path, args: &[&str]) -> Result<(i32, String, String), String> {
    let mut cmd = Command::new("git");
    cmd.arg("--no-optional-locks")
        .arg("-c")
        .arg("core.quotepath=false")
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = tokio::time::timeout(std::time::Duration::from_secs(15), cmd.output())
        .await
        .map_err(|_| "git: timeout de 15s".to_string())?
        .map_err(|e| e.to_string())?;
    Ok((
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    ))
}

fn is_home_dir(path: &Path) -> bool {
    let Some(home) = dirs::home_dir() else { return false };
    normalize_dir_key(&path.to_string_lossy())
        .eq_ignore_ascii_case(&normalize_dir_key(&home.to_string_lossy()))
}

pub fn has_git_repo(cwd: &Path) -> bool {
    if !cwd.is_dir() {
        return false;
    }
    for ancestor in cwd.ancestors() {
        if ancestor.join(".git").exists() {
            return true;
        }
        if is_home_dir(ancestor) {
            return false;
        }
    }
    false
}

async fn is_git_repo(cwd: &Path) -> bool {
    if !has_git_repo(cwd) {
        return false;
    }
    matches!(
        git_cmd(cwd, &["rev-parse", "--is-inside-work-tree"]).await,
        Ok((0, stdout, _)) if stdout.trim() == "true"
    )
}

async fn repo_root(cwd: &Path) -> Option<PathBuf> {
    git_cmd(cwd, &["rev-parse", "--show-toplevel"])
        .await
        .ok()
        .filter(|(c, _, _)| *c == 0)
        .map(|(_, s, _)| PathBuf::from(s.trim()))
}

async fn has_head_commit(cwd: &Path) -> bool {
    matches!(
        git_cmd(cwd, &["rev-parse", "--verify", "HEAD"]).await,
        Ok((0, _, _))
    )
}

fn normalize_git_code(ch: char) -> String {
    match ch {
        'M' | 'A' | 'D' | 'R' | 'C' | 'U' | '!' => ch.to_string(),
        '?' => "A".to_string(),
        _ => "M".to_string(),
    }
}

fn truncate_utf8(input: String, max_bytes: usize) -> (String, bool) {
    if input.len() <= max_bytes {
        return (input, false);
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    (input[..end].to_string(), true)
}

fn parse_numstat_z(raw: &str) -> HashMap<String, (u64, u64)> {
    let mut map = HashMap::new();
    let mut tokens = raw.split('\0').peekable();
    while let Some(tok) = tokens.next() {
        if tok.is_empty() {
            continue;
        }
        let mut parts = tok.splitn(3, '\t');
        let Some(add_s) = parts.next() else { continue };
        let Some(del_s) = parts.next() else { continue };
        let Some(path_part) = parts.next() else { continue };
        let add = add_s.parse::<u64>().unwrap_or(0);
        let del = del_s.parse::<u64>().unwrap_or(0);
        let path = if path_part.is_empty() {
            // Rename format under -z: "<add>\t<del>\t\0<old>\0<new>\0"
            let _old = tokens.next();
            tokens.next().unwrap_or_default().to_string()
        } else {
            path_part.to_string()
        };
        if !path.is_empty() {
            map.insert(path, (add, del));
        }
    }
    map
}

fn count_untracked_file_lines(root: &Path, rel_path: &str) -> u64 {
    let full = root.join(rel_path);
    let Ok(meta) = std::fs::metadata(&full) else {
        return 0;
    };
    if !meta.is_file() || meta.len() as usize > MAX_UNTRACKED_BYTES {
        return 0;
    }
    let Ok(bytes) = std::fs::read(&full) else {
        return 0;
    };
    if bytes.contains(&0) {
        return 0;
    }
    let text = String::from_utf8_lossy(&bytes);
    if text.is_empty() {
        0
    } else {
        text.lines().count() as u64
    }
}

fn synthetic_added_patch(rel_path: &str, root: &Path) -> Option<(String, u64, bool, bool)> {
    let full = root.join(rel_path);
    let meta = std::fs::metadata(&full).ok()?;
    if !meta.is_file() {
        return None;
    }
    if meta.len() > 1024 * 1024 {
        // Não lê arquivo gigante inteiro só pra gerar patch truncado.
        let patch = format!(
            "diff --git a/{rel_path} b/{rel_path}\nnew file mode 100644\nBinary files /dev/null and b/{rel_path} differ\n"
        );
        return Some((patch, 0, true, true));
    }
    let bytes = std::fs::read(&full).ok()?;
    if bytes.iter().take(8192).any(|&b| b == 0) {
        let patch = format!(
            "diff --git a/{rel_path} b/{rel_path}\nnew file mode 100644\nBinary files /dev/null and b/{rel_path} differ\n"
        );
        return Some((patch, 0, true, false));
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let count = lines.len() as u64;
    let mut patch = format!(
        "diff --git a/{rel_path} b/{rel_path}\nnew file mode 100644\n--- /dev/null\n+++ b/{rel_path}\n"
    );
    if count > 0 {
        patch.push_str(&format!("@@ -0,0 +1,{count} @@\n"));
        for line in &lines {
            patch.push('+');
            patch.push_str(line);
            patch.push('\n');
        }
    }
    let (patch, truncated) = truncate_utf8(patch, MAX_DIFF_BYTES);
    Some((patch, count, false, truncated))
}

fn git_dir_for(cwd: &Path) -> Option<PathBuf> {
    for ancestor in cwd.ancestors() {
        if is_home_dir(ancestor) && !ancestor.join(".git").exists() {
            return None;
        }
        let dot = ancestor.join(".git");
        if dot.is_dir() {
            return Some(dot);
        }
        if dot.is_file() {
            // Worktree/submodule: arquivo "gitdir: <path>".
            let text = std::fs::read_to_string(&dot).ok()?;
            let raw = text.trim().strip_prefix("gitdir:")?.trim();
            let path = PathBuf::from(raw);
            return Some(if path.is_absolute() { path } else { ancestor.join(path) });
        }
    }
    None
}

/// Chave de cache de diretório normalizada: a UI manda o mesmo workspace
/// como `C:\proj`, `C:/proj/` ou com caixa diferente, e cada grafia era
/// uma entrada própria (miss + processos git de novo). Separador vira `/`,
/// barra final some, prefixo `\\?\` some e no Windows a caixa não importa.
pub fn normalize_dir_key(raw: &str) -> String {
    let mut key = raw.trim().replace('\\', "/");
    if let Some(rest) = key.strip_prefix("//?/") {
        key = rest.to_string();
    }
    while key.len() > 1 && key.ends_with('/') && !key.ends_with(":/") {
        key.pop();
    }
    #[cfg(windows)]
    {
        key = key.to_ascii_lowercase();
    }
    key
}

/// Git dir comum: em worktree/submodule o HEAD mora no gitdir próprio, mas
/// `refs/remotes/origin/HEAD` mora no diretório apontado por `commondir`.
fn common_git_dir(git_dir: &Path) -> PathBuf {
    if let Ok(text) = std::fs::read_to_string(git_dir.join("commondir")) {
        let raw = text.trim();
        if !raw.is_empty() {
            let path = PathBuf::from(raw);
            return if path.is_absolute() { path } else { git_dir.join(path) };
        }
    }
    git_dir.to_path_buf()
}

/// Conteúdo cru de HEAD + origin/HEAD (None = sem .git). É tudo que
/// determina branch atual/default — nenhum mtime entra aqui.
fn vcs_refs(cwd: &Path) -> Option<(String, String)> {
    let git_dir = git_dir_for(cwd)?;
    let head = std::fs::read_to_string(git_dir.join("HEAD")).unwrap_or_default();
    let origin = std::fs::read_to_string(
        common_git_dir(&git_dir).join("refs/remotes/origin/HEAD"),
    )
    .unwrap_or_default();
    Some((head, origin))
}

/// Fingerprint estável do .git: só o CONTEÚDO de HEAD + origin/HEAD.
/// A versão anterior incluía o mtime de `packed-refs`: qualquer
/// fetch/gc/pack-refs (autofetch do editor, painel git) reescreve esse
/// arquivo e invalidava o cache sem a branch mudar — somado ao TTL de
/// 10s, menor que o intervalo de polling da UI, quase toda chamada a
/// /api/vcs era miss com 3 processos git no Windows (0,6-3,5s no log).
/// `git status` de outras ferramentas atualiza o index, que também não
/// entra aqui de propósito. Trocar de branch/commit muda o conteúdo e
/// invalida na hora.
fn vcs_fingerprint(cwd: &Path) -> String {
    match vcs_refs(cwd) {
        Some((head, origin)) => format!("{}|{}", head.trim(), origin.trim()),
        None => "nogit".to_string(),
    }
}

/// Branch atual/default lidas direto dos arquivos de ref, sem processo
/// git: HEAD simbólico = branch, HEAD hash = detached (current None,
/// igual ao `symbolic-ref` falhando + `rev-parse --abbrev-ref` = "HEAD"
/// filtrado), origin/HEAD simbólico = default, ausente = current.
/// None = formato inesperado, quem chama cai pro caminho com git.
fn vcs_info_from_refs(head: &str, origin: &str) -> Option<VcsInfoV2> {
    let head = head.trim();
    if head.is_empty() {
        return None;
    }
    let current = if let Some(target) = head.strip_prefix("ref:") {
        let name = target.trim().strip_prefix("refs/heads/")?;
        if name.is_empty() {
            return None;
        }
        Some(name.to_string())
    } else if (head.len() == 40 || head.len() == 64)
        && head.chars().all(|c| c.is_ascii_hexdigit())
    {
        None
    } else {
        return None;
    };
    let origin = origin.trim();
    let default_branch = if let Some(target) = origin.strip_prefix("ref:") {
        let name = target.trim().strip_prefix("refs/remotes/origin/")?;
        if name.is_empty() {
            return None;
        }
        Some(name.to_string())
    } else {
        // Ausente ou não-simbólico: `symbolic-ref` falharia igual.
        current.clone()
    };
    Some(VcsInfoV2 {
        provider: Some("git".to_string()),
        branch: VcsBranchInfoV2 { current, default: default_branch },
    })
}

/// Caminho comum síncrono (zero processo git). None só quando o formato
/// dos refs pede o fallback com git de verdade.
fn vcs_info_sync(cwd: &Path) -> Option<VcsInfoV2> {
    if !has_git_repo(cwd) {
        return Some(VcsInfoV2 {
            provider: None,
            branch: VcsBranchInfoV2 { current: None, default: None },
        });
    }
    let (head, origin) = vcs_refs(cwd)?;
    vcs_info_from_refs(&head, &origin)
}

type VcsCache = std::sync::Mutex<HashMap<String, (std::time::Instant, String, VcsInfoV2)>>;

fn vcs_cache() -> &'static VcsCache {
    static CACHE: std::sync::OnceLock<VcsCache> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

fn vcs_cache_store(key: String, fingerprint: String, info: VcsInfoV2) {
    if let Ok(mut guard) = vcs_cache().lock() {
        if guard.len() > 64 { guard.clear(); }
        guard.insert(key, (std::time::Instant::now(), fingerprint, info));
    }
}

/// Pré-aquece o cache de /api/vcs na subida do server (síncrono, sem
/// processo git no caminho comum; formato estranho fica pro 1º request).
pub fn prewarm_vcs_info(cwd: &Path) {
    if let Some(info) = vcs_info_sync(cwd) {
        vcs_cache_store(
            normalize_dir_key(&cwd.to_string_lossy()),
            vcs_fingerprint(cwd),
            info,
        );
    }
}

pub async fn vcs_info(cwd: &Path) -> VcsInfoV2 {
    // Cache por diretório normalizado + fingerprint de conteúdo (TTL 60s
    // só de segurança: o fingerprint já invalida em troca de branch, e
    // TTL curto era o que fazia o polling da UI cair sempre em miss).
    // Hit e miss comum = zero processo git; git só no formato estranho.
    let cache_key = normalize_dir_key(&cwd.to_string_lossy());
    let fingerprint = vcs_fingerprint(cwd);
    if let Ok(guard) = vcs_cache().lock() {
        if let Some((ts, fp, info)) = guard.get(&cache_key) {
            if fp == &fingerprint && ts.elapsed() <= std::time::Duration::from_secs(60) {
                return info.clone();
            }
        }
    }
    let info = match vcs_info_sync(cwd) {
        Some(info) => info,
        None => vcs_info_uncached(cwd).await,
    };
    vcs_cache_store(cache_key, fingerprint, info.clone());
    info
}

async fn vcs_info_uncached(cwd: &Path) -> VcsInfoV2 {
    if !has_git_repo(cwd) {
        return VcsInfoV2 {
            provider: None,
            branch: VcsBranchInfoV2 { current: None, default: None },
        };
    }
    // Comandos independentes em paralelo (antes sequenciais).
    let (inside, current_ref, default_ref) = tokio::join!(
        git_cmd(cwd, &["rev-parse", "--is-inside-work-tree"]),
        git_cmd(cwd, &["symbolic-ref", "--short", "HEAD"]),
        git_cmd(cwd, &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"]),
    );
    if !matches!(inside, Ok((0, ref stdout, _)) if stdout.trim() == "true") {
        return VcsInfoV2 {
            provider: None,
            branch: VcsBranchInfoV2 { current: None, default: None },
        };
    }
    let current = current_ref
        .ok()
        .filter(|(c, _, _)| *c == 0)
        .map(|(_, s, _)| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let current = if current.is_some() {
        current
    } else {
        git_cmd(cwd, &["rev-parse", "--abbrev-ref", "HEAD"])
            .await
            .ok()
            .filter(|(c, _, _)| *c == 0)
            .map(|(_, s, _)| s.trim().to_string())
            .filter(|s| !s.is_empty() && s != "HEAD")
    };
    let default_branch = default_ref
        .ok()
        .filter(|(c, _, _)| *c == 0)
        .map(|(_, s, _)| {
            s.trim().strip_prefix("origin/").unwrap_or(s.trim()).to_string()
        })
        .filter(|s| !s.is_empty())
        .or_else(|| current.clone());
    VcsInfoV2 {
        provider: Some("git".to_string()),
        branch: VcsBranchInfoV2 { current, default: default_branch },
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
    if !has_git_repo(cwd) {
        return Vec::new();
    }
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
    if !is_git_repo(cwd).await {
        return Vec::new();
    }
    let mut diffs = Vec::new();
    if mode == "branch" {
        let mut args = vec!["diff", "--patch", "--no-color"];
        if let Some(b) = base.filter(|s| !s.trim().is_empty()) {
            args.push(b);
        }
        if let Ok((_, patch_all, _)) = git_cmd(cwd, &args).await {
            diffs.extend(split_unified_diff(&patch_all));
        }
        return diffs;
    }
    if mode == "committed" {
        if let Ok((_, patch_all, _)) = git_cmd(cwd, &["diff", "--patch", "--no-color", "HEAD~1..HEAD"]).await {
            diffs.extend(split_unified_diff(&patch_all));
        }
        return diffs;
    }

    // Working mode: include staged + unstaged + untracked files.
    if has_head_commit(cwd).await {
        if let Ok((_, patch_all, _)) = git_cmd(cwd, &["diff", "HEAD", "--patch", "--no-color"]).await {
            diffs.extend(split_unified_diff(&patch_all));
        }
    } else {
        if let Ok((_, cached, _)) = git_cmd(cwd, &["diff", "--cached", "--patch", "--no-color"]).await {
            diffs.extend(split_unified_diff(&cached));
        }
        if let Ok((_, working, _)) = git_cmd(cwd, &["diff", "--patch", "--no-color"]).await {
            diffs.extend(split_unified_diff(&working));
        }
    }

    if let Some(root) = repo_root(cwd).await {
        if let Ok((0, untracked_out, _)) =
            git_cmd(&root, &["ls-files", "--others", "--exclude-standard", "-z"]).await
        {
            for rel in untracked_out.split('\0').filter(|s| !s.is_empty()).take(40) {
                if diffs.iter().any(|d| d.file == rel) {
                    continue;
                }
                if let Some((patch, additions, _binary, truncated)) = synthetic_added_patch(rel, &root) {
                    diffs.push(FileDiffInfoV2 {
                        file: rel.to_string(),
                        patch,
                        additions,
                        deletions: 0,
                        status: "added".to_string(),
                        more: truncated.then_some(true),
                    });
                }
            }
        }
    }
    diffs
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

    let root_path = repo_root(cwd).await.unwrap_or_else(|| cwd.to_path_buf());
    let root_str = root_path.to_string_lossy().replace('\\', "/");

    let git_dir = git_cmd(cwd, &["rev-parse", "--git-dir"])
        .await
        .ok()
        .filter(|(c, _, _)| *c == 0)
        .map(|(_, s, _)| {
            let p = PathBuf::from(s.trim());
            if p.is_absolute() { p } else { cwd.join(p) }
        })
        .unwrap_or_else(|| root_path.join(".git"));

    let mut summary = GitSummaryV2 {
        is_repo: true,
        root: Some(root_str),
        merging: git_dir.join("MERGE_HEAD").exists(),
        rebasing: git_dir.join("rebase-merge").exists() || git_dir.join("rebase-apply").exists(),
        ..Default::default()
    };

    let staged_stats = git_cmd(&root_path, &["diff", "--cached", "--numstat", "-z"])
        .await
        .ok()
        .filter(|(c, _, _)| *c == 0)
        .map(|(_, out, _)| parse_numstat_z(&out))
        .unwrap_or_default();

    let unstaged_stats = git_cmd(&root_path, &["diff", "--numstat", "-z"])
        .await
        .ok()
        .filter(|(c, _, _)| *c == 0)
        .map(|(_, out, _)| parse_numstat_z(&out))
        .unwrap_or_default();

    if let Ok((0, out, _)) =
        git_cmd(&root_path, &["status", "--porcelain=v2", "--branch", "-uall", "-z"]).await
    {
        let mut records = out.split('\0');
        while let Some(rec) = records.next() {
            if rec.is_empty() {
                continue;
            }
            if let Some(rest) = rec.strip_prefix("# branch.oid ") {
                if rest.trim() == "(initial)" {
                    summary.unborn = true;
                }
            } else if let Some(rest) = rec.strip_prefix("# branch.head ") {
                let h = rest.trim();
                if h == "(detached)" {
                    summary.detached = true;
                } else if !h.is_empty() {
                    summary.branch = Some(h.to_string());
                }
            } else if let Some(rest) = rec.strip_prefix("# branch.upstream ") {
                let up = rest.trim();
                if !up.is_empty() {
                    summary.upstream = Some(up.to_string());
                }
            } else if let Some(rest) = rec.strip_prefix("# branch.ab ") {
                for part in rest.split_whitespace() {
                    if let Some(a) = part.strip_prefix('+') {
                        summary.ahead = a.parse().unwrap_or(0);
                    } else if let Some(b) = part.strip_prefix('-') {
                        summary.behind = b.parse().unwrap_or(0);
                    }
                }
            } else if let Some(rest) = rec.strip_prefix("? ") {
                let p = rest.to_string();
                let additions = count_untracked_file_lines(&root_path, &p);
                summary.unstaged.push(GitFileEntryV2 {
                    path: p,
                    original_path: None,
                    index_status: "?".to_string(),
                    worktree_status: "?".to_string(),
                    code: "A".to_string(),
                    staged: false,
                    untracked: true,
                    conflicted: false,
                    additions,
                    deletions: 0,
                });
            } else if rec.starts_with("u ") {
                let cols: Vec<&str> = rec.splitn(11, ' ').collect();
                if cols.len() >= 11 {
                    let xy = cols[1];
                    let x = xy.chars().next().unwrap_or('U');
                    let y = xy.chars().nth(1).unwrap_or('U');
                    let path = cols[10].to_string();
                    let (additions, deletions) = unstaged_stats.get(&path).copied().unwrap_or((0, 0));
                    summary.conflicted.push(GitFileEntryV2 {
                        path,
                        original_path: None,
                        index_status: x.to_string(),
                        worktree_status: y.to_string(),
                        code: "U".to_string(),
                        staged: false,
                        untracked: false,
                        conflicted: true,
                        additions,
                        deletions,
                    });
                }
            } else if rec.starts_with("1 ") {
                let cols: Vec<&str> = rec.splitn(9, ' ').collect();
                if cols.len() >= 9 {
                    let xy = cols[1];
                    let x = xy.chars().next().unwrap_or('.');
                    let y = xy.chars().nth(1).unwrap_or('.');
                    let path = cols[8].to_string();
                    if x != '.' {
                        let (additions, deletions) = staged_stats.get(&path).copied().unwrap_or((0, 0));
                        summary.staged.push(GitFileEntryV2 {
                            path: path.clone(),
                            original_path: None,
                            index_status: x.to_string(),
                            worktree_status: y.to_string(),
                            code: normalize_git_code(x),
                            staged: true,
                            untracked: false,
                            conflicted: false,
                            additions,
                            deletions,
                        });
                    }
                    if y != '.' {
                        let (additions, deletions) = unstaged_stats.get(&path).copied().unwrap_or((0, 0));
                        summary.unstaged.push(GitFileEntryV2 {
                            path,
                            original_path: None,
                            index_status: x.to_string(),
                            worktree_status: y.to_string(),
                            code: normalize_git_code(y),
                            staged: false,
                            untracked: false,
                            conflicted: false,
                            additions,
                            deletions,
                        });
                    }
                }
            } else if rec.starts_with("2 ") {
                let cols: Vec<&str> = rec.splitn(10, ' ').collect();
                let orig = records.next().filter(|s| !s.is_empty()).map(ToString::to_string);
                if cols.len() >= 10 {
                    let xy = cols[1];
                    let x = xy.chars().next().unwrap_or('.');
                    let y = xy.chars().nth(1).unwrap_or('.');
                    let path = cols[9].to_string();
                    if x != '.' {
                        let (additions, deletions) = staged_stats.get(&path).copied().unwrap_or((0, 0));
                        summary.staged.push(GitFileEntryV2 {
                            path: path.clone(),
                            original_path: orig.clone(),
                            index_status: x.to_string(),
                            worktree_status: y.to_string(),
                            code: normalize_git_code(x),
                            staged: true,
                            untracked: false,
                            conflicted: false,
                            additions,
                            deletions,
                        });
                    }
                    if y != '.' {
                        let (additions, deletions) = unstaged_stats.get(&path).copied().unwrap_or((0, 0));
                        summary.unstaged.push(GitFileEntryV2 {
                            path,
                            original_path: orig,
                            index_status: x.to_string(),
                            worktree_status: y.to_string(),
                            code: normalize_git_code(y),
                            staged: false,
                            untracked: false,
                            conflicted: false,
                            additions,
                            deletions,
                        });
                    }
                }
            }
        }
    }

    if let Ok((0, stashes, _)) = git_cmd(&root_path, &["stash", "list"]).await {
        summary.stash_count = stashes.lines().filter(|l| !l.trim().is_empty()).count() as u64;
    }

    summary
}

pub async fn git_diff_file(
    cwd: &Path,
    path: &str,
    staged: bool,
    context: Option<u32>,
) -> GitDiffResultV2 {
    let root = repo_root(cwd).await.unwrap_or_else(|| cwd.to_path_buf());
    let ctx_flag = format!("-U{}", context.unwrap_or(3).min(50));
    let mut args = vec!["diff", "--no-color", &ctx_flag];
    if staged {
        args.push("--cached");
    }
    args.push("--");
    args.push(path);

    let raw_patch = git_cmd(&root, &args)
        .await
        .ok()
        .map(|(_, out, _)| out)
        .unwrap_or_default();

    if raw_patch.trim().is_empty() && !staged && !path.trim().is_empty() {
        let is_tracked = matches!(
            git_cmd(&root, &["ls-files", "--error-unmatch", "--", path]).await,
            Ok((0, _, _))
        );
        if !is_tracked {
            if let Some((patch, additions, binary, truncated)) = synthetic_added_patch(path, &root) {
                return GitDiffResultV2 {
                    file: path.to_string(),
                    staged: false,
                    binary,
                    truncated,
                    patch,
                    additions,
                    deletions: 0,
                };
            }
        }
    }

    let binary = raw_patch.contains("Binary files ") || raw_patch.contains("GIT binary patch");
    let (patch, truncated) = truncate_utf8(raw_patch, MAX_DIFF_BYTES);
    let (additions, deletions) = count_patch_lines(&patch);
    GitDiffResultV2 {
        file: path.to_string(),
        staged,
        binary,
        truncated,
        patch,
        additions,
        deletions,
    }
}

pub async fn git_log(cwd: &Path, limit: usize) -> Value {
    git_log_filtered(cwd, limit, 0, None, None, None).await
}

pub async fn git_log_filtered(
    cwd: &Path,
    limit: usize,
    skip: usize,
    branch: Option<&str>,
    search: Option<&str>,
    path_filter: Option<&str>,
) -> Value {
    if !is_git_repo(cwd).await {
        return json!([]);
    }
    let root = repo_root(cwd).await.unwrap_or_else(|| cwd.to_path_buf());
    let limit_arg = format!("-n{}", limit.clamp(1, 500));
    let skip_arg = format!("--skip={skip}");
    let fmt = "--format=%H%x1f%h%x1f%P%x1f%an%x1f%ae%x1f%ct%x1f%s%x1f%b%x1f%D%x1e";
    let mut args: Vec<String> = vec!["log".into(), limit_arg, fmt.into()];
    if skip > 0 {
        args.push(skip_arg);
    }
    if let Some(q) = search.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--regexp-ignore-case".into());
        args.push(format!("--grep={q}"));
    }
    if let Some(b) = branch.map(str::trim).filter(|s| !s.is_empty()) {
        args.push(b.to_string());
    }
    if let Some(p) = path_filter.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("--".into());
        args.push(p.to_string());
    }
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let Ok((0, out, _)) = git_cmd(&root, &refs).await else {
        return json!([]);
    };
    let entries: Vec<Value> = out
        .split('\x1e')
        .filter_map(|rec| {
            let trimmed = rec.trim_start_matches(['\r', '\n']);
            if trimmed.is_empty() {
                return None;
            }
            let cols: Vec<&str> = trimmed.split('\x1f').collect();
            if cols.len() < 7 {
                return None;
            }
            let parents: Vec<String> = cols[2]
                .split_whitespace()
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect();
            let date_ms = cols[5].trim().parse::<i64>().unwrap_or(0) * 1000;
            let body = cols.get(7).copied().unwrap_or("").trim();
            let refs_list: Vec<String> = cols
                .get(8)
                .copied()
                .unwrap_or("")
                .split(',')
                .map(str::trim)
                .filter(|r| !r.is_empty())
                .map(ToString::to_string)
                .collect();
            let mut obj = Map::new();
            obj.insert("hash".into(), json!(cols[0]));
            obj.insert("shortHash".into(), json!(cols[1]));
            obj.insert("parents".into(), json!(parents));
            obj.insert("authorName".into(), json!(cols[3]));
            obj.insert("authorEmail".into(), json!(cols[4]));
            obj.insert("date".into(), json!(date_ms));
            obj.insert("subject".into(), json!(cols[6]));
            if !body.is_empty() {
                obj.insert("body".into(), json!(body));
            }
            obj.insert("refs".into(), json!(refs_list));
            Some(Value::Object(obj))
        })
        .collect();
    Value::Array(entries)
}

fn parse_upstream_track(track: &str) -> (u64, u64) {
    let mut ahead = 0u64;
    let mut behind = 0u64;
    let inner = track.trim().trim_start_matches('[').trim_end_matches(']');
    for part in inner.split(',') {
        let p = part.trim();
        if let Some(rest) = p.strip_prefix("ahead ") {
            ahead = rest.trim().parse().unwrap_or(0);
        } else if let Some(rest) = p.strip_prefix("behind ") {
            behind = rest.trim().parse().unwrap_or(0);
        }
    }
    (ahead, behind)
}

pub async fn git_branches_detailed(cwd: &Path) -> Value {
    if !is_git_repo(cwd).await {
        return json!([]);
    }
    let root = repo_root(cwd).await.unwrap_or_else(|| cwd.to_path_buf());
    let Ok((0, out, _)) = git_cmd(
        &root,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(HEAD)%1f%(refname)%1f%(refname:short)%1f%(upstream:short)%1f%(upstream:track)%1f%(objectname:short)%1f%(subject)%1f%(committerdate:unix)",
            "refs/heads",
            "refs/remotes",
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
            if cols.len() < 3 {
                return None;
            }
            let full_ref = cols[1];
            let short_name = cols[2];
            if full_ref.ends_with("/HEAD") || short_name.ends_with("/HEAD") {
                return None;
            }
            let remote = full_ref.starts_with("refs/remotes/");
            let current = cols[0] == "*";
            let upstream = cols.get(3).copied().map(str::trim).filter(|s| !s.is_empty());
            let (ahead, behind) = cols
                .get(4)
                .copied()
                .map(parse_upstream_track)
                .unwrap_or((0, 0));
            let last_hash = cols.get(5).copied().map(str::trim).filter(|s| !s.is_empty());
            let last_subject = cols.get(6).copied().map(str::trim).filter(|s| !s.is_empty());
            let last_date = cols
                .get(7)
                .and_then(|s| s.trim().parse::<i64>().ok())
                .filter(|&ts| ts > 0)
                .map(|ts| ts * 1000);

            let mut obj = Map::new();
            obj.insert("name".into(), json!(short_name));
            obj.insert("current".into(), json!(current));
            obj.insert("remote".into(), json!(remote));
            if let Some(u) = upstream {
                obj.insert("upstream".into(), json!(u));
            }
            obj.insert("ahead".into(), json!(ahead));
            obj.insert("behind".into(), json!(behind));
            if let Some(h) = last_hash {
                obj.insert("lastCommitHash".into(), json!(h));
            }
            if let Some(s) = last_subject {
                obj.insert("lastCommitSubject".into(), json!(s));
            }
            if let Some(d) = last_date {
                obj.insert("lastCommitDate".into(), json!(d));
            }
            Some(Value::Object(obj))
        })
        .collect();
    Value::Array(items)
}

fn parse_stash_subject(raw: &str) -> (String, String) {
    for prefix in ["WIP on ", "On "] {
        if let Some(rest) = raw.strip_prefix(prefix) {
            if let Some((branch, msg)) = rest.split_once(": ") {
                return (branch.trim().to_string(), msg.trim().to_string());
            }
        }
    }
    ("HEAD".to_string(), raw.trim().to_string())
}

pub async fn git_stashes(cwd: &Path) -> Value {
    if !is_git_repo(cwd).await {
        return json!([]);
    }
    let root = repo_root(cwd).await.unwrap_or_else(|| cwd.to_path_buf());
    let Ok((0, out, _)) = git_cmd(&root, &["stash", "list", "--format=%gd%x1f%gs%x1f%ct"]).await
    else {
        return json!([]);
    };
    let items: Vec<Value> = out
        .lines()
        .enumerate()
        .filter_map(|(idx, line)| {
            let cols: Vec<&str> = line.split('\x1f').collect();
            if cols.len() < 2 {
                return None;
            }
            let (branch, message) = parse_stash_subject(cols[1]);
            let date_ms = cols
                .get(2)
                .and_then(|s| s.trim().parse::<i64>().ok())
                .unwrap_or(0)
                * 1000;
            Some(json!({
                "index": idx,
                "ref": cols[0].trim(),
                "branch": branch,
                "message": message,
                "date": date_ms,
            }))
        })
        .collect();
    Value::Array(items)
}

pub async fn git_remotes(cwd: &Path) -> Value {
    if !is_git_repo(cwd).await {
        return json!([]);
    }
    let root = repo_root(cwd).await.unwrap_or_else(|| cwd.to_path_buf());
    let Ok((0, out, _)) = git_cmd(&root, &["remote", "-v"]).await else {
        return json!([]);
    };
    let mut grouped: BTreeMap<String, (String, String)> = BTreeMap::new();
    for line in out.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 2 {
            continue;
        }
        let name = parts[0].to_string();
        let url = parts[1].to_string();
        let kind = parts.get(2).copied().unwrap_or("");
        let entry = grouped.entry(name).or_insert_with(|| (url.clone(), url.clone()));
        if kind.contains("fetch") {
            entry.0 = url;
        } else if kind.contains("push") {
            entry.1 = url;
        }
    }
    let items: Vec<Value> = grouped
        .into_iter()
        .map(|(name, (fetch_url, push_url))| {
            json!({
                "name": name,
                "fetchUrl": fetch_url,
                "pushUrl": push_url,
            })
        })
        .collect();
    Value::Array(items)
}

pub async fn git_run_simple(cwd: &Path, args: &[String]) -> Result<String, String> {
    let target_cwd = repo_root(cwd).await.unwrap_or_else(|| cwd.to_path_buf());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let (code, stdout, stderr) = git_cmd(&target_cwd, &refs).await?;
    if code != 0 {
        return Err(if stderr.trim().is_empty() {
            stdout.trim().to_string()
        } else {
            stderr.trim().to_string()
        });
    }
    Ok(stdout)
}

pub async fn git_unstage_paths(
    cwd: &Path,
    paths: &[String],
    all: bool,
) -> Result<String, String> {
    let root = repo_root(cwd).await.unwrap_or_else(|| cwd.to_path_buf());
    let unborn = !has_head_commit(&root).await;
    if unborn {
        let mut args = vec!["rm".to_string(), "--cached".to_string(), "-r".to_string(), "--ignore-unmatch".to_string(), "--".to_string()];
        if all || paths.is_empty() {
            args.push(".".to_string());
        } else {
            args.extend(paths.iter().cloned());
        }
        return git_run_simple(&root, &args).await;
    }
    let mut args = vec!["restore".to_string(), "--staged".to_string(), "--".to_string()];
    if all || paths.is_empty() {
        args.push(".".to_string());
    } else {
        args.extend(paths.iter().cloned());
    }
    git_run_simple(&root, &args).await
}

pub async fn git_discard_paths(
    cwd: &Path,
    paths: &[String],
    untracked_hint: bool,
) -> Result<String, String> {
    let root = repo_root(cwd).await.unwrap_or_else(|| cwd.to_path_buf());
    if paths.is_empty() {
        return Err("No paths specified to discard".to_string());
    }
    let canonical_root = root.canonicalize().unwrap_or_else(|_| root.clone());
    let mut tracked_paths = Vec::new();
    let mut removed_untracked = Vec::new();

    for rel in paths {
        let trimmed = rel.trim();
        if trimmed.is_empty() {
            continue;
        }
        let is_tracked = !untracked_hint
            && matches!(
                git_cmd(&root, &["ls-files", "--error-unmatch", "--", trimmed]).await,
                Ok((0, _, _))
            );
        if is_tracked {
            tracked_paths.push(trimmed.to_string());
        } else {
            let full = root.join(trimmed);
            let canonical_target = full
                .parent()
                .and_then(|p| p.canonicalize().ok())
                .map(|p| p.join(full.file_name().unwrap_or_default()));
            let safe = canonical_target
                .as_ref()
                .is_some_and(|p| p.starts_with(&canonical_root));
            if !safe {
                return Err(format!("Refusing to remove path outside repository: {trimmed}"));
            }
            if full.is_dir() {
                std::fs::remove_dir_all(&full).map_err(|e| e.to_string())?;
                removed_untracked.push(trimmed.to_string());
            } else if full.exists() {
                std::fs::remove_file(&full).map_err(|e| e.to_string())?;
                removed_untracked.push(trimmed.to_string());
            }
        }
    }

    let mut out = String::new();
    if !tracked_paths.is_empty() {
        let mut args = vec!["checkout".to_string(), "--".to_string()];
        args.extend(tracked_paths);
        out.push_str(&git_run_simple(&root, &args).await?);
    }
    if !removed_untracked.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!("Removed untracked: {}", removed_untracked.join(", ")));
    }
    Ok(out)
}

pub async fn git_commit_create(
    cwd: &Path,
    message: &str,
    amend: bool,
) -> Result<(String, Option<String>), String> {
    let root = repo_root(cwd).await.unwrap_or_else(|| cwd.to_path_buf());
    let mut args = vec!["commit".to_string()];
    if amend {
        args.push("--amend".to_string());
    }
    args.push("-m".to_string());
    args.push(message.to_string());
    let out = git_run_simple(&root, &args).await?;
    let hash = git_cmd(&root, &["rev-parse", "HEAD"])
        .await
        .ok()
        .filter(|(c, _, _)| *c == 0)
        .map(|(_, s, _)| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Ok((out, hash))
}

pub async fn git_commit_undo_safe(cwd: &Path) -> Result<String, String> {
    let root = repo_root(cwd).await.unwrap_or_else(|| cwd.to_path_buf());
    let has_parent = matches!(
        git_cmd(&root, &["rev-parse", "--verify", "HEAD~1"]).await,
        Ok((0, _, _))
    );
    if has_parent {
        git_run_simple(
            &root,
            &["reset".into(), "--soft".into(), "HEAD~1".into()],
        )
        .await
    } else {
        git_run_simple(&root, &["update-ref".into(), "-d".into(), "HEAD".into()]).await
    }
}

pub async fn git_push_opts(
    cwd: &Path,
    remote: Option<&str>,
    branch: Option<&str>,
    set_upstream: bool,
) -> Result<String, String> {
    let root = repo_root(cwd).await.unwrap_or_else(|| cwd.to_path_buf());
    let mut args = vec!["push".to_string()];
    if set_upstream {
        let resolved_remote = if let Some(r) = remote.filter(|s| !s.trim().is_empty()) {
            r.to_string()
        } else {
            git_cmd(&root, &["remote"])
                .await
                .ok()
                .filter(|(c, _, _)| *c == 0)
                .and_then(|(_, out, _)| {
                    let lines: Vec<&str> = out.lines().map(str::trim).filter(|s| !s.is_empty()).collect();
                    if lines.contains(&"origin") {
                        Some("origin".to_string())
                    } else {
                        lines.first().map(|s| (*s).to_string())
                    }
                })
                .unwrap_or_else(|| "origin".to_string())
        };
        let resolved_branch = if let Some(b) = branch.filter(|s| !s.trim().is_empty()) {
            b.to_string()
        } else {
            git_cmd(&root, &["rev-parse", "--abbrev-ref", "HEAD"])
                .await
                .ok()
                .filter(|(c, _, _)| *c == 0)
                .map(|(_, s, _)| s.trim().to_string())
                .filter(|s| !s.is_empty() && s != "HEAD")
                .unwrap_or_else(|| "HEAD".to_string())
        };
        args.push("-u".to_string());
        args.push(resolved_remote);
        args.push(resolved_branch);
    } else {
        if let Some(r) = remote.filter(|s| !s.trim().is_empty()) {
            args.push(r.to_string());
        }
        if let Some(b) = branch.filter(|s| !s.trim().is_empty()) {
            args.push(b.to_string());
        }
    }
    git_run_simple(&root, &args).await
}

pub async fn git_branch_checkout_opts(
    cwd: &Path,
    name: &str,
    create: bool,
    start_point: Option<&str>,
) -> Result<String, String> {
    let root = repo_root(cwd).await.unwrap_or_else(|| cwd.to_path_buf());
    if create {
        let mut args = vec!["checkout".to_string(), "-b".to_string(), name.to_string()];
        if let Some(sp) = start_point.map(str::trim).filter(|s| !s.is_empty()) {
            args.push(sp.to_string());
        }
        return git_run_simple(&root, &args).await;
    }
    // If checking out a remote tracking ref (e.g. origin/feat), track it locally if not present.
    let is_remote = matches!(
        git_cmd(&root, &["show-ref", "--verify", "--quiet", &format!("refs/remotes/{name}")]).await,
        Ok((0, _, _))
    );
    if is_remote {
        if let Some((_, local_name)) = name.split_once('/') {
            let local_exists = matches!(
                git_cmd(&root, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{local_name}")]).await,
                Ok((0, _, _))
            );
            if local_exists {
                return git_run_simple(&root, &["checkout".into(), local_name.to_string()]).await;
            }
            return git_run_simple(
                &root,
                &["checkout".into(), "--track".into(), name.to_string()],
            )
            .await;
        }
    }
    git_run_simple(&root, &["checkout".into(), name.to_string()]).await
}

pub async fn git_clone_repo(
    url: &str,
    parent_dir: &str,
    name: Option<&str>,
) -> Result<String, String> {
    let url = url.trim();
    if url.is_empty() {
        return Err("Repository URL is required".to_string());
    }
    let parent = PathBuf::from(parent_dir.trim());
    if !parent.is_dir() {
        std::fs::create_dir_all(&parent).map_err(|e| format!("Invalid parent directory: {e}"))?;
    }
    let folder = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| {
            url.trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or("repo")
                .trim_end_matches(".git")
                .to_string()
        });
    let dest = parent.join(&folder);
    let dest_str = dest.to_string_lossy().to_string();
    let (code, stdout, stderr) = git_cmd(&parent, &["clone", url, &dest_str]).await?;
    if code != 0 {
        return Err(if stderr.trim().is_empty() {
            stdout.trim().to_string()
        } else {
            stderr.trim().to_string()
        });
    }
    Ok(dest_str.replace('\\', "/"))
}

pub async fn git_commit_detail(cwd: &Path, hash: &str) -> Result<Value, String> {
    let root = repo_root(cwd).await.unwrap_or_else(|| cwd.to_path_buf());
    let (code, meta_out, stderr) = git_cmd(
        &root,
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
            stderr.trim().to_string()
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

    let mut status_map = HashMap::<String, String>::new();
    if let Ok((0, ns_out, _)) = git_cmd(&root, &["show", "--name-status", "--format=", hash]).await {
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
    if let Ok((0, num_out, _)) = git_cmd(&root, &["show", "--numstat", "--format=", hash]).await {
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

    let raw_patch = git_cmd(&root, &["show", "--no-color", "--format=", hash])
        .await
        .map(|(_, out, _)| out)
        .unwrap_or_default();
    let (patch, truncated) = truncate_utf8(raw_patch, MAX_DIFF_BYTES);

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

/// Build a unified diff entry matching `FileDiffInfoV2` (`{ file, patch, additions, deletions, status }`)
/// for file creations, edits, and deletions shown in chat tool cards and session diff summaries.
pub fn build_unified_file_diff(
    rel_path: &str,
    before: Option<&str>,
    after: Option<&str>,
) -> Option<FileDiffInfoV2> {
    let status = match (before, after) {
        (None, Some(_)) => "added",
        (Some(_), None) => "deleted",
        (Some(b), Some(a)) if b == a => return None,
        (Some(_), Some(_)) => "modified",
        (None, None) => return None,
    };

    let old_text = before.unwrap_or("");
    let new_text = after.unwrap_or("");
    let old_lines: Vec<&str> = split_lines_preserve(old_text);
    let new_lines: Vec<&str> = split_lines_preserve(new_text);

    // Handle empty file creation or deletion explicitly so chat still renders Criado/Excluido.
    if old_lines.is_empty() && new_lines.is_empty() {
        let (header_old, header_new, hunk, additions, deletions) = if status == "added" {
            ("/dev/null".to_string(), format!("b/{rel_path}"), "@@ -0,0 +1,1 @@\n+\n", 1, 0)
        } else {
            (format!("a/{rel_path}"), "/dev/null".to_string(), "@@ -1,1 +0,0 @@\n-\n", 0, 1)
        };
        let patch = format!(
            "Index: {rel_path}\n===================================================================\n--- {header_old}\n+++ {header_new}\n{hunk}"
        );
        return Some(FileDiffInfoV2 {
            file: rel_path.to_string(),
            patch,
            additions,
            deletions,
            status: status.to_string(),
            more: None,
        });
    }

    let ops = diff_lines_lcs(&old_lines, &new_lines);
    let mut additions = 0u64;
    let mut deletions = 0u64;
    for op in &ops {
        match op {
            DiffOp::Insert(_) => additions += 1,
            DiffOp::Delete(_) => deletions += 1,
            DiffOp::Equal(_) => {}
        }
    }
    if additions == 0 && deletions == 0 {
        return None;
    }

    let mut patch = format!(
        "Index: {rel_path}\n===================================================================\n--- {old_hdr}\n+++ {new_hdr}\n",
        old_hdr = if status == "added" { "/dev/null".to_string() } else { format!("a/{rel_path}") },
        new_hdr = if status == "deleted" { "/dev/null".to_string() } else { format!("b/{rel_path}") },
    );

    const CONTEXT: usize = 3;
    // Build hunks with 3 lines of context around every changed region.
    let change_indices: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter_map(|(i, op)| (!matches!(op, DiffOp::Equal(_))).then_some(i))
        .collect();

    let mut groups: Vec<(usize, usize)> = Vec::new();
    for idx in change_indices {
        let start = idx.saturating_sub(CONTEXT);
        let end = (idx + CONTEXT + 1).min(ops.len());
        if let Some(last) = groups.last_mut() {
            if start <= last.1 {
                last.1 = last.1.max(end);
                continue;
            }
        }
        groups.push((start, end));
    }

    // Track 1-based line coordinates across ops.
    let mut old_pos_before = Vec::with_capacity(ops.len() + 1);
    let mut new_pos_before = Vec::with_capacity(ops.len() + 1);
    let (mut oi, mut ni) = (1usize, 1usize);
    for op in &ops {
        old_pos_before.push(oi);
        new_pos_before.push(ni);
        match op {
            DiffOp::Equal(_) => {
                oi += 1;
                ni += 1;
            }
            DiffOp::Delete(_) => oi += 1,
            DiffOp::Insert(_) => ni += 1,
        }
    }
    old_pos_before.push(oi);
    new_pos_before.push(ni);

    for (g_start, g_end) in groups {
        let old_count = ops[g_start..g_end]
            .iter()
            .filter(|op| matches!(op, DiffOp::Equal(_) | DiffOp::Delete(_)))
            .count();
        let new_count = ops[g_start..g_end]
            .iter()
            .filter(|op| matches!(op, DiffOp::Equal(_) | DiffOp::Insert(_)))
            .count();
        let old_start = if old_count == 0 {
            old_pos_before[g_start].saturating_sub(1)
        } else {
            old_pos_before[g_start]
        };
        let new_start = if new_count == 0 {
            new_pos_before[g_start].saturating_sub(1)
        } else {
            new_pos_before[g_start]
        };
        patch.push_str(&format!("@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"));
        for op in &ops[g_start..g_end] {
            match op {
                DiffOp::Equal(line) => {
                    patch.push(' ');
                    patch.push_str(line);
                    patch.push('\n');
                }
                DiffOp::Delete(line) => {
                    patch.push('-');
                    patch.push_str(line);
                    patch.push('\n');
                }
                DiffOp::Insert(line) => {
                    patch.push('+');
                    patch.push_str(line);
                    patch.push('\n');
                }
            }
        }
    }

    let (patch, truncated) = truncate_utf8(patch, MAX_DIFF_BYTES);
    Some(FileDiffInfoV2 {
        file: rel_path.to_string(),
        patch,
        additions,
        deletions,
        status: status.to_string(),
        more: truncated.then_some(true),
    })
}

fn split_lines_preserve(s: &str) -> Vec<&str> {
    if s.is_empty() {
        return Vec::new();
    }
    s.split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .skip_while({
            let mut skipped_trailing = false;
            move |line| {
                if !skipped_trailing && line.is_empty() && s.ends_with('\n') {
                    skipped_trailing = true;
                    true
                } else {
                    false
                }
            }
        })
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

#[derive(Clone, Copy)]
enum DiffOp<'a> {
    Equal(&'a str),
    Delete(&'a str),
    Insert(&'a str),
}

fn diff_lines_lcs<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<DiffOp<'a>> {
    // Strip common prefix and suffix first so large files with localized edits stay O(delta^2).
    let mut prefix = 0usize;
    while prefix < old.len() && prefix < new.len() && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix + prefix < old.len()
        && suffix + prefix < new.len()
        && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let old_mid = &old[prefix..old.len() - suffix];
    let new_mid = &new[prefix..new.len() - suffix];

    let mut ops = Vec::with_capacity(old.len() + new.len());
    for &l in &old[..prefix] {
        ops.push(DiffOp::Equal(l));
    }

    if old_mid.is_empty() {
        for &l in new_mid {
            ops.push(DiffOp::Insert(l));
        }
    } else if new_mid.is_empty() {
        for &l in old_mid {
            ops.push(DiffOp::Delete(l));
        }
    } else if old_mid.len().saturating_mul(new_mid.len()) > 2_000_000 {
        // Fallback for giant diffs to stay instant and low-memory.
        for &l in old_mid {
            ops.push(DiffOp::Delete(l));
        }
        for &l in new_mid {
            ops.push(DiffOp::Insert(l));
        }
    } else {
        let m = old_mid.len();
        let n = new_mid.len();
        let width = n + 1;
        let mut dp = vec![0u32; (m + 1) * width];
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i * width + j] = if old_mid[i] == new_mid[j] {
                    dp[(i + 1) * width + (j + 1)] + 1
                } else {
                    dp[(i + 1) * width + j].max(dp[i * width + (j + 1)])
                };
            }
        }
        let (mut i, mut j) = (0usize, 0usize);
        while i < m && j < n {
            if old_mid[i] == new_mid[j] {
                ops.push(DiffOp::Equal(old_mid[i]));
                i += 1;
                j += 1;
            } else if dp[(i + 1) * width + j] >= dp[i * width + (j + 1)] {
                ops.push(DiffOp::Delete(old_mid[i]));
                i += 1;
            } else {
                ops.push(DiffOp::Insert(new_mid[j]));
                j += 1;
            }
        }
        while i < m {
            ops.push(DiffOp::Delete(old_mid[i]));
            i += 1;
        }
        while j < n {
            ops.push(DiffOp::Insert(new_mid[j]));
            j += 1;
        }
    }

    for &l in &old[old.len() - suffix..] {
        ops.push(DiffOp::Equal(l));
    }
    ops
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

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_repo(tag: &str, head: &str, origin_head: Option<&str>) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "onethy-vcs-test-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let git = root.join(".git");
        std::fs::create_dir_all(git.join("refs/remotes/origin")).unwrap();
        std::fs::write(git.join("HEAD"), head).unwrap();
        if let Some(origin) = origin_head {
            std::fs::write(git.join("refs/remotes/origin/HEAD"), origin).unwrap();
        }
        root
    }

    #[test]
    fn normalize_dir_key_unifies_spellings() {
        assert_eq!(normalize_dir_key("C:\\proj\\"), "C:/proj");
        assert_eq!(normalize_dir_key("C:/proj/"), "C:/proj");
        assert_eq!(normalize_dir_key("\\\\?\\C:\\proj"), "C:/proj");
        assert_eq!(normalize_dir_key("/"), "/");
        assert_eq!(normalize_dir_key("C:/"), "C:/");
    }

    #[test]
    fn fingerprint_ignores_packed_refs_and_index_mtime() {
        let root = fake_repo(
            "fp",
            "ref: refs/heads/main\n",
            Some("ref: refs/remotes/origin/main\n"),
        );
        let before = vcs_fingerprint(&root);
        // fetch/gc reescreve packed-refs; git status alheio atualiza index:
        // nenhum dos dois pode invalidar o cache de branch.
        std::fs::write(root.join(".git/packed-refs"), "# pack-refs\n").unwrap();
        std::fs::write(root.join(".git/index"), "idx").unwrap();
        assert_eq!(before, vcs_fingerprint(&root));
        std::fs::write(root.join(".git/HEAD"), "ref: refs/heads/feat\n").unwrap();
        assert_ne!(before, vcs_fingerprint(&root));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn vcs_info_reads_refs_and_repeated_calls_hit_cache() {
        let root = fake_repo(
            "hit",
            "ref: refs/heads/feat/x\n",
            Some("ref: refs/remotes/origin/main\n"),
        );
        let info = vcs_info(&root).await;
        assert_eq!(info.provider.as_deref(), Some("git"));
        assert_eq!(info.branch.current.as_deref(), Some("feat/x"));
        assert_eq!(info.branch.default.as_deref(), Some("main"));
        // Grafia com barra final = mesma entrada; packed-refs novo não invalida.
        std::fs::write(root.join(".git/packed-refs"), "reescrito").unwrap();
        let again = vcs_info(&PathBuf::from(format!("{}/", root.display()))).await;
        assert_eq!(again.branch.current.as_deref(), Some("feat/x"));
        let key = normalize_dir_key(&root.to_string_lossy());
        {
            let guard = vcs_cache().lock().unwrap();
            let (ts, fp, _) = guard.get(&key).expect("entrada no cache");
            assert_eq!(fp, &vcs_fingerprint(&root));
            assert!(ts.elapsed() <= std::time::Duration::from_secs(10));
        }
        // Troca de branch invalida na hora pelo fingerprint.
        std::fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        assert_eq!(vcs_info(&root).await.branch.current.as_deref(), Some("main"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn vcs_info_from_refs_detached_and_missing_origin() {
        let hash = "a".repeat(40);
        let info = vcs_info_from_refs(&hash, "ref: refs/remotes/origin/dev").unwrap();
        assert_eq!(info.branch.current, None);
        assert_eq!(info.branch.default.as_deref(), Some("dev"));
        let info = vcs_info_from_refs("ref: refs/heads/main", "").unwrap();
        assert_eq!(info.branch.default.as_deref(), Some("main"));
        assert!(vcs_info_from_refs("", "").is_none());
        assert!(vcs_info_from_refs("lixo", "").is_none());
        assert!(vcs_info_from_refs("ref: refs/tags/v1", "").is_none());
    }

    #[test]
    fn vcs_info_sync_resolves_worktree_commondir() {
        let root = fake_repo("wt", "ref: refs/heads/main\n", None);
        // .git arquivo -> gitdir próprio com HEAD da worktree + commondir
        // apontando pro .git principal, onde mora origin/HEAD.
        let main_git = root.join("main/.git");
        std::fs::create_dir_all(main_git.join("refs/remotes/origin")).unwrap();
        std::fs::write(
            main_git.join("refs/remotes/origin/HEAD"),
            "ref: refs/remotes/origin/main\n",
        )
        .unwrap();
        let wt_git = main_git.join("worktrees/wt");
        std::fs::create_dir_all(&wt_git).unwrap();
        std::fs::write(wt_git.join("HEAD"), "ref: refs/heads/wt-branch\n").unwrap();
        std::fs::write(wt_git.join("commondir"), "../..\n").unwrap();
        std::fs::remove_dir_all(root.join(".git")).unwrap();
        std::fs::write(
            root.join(".git"),
            format!("gitdir: {}\n", wt_git.display()),
        )
        .unwrap();
        let info = vcs_info_sync(&root).unwrap();
        assert_eq!(info.branch.current.as_deref(), Some("wt-branch"));
        assert_eq!(info.branch.default.as_deref(), Some("main"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
