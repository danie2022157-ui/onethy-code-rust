use axum::body::Body;
use axum::http::{header, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use std::fs;
use std::path::{Path, PathBuf};

fn escape_html(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

pub fn resolve_workspace_file(workspace: &str, raw_path: &str) -> Result<PathBuf, (StatusCode, String)> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "Parâmetro `path` é obrigatório.".to_string()));
    }
    let root = PathBuf::from(workspace);
    let canon_root = root
        .canonicalize()
        .map_err(|_| (StatusCode::BAD_REQUEST, "Diretório de workspace inválido.".to_string()))?;
    let candidate = {
        let p = PathBuf::from(trimmed);
        if p.is_absolute() {
            p
        } else {
            canon_root.join(p)
        }
    };
    let canon_target = candidate
        .canonicalize()
        .map_err(|_| (StatusCode::NOT_FOUND, format!("Arquivo não encontrado: {trimmed}")))?;
    if !canon_target.starts_with(&canon_root) {
        return Err((
            StatusCode::FORBIDDEN,
            "Acesso negado: o caminho está fora do workspace.".to_string(),
        ));
    }
    if !canon_target.is_file() {
        return Err((StatusCode::BAD_REQUEST, "O caminho informado não é um arquivo.".to_string()));
    }
    Ok(canon_target)
}

pub fn mime_for_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" | "cjs" => "application/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "m4a" => "audio/mp4",
        "flac" => "audio/flac",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "pdf" => "application/pdf",
        "md" | "mdx" | "markdown" => "text/markdown; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "tsv" => "text/tab-separated-values; charset=utf-8",
        "xml" => "application/xml; charset=utf-8",
        _ => "text/plain; charset=utf-8",
    }
}

pub fn serve_raw_file(path: &Path) -> Response {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) => return (StatusCode::NOT_FOUND, format!("Erro ao abrir arquivo: {e}")).into_response(),
    };
    if meta.len() > 40 * 1024 * 1024 {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            "Arquivo excede o limite de 40 MB para visualização.",
        )
            .into_response();
    }
    match fs::read(path) {
        Ok(bytes) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, mime_for_path(path))
            .header("x-content-type-options", "nosniff")
            .header(header::CACHE_CONTROL, "no-store")
            .body(Body::from(bytes))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, format!("Falha ao ler arquivo: {e}")).into_response(),
    }
}

pub async fn render_preview_html(
    path: &Path,
    raw_url: &str,
    theme_hint: Option<&str>,
) -> Html<String> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("arquivo");
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let size_bytes = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let size_label = format_size(size_bytes);
    let safe_name = escape_html(name);
    let safe_raw_url = escape_html(raw_url);
    let initial_theme = match theme_hint {
        Some("light") => "light",
        Some("dark") => "dark",
        _ => "auto",
    };

    let (kind_label, body_html) = match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "svg" => (
            "Imagem",
            format!(
                r#"<div class="media-stage"><img src="{safe_raw_url}" alt="{safe_name}" class="preview-img" /></div>"#
            ),
        ),
        "mp3" | "wav" | "ogg" | "m4a" | "flac" => (
            "Áudio",
            format!(
                r#"<div class="media-stage"><audio controls class="preview-audio" src="{safe_raw_url}"></audio></div>"#
            ),
        ),
        "mp4" | "webm" | "mov" => (
            "Vídeo",
            format!(
                r#"<div class="media-stage"><video controls class="preview-video" src="{safe_raw_url}"></video></div>"#
            ),
        ),
        "pdf" => (
            "PDF",
            format!(r#"<iframe class="full-frame" src="{safe_raw_url}" title="{safe_name}"></iframe>"#),
        ),
        "html" | "htm" => {
            let src = read_text_preview(path, 512_000);
            (
                "HTML ao vivo",
                format!(
                    r#"<div class="tabs-bar">
  <button class="tab-btn active" onclick="switchTab('live', this)">Pré-visualização</button>
  <button class="tab-btn" onclick="switchTab('source', this)">Código-fonte</button>
</div>
<div id="tab-live" class="tab-pane active">
  <iframe class="full-frame" sandbox="allow-scripts allow-forms allow-same-origin" src="{safe_raw_url}" title="{safe_name}"></iframe>
</div>
<div id="tab-source" class="tab-pane">
  <pre class="code-view"><code>{}</code></pre>
</div>"#,
                    escape_html(&src)
                ),
            )
        }
        "docx" => ("Documento Word (.docx)", render_docx_html(path).await),
        "xlsx" => ("Planilha Excel (.xlsx)", render_xlsx_html(path).await),
        "pptx" => ("Apresentação PowerPoint (.pptx)", render_pptx_html(path).await),
        "csv" | "tsv" => {
            let delim = if ext == "tsv" { '\t' } else { ',' };
            let text = read_text_preview(path, 1_500_000);
            ("Tabela", render_delimited_table(&text, delim))
        }
        "md" | "mdx" | "markdown" => {
            let text = read_text_preview(path, 1_000_000);
            ("Markdown", render_markdown_preview(&text))
        }
        "json" => {
            let text = read_text_preview(path, 1_000_000);
            let formatted = serde_json::from_str::<serde_json::Value>(&text)
                .and_then(|v| serde_json::to_string_pretty(&v))
                .unwrap_or(text);
            (
                "JSON",
                format!(r#"<pre class="code-view"><code>{}</code></pre>"#, escape_html(&formatted)),
            )
        }
        _ => {
            let text = read_text_preview(path, 1_000_000);
            ("Arquivo", render_numbered_code(&text))
        }
    };

    Html(format!(
        r#"<!doctype html>
<html lang="pt-BR" data-theme="{initial_theme}">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<title>{safe_name} — OnethyCode Preview</title>
<style>
:root {{
  --bg: #0f1115;
  --surface: #171a21;
  --surface-2: #1e222b;
  --border: #2a2f3a;
  --text: #e6e9ef;
  --muted: #9aa3b2;
  --accent: #38bdf8;
}}
@media (prefers-color-scheme: light) {{
  html[data-theme="auto"] {{
    --bg: #f8fafc;
    --surface: #ffffff;
    --surface-2: #f1f5f9;
    --border: #e2e8f0;
    --text: #0f172a;
    --muted: #64748b;
    --accent: #0284c7;
  }}
}}
html[data-theme="light"] {{
  --bg: #f8fafc;
  --surface: #ffffff;
  --surface-2: #f1f5f9;
  --border: #e2e8f0;
  --text: #0f172a;
  --muted: #64748b;
  --accent: #0284c7;
}}
* {{ box-sizing: border-box; }}
html, body {{
  margin: 0; padding: 0; height: 100%;
  background: var(--bg); color: var(--text);
  font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Inter, sans-serif;
  font-size: 13px;
}}
body {{ display: flex; flex-direction: column; }}
.topbar {{
  display: flex; align-items: center; justify-content: space-between;
  gap: 10px; padding: 8px 14px; border-bottom: 1px solid var(--border);
  background: var(--surface); flex-shrink: 0;
}}
.title-wrap {{ display: flex; align-items: center; gap: 8px; min-width: 0; }}
.title {{ font-weight: 600; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }}
.badge {{
  font-size: 11px; padding: 2px 7px; border-radius: 999px;
  background: var(--surface-2); color: var(--muted); border: 1px solid var(--border);
}}
.actions {{ display: flex; align-items: center; gap: 6px; }}
.btn {{
  display: inline-flex; align-items: center; gap: 5px;
  padding: 4px 9px; border-radius: 6px; border: 1px solid var(--border);
  background: var(--surface-2); color: var(--text); cursor: pointer;
  font-size: 12px; text-decoration: none;
}}
.btn:hover {{ border-color: var(--accent); }}
.main {{ flex: 1; overflow: auto; display: flex; flex-direction: column; }}
.media-stage {{
  flex: 1; display: flex; align-items: center; justify-content: center;
  padding: 20px; background: radial-gradient(circle at center, var(--surface-2), var(--bg));
}}
.preview-img {{ max-width: 100%; max-height: 85vh; border-radius: 8px; box-shadow: 0 8px 32px rgba(0,0,0,0.35); }}
.preview-audio {{ width: min(540px, 90%); }}
.preview-video {{ max-width: 100%; max-height: 82vh; border-radius: 8px; background: #000; }}
.full-frame {{ width: 100%; flex: 1; min-height: 75vh; border: 0; background: #fff; }}
.tabs-bar {{
  display: flex; gap: 4px; padding: 6px 14px; border-bottom: 1px solid var(--border);
  background: var(--surface);
}}
.tab-btn {{
  padding: 4px 10px; border-radius: 6px; border: 1px solid transparent;
  background: transparent; color: var(--muted); cursor: pointer; font-size: 12px;
}}
.tab-btn.active {{ background: var(--surface-2); color: var(--text); border-color: var(--border); }}
.tab-pane {{ display: none; flex: 1; overflow: auto; flex-direction: column; }}
.tab-pane.active {{ display: flex; }}
.doc-page {{
  max-width: 880px; width: 100%; margin: 20px auto; padding: 28px 32px;
  background: var(--surface); border: 1px solid var(--border); border-radius: 10px;
  line-height: 1.65;
}}
.doc-page h1, .doc-page h2, .doc-page h3 {{ margin: 1.1em 0 0.45em; line-height: 1.3; }}
.doc-page p {{ margin: 0.55em 0; }}
.doc-page code {{
  font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
  background: var(--surface-2); padding: 1px 5px; border-radius: 4px; font-size: 12px;
}}
.doc-page pre {{
  background: var(--surface-2); border: 1px solid var(--border);
  border-radius: 8px; padding: 12px; overflow: auto;
}}
.doc-page pre code {{ background: none; padding: 0; }}
.slide-card {{
  max-width: 820px; width: 100%; margin: 14px auto; padding: 22px 26px;
  background: var(--surface); border: 1px solid var(--border); border-radius: 10px;
}}
.slide-header {{ font-size: 11px; text-transform: uppercase; letter-spacing: 0.06em; color: var(--muted); margin-bottom: 10px; }}
.table-wrap {{ padding: 14px; overflow: auto; flex: 1; }}
.filter-input {{
  width: min(360px, 100%); padding: 6px 10px; margin-bottom: 10px;
  background: var(--surface); color: var(--text); border: 1px solid var(--border);
  border-radius: 6px; font-size: 12px;
}}
table.data-table {{ border-collapse: collapse; width: 100%; font-size: 12px; background: var(--surface); }}
table.data-table th, table.data-table td {{
  border: 1px solid var(--border); padding: 6px 9px; text-align: left; vertical-align: top;
}}
table.data-table th {{ background: var(--surface-2); position: sticky; top: 0; font-weight: 600; }}
pre.code-view {{
  margin: 0; padding: 14px; overflow: auto; flex: 1;
  font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
  font-size: 12px; line-height: 1.55; background: var(--bg);
}}
.code-table {{ border-collapse: collapse; width: 100%; font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; font-size: 12px; }}
.code-table td.ln {{
  width: 52px; text-align: right; padding: 0 10px; color: var(--muted);
  user-select: none; border-right: 1px solid var(--border);
}}
.code-table td.src {{ padding: 0 12px; white-space: pre; }}
.sheet-title {{ margin: 16px 0 8px; font-size: 14px; font-weight: 600; }}
.callout {{
  margin: 10px 0; padding: 10px 12px; border-left: 3px solid var(--accent);
  background: var(--surface-2); border-radius: 0 6px 6px 0;
}}
</style>
</head>
<body>
<header class="topbar">
  <div class="title-wrap">
    <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" aria-hidden="true">
      <path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"/>
      <polyline points="14 2 14 8 20 8"/>
    </svg>
    <span class="title" title="{safe_name}">{safe_name}</span>
    <span class="badge">{kind_label}</span>
    <span class="badge">{size_label}</span>
  </div>
  <div class="actions">
    <a class="btn" href="{safe_raw_url}" target="_blank" rel="noopener">
      <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" aria-hidden="true">
        <path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"/>
        <polyline points="15 3 21 3 21 9"/>
        <line x1="10" y1="14" x2="21" y2="3"/>
      </svg>
      Abrir bruto
    </a>
  </div>
</header>
<main class="main">{body_html}</main>
<script>
function switchTab(id, btn) {{
  document.querySelectorAll('.tab-btn').forEach(b => b.classList.remove('active'));
  document.querySelectorAll('.tab-pane').forEach(p => p.classList.remove('active'));
  btn.classList.add('active');
  const pane = document.getElementById('tab-' + id);
  if (pane) pane.classList.add('active');
}}
function filterTable(input, tableId) {{
  const q = (input.value || '').toLowerCase();
  const rows = document.querySelectorAll('#' + tableId + ' tbody tr');
  rows.forEach(tr => {{
    tr.style.display = !q || tr.textContent.toLowerCase().includes(q) ? '' : 'none';
  }});
}}
window.addEventListener('message', (ev) => {{
  if (ev.data && (ev.data.theme === 'light' || ev.data.theme === 'dark')) {{
    document.documentElement.setAttribute('data-theme', ev.data.theme);
  }}
}});
</script>
</body>
</html>"#
    ))
}

fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn read_text_preview(path: &Path, max_bytes: usize) -> String {
    let Ok(raw) = fs::read(path) else {
        return String::new();
    };
    let slice = if raw.len() > max_bytes {
        &raw[..max_bytes]
    } else {
        &raw[..]
    };
    String::from_utf8_lossy(slice).to_string()
}

fn render_numbered_code(text: &str) -> String {
    let mut rows = String::new();
    for (idx, line) in text.lines().take(5000).enumerate() {
        rows.push_str(&format!(
            "<tr><td class=\"ln\">{}</td><td class=\"src\">{}</td></tr>",
            idx + 1,
            escape_html(line)
        ));
    }
    format!("<div class=\"table-wrap\"><table class=\"code-table\"><tbody>{rows}</tbody></table></div>")
}

fn render_delimited_table(text: &str, delim: char) -> String {
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let Some(header_line) = lines.next() else {
        return "<div class=\"doc-page\"><p>Arquivo vazio.</p></div>".to_string();
    };
    let headers = split_delimited_line(header_line, delim);
    let mut head_html = String::new();
    for h in &headers {
        head_html.push_str(&format!("<th>{}</th>", escape_html(h)));
    }
    let mut body_html = String::new();
    let mut count = 0usize;
    for line in lines.take(2000) {
        count += 1;
        let cols = split_delimited_line(line, delim);
        body_html.push_str("<tr>");
        for i in 0..headers.len().max(cols.len()) {
            let val = cols.get(i).map(String::as_str).unwrap_or("");
            body_html.push_str(&format!("<td>{}</td>", escape_html(val)));
        }
        body_html.push_str("</tr>");
    }
    format!(
        r#"<div class="table-wrap">
  <input class="filter-input" type="search" placeholder="Filtrar {count} linha(s)..." oninput="filterTable(this, 'csv-grid')" />
  <table class="data-table" id="csv-grid"><thead><tr>{head_html}</tr></thead><tbody>{body_html}</tbody></table>
</div>"#
    )
}

fn split_delimited_line(line: &str, delim: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' {
            if in_quotes && chars.peek() == Some(&'"') {
                cur.push('"');
                let _ = chars.next();
            } else {
                in_quotes = !in_quotes;
            }
        } else if c == delim && !in_quotes {
            out.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(c);
        }
    }
    out.push(cur.trim().to_string());
    out
}

fn render_markdown_preview(md: &str) -> String {
    let mut out = String::from("<div class=\"doc-page\">");
    let mut in_code = false;
    let mut code_lang = String::new();
    let mut code_buf = String::new();
    let mut in_list = false;

    for line in md.lines() {
        if let Some(rest) = line.strip_prefix("```") {
            if in_list {
                out.push_str("</ul>");
                in_list = false;
            }
            if in_code {
                if code_lang == "mermaid" || code_lang == "latex" || code_lang == "math" {
                    out.push_str(&format!(
                        "<div class=\"callout\"><strong>{}</strong><pre><code>{}</code></pre></div>",
                        escape_html(&code_lang.to_uppercase()),
                        escape_html(&code_buf)
                    ));
                } else {
                    out.push_str(&format!("<pre><code>{}</code></pre>", escape_html(&code_buf)));
                }
                code_buf.clear();
                code_lang.clear();
                in_code = false;
            } else {
                code_lang = rest.trim().to_ascii_lowercase();
                in_code = true;
            }
            continue;
        }
        if in_code {
            code_buf.push_str(line);
            code_buf.push('\n');
            continue;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if in_list {
                out.push_str("</ul>");
                in_list = false;
            }
            continue;
        }
        if let Some(h) = trimmed.strip_prefix("### ") {
            if in_list { out.push_str("</ul>"); in_list = false; }
            out.push_str(&format!("<h3>{}</h3>", inline_md(h)));
        } else if let Some(h) = trimmed.strip_prefix("## ") {
            if in_list { out.push_str("</ul>"); in_list = false; }
            out.push_str(&format!("<h2>{}</h2>", inline_md(h)));
        } else if let Some(h) = trimmed.strip_prefix("# ") {
            if in_list { out.push_str("</ul>"); in_list = false; }
            out.push_str(&format!("<h1>{}</h1>", inline_md(h)));
        } else if let Some(item) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")) {
            if !in_list {
                out.push_str("<ul>");
                in_list = true;
            }
            out.push_str(&format!("<li>{}</li>", inline_md(item)));
        } else if trimmed == "---" || trimmed == "***" {
            if in_list { out.push_str("</ul>"); in_list = false; }
            out.push_str("<hr/>");
        } else {
            if in_list { out.push_str("</ul>"); in_list = false; }
            out.push_str(&format!("<p>{}</p>", inline_md(trimmed)));
        }
    }
    if in_list {
        out.push_str("</ul>");
    }
    if in_code {
        out.push_str(&format!("<pre><code>{}</code></pre>", escape_html(&code_buf)));
    }
    out.push_str("</div>");
    out
}

fn inline_md(s: &str) -> String {
    let mut escaped = escape_html(s);
    if let Ok(re_code) = regex::Regex::new(r"`([^`]+)`") {
        escaped = re_code.replace_all(&escaped, "<code>$1</code>").to_string();
    }
    if let Ok(re_bold) = regex::Regex::new(r"\*\*([^*]+)\*\*") {
        escaped = re_bold.replace_all(&escaped, "<strong>$1</strong>").to_string();
    }
    escaped
}

async fn read_zip_entries(path: &Path, entry_prefix: &str) -> Vec<(String, String)> {
    let path_str = path.to_string_lossy().to_string();
    #[cfg(windows)]
    {
        let script = r#"
param($zipPath, $prefix)
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = [System.IO.Compression.ZipFile]::OpenRead($zipPath)
try {
  $list = @()
  foreach ($e in $zip.Entries) {
    if ($e.FullName -like "$prefix*" -and $e.Length -lt 4194304) {
      $sr = New-Object System.IO.StreamReader($e.Open())
      $txt = $sr.ReadToEnd()
      $sr.Close()
      $list += [PSCustomObject]@{ name = $e.FullName; content = $txt }
    }
  }
  $list | ConvertTo-Json -Compress -Depth 3
} finally {
  $zip.Dispose()
}
"#;
        let mut ps = tokio::process::Command::new("powershell.exe");
        ps.args([
            "-NoProfile",
            "-Command",
            &format!("& {{ {script} }} '{}' '{}'", path_str.replace('\'', "''"), entry_prefix.replace('\'', "''")),
        ]);
        #[cfg(windows)]
        ps.creation_flags(0x0800_0000);
        let out = ps.output().await;
        if let Ok(o) = out {
            let text = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) {
                let arr = match val {
                    serde_json::Value::Array(a) => a,
                    serde_json::Value::Object(_) => vec![val],
                    _ => Vec::new(),
                };
                return arr
                    .into_iter()
                    .filter_map(|v| {
                        Some((
                            v["name"].as_str()?.to_string(),
                            v["content"].as_str()?.to_string(),
                        ))
                    })
                    .collect();
            }
        }
        Vec::new()
    }
    #[cfg(not(windows))]
    {
        let out = tokio::process::Command::new("unzip")
            .args(["-p", &path_str, entry_prefix])
            .output()
            .await;
        if let Ok(o) = out {
            if o.status.success() {
                return vec![(
                    entry_prefix.to_string(),
                    String::from_utf8_lossy(&o.stdout).to_string(),
                )];
            }
        }
        Vec::new()
    }
}

fn xml_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

async fn render_docx_html(path: &Path) -> String {
    let entries = read_zip_entries(path, "word/document.xml").await;
    let Some((_, xml)) = entries.into_iter().next() else {
        return "<div class=\"doc-page\"><p>Não foi possível extrair o conteúdo deste arquivo .docx.</p></div>".to_string();
    };
    let p_re = regex::Regex::new(r"(?s)<w:p\b[^>]*>(.*?)</w:p>").unwrap();
    let t_re = regex::Regex::new(r"(?s)<w:t\b[^>]*>(.*?)</w:t>").unwrap();
    let mut html = String::from("<div class=\"doc-page\">");
    let mut count = 0usize;
    for p_cap in p_re.captures_iter(&xml) {
        let inner = &p_cap[1];
        let mut text = String::new();
        for t_cap in t_re.captures_iter(inner) {
            text.push_str(&xml_unescape(&t_cap[1]));
        }
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        count += 1;
        let tag = if inner.contains("Heading1") || inner.contains("Title") {
            "h1"
        } else if inner.contains("Heading2") {
            "h2"
        } else if inner.contains("Heading3") {
            "h3"
        } else {
            "p"
        };
        html.push_str(&format!("<{tag}>{}</{tag}>", escape_html(trimmed)));
    }
    if count == 0 {
        html.push_str("<p>Documento sem parágrafos de texto legíveis.</p>");
    }
    html.push_str("</div>");
    html
}

async fn render_xlsx_html(path: &Path) -> String {
    let shared_entries = read_zip_entries(path, "xl/sharedStrings.xml").await;
    let mut shared: Vec<String> = Vec::new();
    if let Some((_, sxml)) = shared_entries.into_iter().next() {
        let si_re = regex::Regex::new(r"(?s)<si\b[^>]*>(.*?)</si>").unwrap();
        let t_re = regex::Regex::new(r"(?s)<t\b[^>]*>(.*?)</t>").unwrap();
        for cap in si_re.captures_iter(&sxml) {
            let mut val = String::new();
            for tc in t_re.captures_iter(&cap[1]) {
                val.push_str(&xml_unescape(&tc[1]));
            }
            shared.push(val);
        }
    }
    let mut sheets = read_zip_entries(path, "xl/worksheets/sheet").await;
    sheets.sort_by(|a, b| a.0.cmp(&b.0));
    if sheets.is_empty() {
        return "<div class=\"doc-page\"><p>Não foi possível extrair planilhas deste arquivo .xlsx.</p></div>".to_string();
    }
    let row_re = regex::Regex::new(r"(?s)<row\b[^>]*>(.*?)</row>").unwrap();
    let cell_re = regex::Regex::new(r#"(?s)<c\b([^>]*)>(.*?)</c>"#).unwrap();
    let v_re = regex::Regex::new(r"(?s)<v>(.*?)</v>").unwrap();
    let is_t_re = regex::Regex::new(r"(?s)<t\b[^>]*>(.*?)</t>").unwrap();

    let mut html = String::from("<div class=\"table-wrap\">");
    for (sheet_idx, (name, xml)) in sheets.into_iter().take(5).enumerate() {
        html.push_str(&format!(
            "<div class=\"sheet-title\">Planilha {}: {}</div><table class=\"data-table\"><tbody>",
            sheet_idx + 1,
            escape_html(&name)
        ));
        for row_cap in row_re.captures_iter(&xml).take(500) {
            html.push_str("<tr>");
            for cell_cap in cell_re.captures_iter(&row_cap[1]) {
                let attrs = &cell_cap[1];
                let inner = &cell_cap[2];
                let cell_text = if attrs.contains("t=\"s\"") {
                    v_re.captures(inner)
                        .and_then(|c| c[1].trim().parse::<usize>().ok())
                        .and_then(|i| shared.get(i))
                        .cloned()
                        .unwrap_or_default()
                } else if attrs.contains("t=\"inlineStr\"") {
                    is_t_re
                        .captures(inner)
                        .map(|c| xml_unescape(&c[1]))
                        .unwrap_or_default()
                } else {
                    v_re.captures(inner)
                        .map(|c| xml_unescape(&c[1]))
                        .unwrap_or_default()
                };
                html.push_str(&format!("<td>{}</td>", escape_html(&cell_text)));
            }
            html.push_str("</tr>");
        }
        html.push_str("</tbody></table>");
    }
    html.push_str("</div>");
    html
}

async fn render_pptx_html(path: &Path) -> String {
    let mut slides = read_zip_entries(path, "ppt/slides/slide").await;
    slides.retain(|(name, _)| name.ends_with(".xml"));
    slides.sort_by_key(|(name, _)| {
        name.chars()
            .filter(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse::<u32>()
            .unwrap_or(9999)
    });
    if slides.is_empty() {
        return "<div class=\"doc-page\"><p>Não foi possível extrair slides deste arquivo .pptx.</p></div>".to_string();
    }
    let t_re = regex::Regex::new(r"(?s)<a:t\b[^>]*>(.*?)</a:t>").unwrap();
    let mut html = String::new();
    for (idx, (_, xml)) in slides.into_iter().take(60).enumerate() {
        html.push_str(&format!(
            "<section class=\"slide-card\"><div class=\"slide-header\">Slide {}</div>",
            idx + 1
        ));
        let mut texts = Vec::new();
        for cap in t_re.captures_iter(&xml) {
            let s = xml_unescape(&cap[1]);
            if !s.trim().is_empty() {
                texts.push(s);
            }
        }
        if texts.is_empty() {
            html.push_str("<p style=\"color:var(--muted)\">(Slide sem texto)</p>");
        } else {
            for (i, line) in texts.iter().enumerate() {
                let tag = if i == 0 { "h2" } else { "p" };
                html.push_str(&format!("<{tag}>{}</{tag}>", escape_html(line)));
            }
        }
        html.push_str("</section>");
    }
    html
}
