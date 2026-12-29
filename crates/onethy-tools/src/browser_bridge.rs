//! Ponte de controle do agente sobre o navegador nativo (WebView Tauri).
//!
//! Arquitetura: as tools `browser_*` enfileiram comandos neste estado global
//! (mesmo processo do engine/server); a UI desktop faz long-poll em
//! `GET /api/browser-native/pending`, executa o comando no WebView filho via
//! comandos Tauri (`browser_native_open/navigate/eval`) e devolve o resultado
//! em `POST /api/browser-native/result`. Ações de leitura da página rodam um
//! script gerado internamente (nunca eval arbitrário do modelo) que posta o
//! resultado de volta para o server local.
//!
//! Limites honestos: sem screenshot, sem captura de network/recording
//! (isso exige CDP, que o WebView nativo não expõe) — essas tools retornam
//! erro claro. Páginas com CSP muito restritiva podem bloquear o retorno
//! do script injetado.

use crate::{Tool, ToolContext, ToolError, ToolExecutionResult, ToolRegistry};
use async_trait::async_trait;
use onethy_protocol::ToolDefinition;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

const COMMAND_TIMEOUT: Duration = Duration::from_secs(25);
const HEARTBEAT_FRESH: Duration = Duration::from_secs(8);

#[derive(Debug, Clone)]
pub struct BrowserCommand {
    pub id: String,
    pub action: String,
    pub args: Value,
}

#[derive(Default)]
struct BridgeState {
    queue: VecDeque<BrowserCommand>,
    waiters: HashMap<String, oneshot::Sender<Result<Value, String>>>,
    last_heartbeat: Option<Instant>,
    ui_open: bool,
    ui_url: String,
    /// Metadados por aba (título/favicon) reportados pelo script injetado.
    meta: HashMap<u32, Value>,
}

fn state() -> &'static Mutex<BridgeState> {
    static STATE: OnceLock<Mutex<BridgeState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(BridgeState::default()))
}

/// UI desktop avisa que está viva (e se o WebView está aberto).
pub fn heartbeat(open: bool, url: &str) {
    if let Ok(mut s) = state().lock() {
        s.last_heartbeat = Some(Instant::now());
        s.ui_open = open;
        s.ui_url = url.to_string();
    }
}

pub fn status() -> Value {
    match state().lock() {
        Ok(s) => json!({
            "desktop_connected": s.last_heartbeat.map(|t| t.elapsed() < HEARTBEAT_FRESH).unwrap_or(false),
            "browser_open": s.ui_open,
            "url": s.ui_url,
            "queued": s.queue.len(),
            "meta": s.meta.iter().map(|(k, v)| (k.to_string(), v.clone())).collect::<serde_json::Map<_, _>>(),
        }),
        Err(_) => json!({ "desktop_connected": false, "browser_open": false, "url": "", "queued": 0 }),
    }
}

/// Script injetado reporta título/favicon reais da aba.
pub fn set_meta(tab: u32, title: &str, favicon: &str, url: &str) {
    if let Ok(mut s) = state().lock() {
        s.meta.insert(tab, json!({ "title": title, "favicon": favicon, "url": url }));
    }
}

/// UI retira os comandos pendentes (long-poll curto no server).
/// Claim atômico: o drain acontece sob o mesmo lock, então se drawer e
/// painel fizerem long-poll ao mesmo tempo, só um recebe cada comando.
pub fn take_pending() -> Vec<BrowserCommand> {
    match state().lock() {
        Ok(mut s) => s.queue.drain(..).collect(),
        Err(_) => Vec::new(),
    }
}

/// UI (ou o script injetado na página) devolve o resultado de um comando.
pub fn complete(id: &str, result: Result<Value, String>) -> bool {
    let waiter = match state().lock() {
        Ok(mut s) => s.waiters.remove(id),
        Err(_) => None,
    };
    match waiter {
        Some(tx) => tx.send(result).is_ok(),
        None => false,
    }
}

fn desktop_connected() -> bool {
    state()
        .lock()
        .map(|s| {
            s.last_heartbeat
                .map(|t| t.elapsed() < HEARTBEAT_FRESH)
                .unwrap_or(false)
        })
        .unwrap_or(false)
}

/// Enfileira uma ação estruturada e aguarda a UI desktop executar.
pub async fn dispatch(action: &str, args: Value) -> Result<Value, String> {
    if !desktop_connected() {
        return Err(
            "navegador nativo indisponível: abra o OnethyCode desktop (a UI precisa estar rodando) \
             e clique em Navegador; depois tente de novo."
                .to_string(),
        );
    }
    let id = uuid::Uuid::new_v4().to_string();
    let (tx, rx) = oneshot::channel();
    {
        let mut s = state().lock().map_err(|_| "browser bridge lock poisoned".to_string())?;
        s.waiters.insert(id.clone(), tx);
        s.queue.push_back(BrowserCommand {
            id: id.clone(),
            action: action.to_string(),
            args,
        });
    }
    match tokio::time::timeout(COMMAND_TIMEOUT, rx).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err("navegador nativo: canal de resultado fechado".to_string()),
        Err(_) => {
            if let Ok(mut s) = state().lock() {
                s.waiters.remove(&id);
                s.queue.retain(|c| c.id != id);
            }
            Err(format!(
                "navegador nativo: timeout de {}s esperando a UI desktop executar `{action}`. \
                 Verifique se o drawer Navegador está aberto e a página carregou.",
                COMMAND_TIMEOUT.as_secs()
            ))
        }
    }
}

fn validate_http_url(raw: &str) -> Result<String, ToolError> {
    let value = raw.trim();
    if value.starts_with("http://") || value.starts_with("https://") {
        Ok(value.to_string())
    } else if !value.is_empty() && !value.contains(char::is_whitespace) && value.contains('.') {
        Ok(format!("https://{value}"))
    } else {
        Err(ToolError::InvalidArgs(format!(
            "url inválida (só http/https): {raw}"
        )))
    }
}

struct BrowserTool {
    name: &'static str,
    description: &'static str,
    schema: Value,
    requires_approval: bool,
}

#[async_trait]
impl Tool for BrowserTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name.to_string(),
            description: self.description.to_string(),
            input_schema: self.schema.clone(),
            requires_approval: self.requires_approval,
        }
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        if self.name == "browser_status" {
            return Ok(ToolExecutionResult {
                output: status().to_string(),
                is_error: false,
            });
        }
        // Limitações reais da plataforma WebView (sem CDP): erro claro,
        // sem fingir: é limitação do WebView nativo, sem caminho alternativo.
        if let Some(reason) = unsupported_reason(self.name) {
            return Ok(ToolExecutionResult {
                output: reason.to_string(),
                is_error: true,
            });
        }
        let action = self.name.strip_prefix("browser_").unwrap_or(self.name);
        let mut args = args;
        if action == "upload" {
            // Lê o arquivo no Rust e manda base64 pra UI montar o File no input.
            let raw_path = args
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::InvalidArgs("path é obrigatório".to_string()))?;
            let path = _ctx.workspace_dir.join(raw_path);
            let bytes = std::fs::read(&path).map_err(|e| {
                ToolError::Execution(format!("não consegui ler {}: {e}", path.display()))
            })?;
            if bytes.len() > 5 * 1024 * 1024 {
                return Err(ToolError::InvalidArgs(
                    "arquivo acima de 5MB para upload no navegador nativo".to_string(),
                ));
            }
            use base64::Engine as _;
            args["filename"] = json!(path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "upload.bin".to_string()));
            args["content_b64"] = json!(base64::engine::general_purpose::STANDARD.encode(bytes));
            if let Some(obj) = args.as_object_mut() {
                obj.remove("path");
            }
        }
        if action == "screenshot" {
            // PNG no workspace: path opcional relativo, senão pasta própria.
            let dir = _ctx.workspace_dir.join(".onethy-browser");
            let _ = std::fs::create_dir_all(&dir);
            let name = args.get("path").and_then(Value::as_str)
                .map(|p| p.rsplit(['/', '\\']).next().unwrap_or("screenshot.png").to_string())
                .filter(|n| n.ends_with(".png"))
                .unwrap_or_else(|| format!("screenshot-{}.png",
                    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis()).unwrap_or(0)));
            args["path"] = json!(dir.join(name).display().to_string());
        }
        if action == "navigate" {
            let raw = args
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::InvalidArgs("url é obrigatória".to_string()))?;
            let url = validate_http_url(raw)?;
            args["url"] = json!(url);
        }
        match dispatch(action, args).await {
            Ok(value) => Ok(ToolExecutionResult {
                output: value.to_string(),
                is_error: false,
            }),
            Err(message) => Ok(ToolExecutionResult {
                output: message,
                is_error: true,
            }),
        }
    }
}

fn unsupported_reason(name: &str) -> Option<&'static str> {
    match name {
        "browser_screenshot_diff" => Some(
            "screenshot_diff não é suportado (sem baseline gerenciado); use browser_screenshot e compare os arquivos.",
        ),
        "browser_pdf" => Some(
            "pdf não é suportado no WebView nativo (sem API de impressão/captura no Tauri).",
        ),
        "browser_network" => Some(
            "network não é suportado no WebView nativo (captura de rede exige CDP, que o WebView não expõe).",
        ),
        "browser_recording" => Some(
            "recording não é suportado no WebView nativo (gravação de aba exige CDP, que o WebView não expõe).",
        ),
        _ => None,
    }
}

pub fn register_browser_tools(registry: &mut ToolRegistry) {
    let tools = vec![
        BrowserTool {
            name: "browser_status",
            description: "Status do navegador nativo embutido (desktop conectado, aberto, URL atual).",
            schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_navigate",
            description: "Abre uma URL http/https no navegador nativo embutido do OnethyCode desktop (abre o drawer se fechado).",
            schema: json!({
                "type": "object",
                "properties": { "url": { "type": "string" } },
                "required": ["url"]
            }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_snapshot",
            description: "Lê a página atual do navegador nativo: URL, título, texto visível e elementos interativos numerados (ref) para browser_click/browser_type.",
            schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_click",
            description: "Clica num elemento da página do navegador nativo por ref do snapshot, seletor CSS ou texto visível.",
            schema: json!({
                "type": "object",
                "properties": {
                    "ref": { "type": "integer" },
                    "selector": { "type": "string" },
                    "text": { "type": "string" }
                }
            }),
            requires_approval: true,
        },
        BrowserTool {
            name: "browser_type",
            description: "Preenche/digita num campo da página do navegador nativo (por ref ou seletor). mode=fill substitui o valor; mode=type digita caractere a caractere. submit=true envia Enter depois.",
            schema: json!({
                "type": "object",
                "properties": {
                    "ref": { "type": "integer" },
                    "selector": { "type": "string" },
                    "text": { "type": "string" },
                    "mode": { "type": "string", "enum": ["fill", "type"] },
                    "submit": { "type": "boolean" }
                },
                "required": ["text"]
            }),
            requires_approval: true,
        },
        BrowserTool {
            name: "browser_scroll",
            description: "Rola a página do navegador nativo: direction up/down/top/bottom, amount em pixels, ou ref para rolar até o elemento.",
            schema: json!({
                "type": "object",
                "properties": {
                    "direction": { "type": "string", "enum": ["up", "down", "top", "bottom"] },
                    "amount": { "type": "integer" },
                    "ref": { "type": "integer" }
                }
            }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_back",
            description: "Volta no histórico do navegador nativo.",
            schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_forward",
            description: "Avança no histórico do navegador nativo.",
            schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_reload",
            description: "Recarrega a página do navegador nativo.",
            schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_fill",
            description: "Preenche um campo do navegador nativo substituindo o valor (ref ou seletor), disparando input/change.",
            schema: json!({
                "type": "object",
                "properties": {
                    "ref": { "type": "integer" },
                    "selector": { "type": "string" },
                    "text": { "type": "string" },
                    "submit": { "type": "boolean" }
                },
                "required": ["text"]
            }),
            requires_approval: true,
        },
        BrowserTool {
            name: "browser_press",
            description: "Pressiona uma tecla no navegador nativo (Enter, Tab, Escape, ArrowDown, etc.), opcionalmente focando um ref/seletor antes.",
            schema: json!({
                "type": "object",
                "properties": {
                    "key": { "type": "string" },
                    "ref": { "type": "integer" },
                    "selector": { "type": "string" }
                },
                "required": ["key"]
            }),
            requires_approval: true,
        },
        BrowserTool {
            name: "browser_select",
            description: "Seleciona uma opção de um <select> no navegador nativo por valor ou texto visível.",
            schema: json!({
                "type": "object",
                "properties": {
                    "ref": { "type": "integer" },
                    "selector": { "type": "string" },
                    "value": { "type": "string" }
                },
                "required": ["value"]
            }),
            requires_approval: true,
        },
        BrowserTool {
            name: "browser_hover",
            description: "Passa o mouse sobre um elemento do navegador nativo (ref, seletor ou texto).",
            schema: json!({
                "type": "object",
                "properties": {
                    "ref": { "type": "integer" },
                    "selector": { "type": "string" },
                    "text": { "type": "string" }
                }
            }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_drag",
            description: "Arrasta de um elemento a outro no navegador nativo (refs do snapshot ou seletores), via eventos HTML5 drag + mouse.",
            schema: json!({
                "type": "object",
                "properties": {
                    "from_ref": { "type": "integer" },
                    "to_ref": { "type": "integer" },
                    "from_selector": { "type": "string" },
                    "to_selector": { "type": "string" }
                }
            }),
            requires_approval: true,
        },
        BrowserTool {
            name: "browser_wait_for",
            description: "Espera no navegador nativo: texto aparecer, seletor existir, ou timeout_ms fixo (máx 20s).",
            schema: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "selector": { "type": "string" },
                    "timeout_ms": { "type": "integer" }
                }
            }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_dialog",
            description: "Controla diálogos JS (alert/confirm/prompt) do navegador nativo: mode=accept|dismiss para os próximos, e retorna o último diálogo visto. Parcial: só vale após a primeira injeção na página.",
            schema: json!({
                "type": "object",
                "properties": { "mode": { "type": "string", "enum": ["accept", "dismiss"] } }
            }),
            requires_approval: true,
        },
        BrowserTool {
            name: "browser_upload",
            description: "Envia um arquivo do workspace para um input[type=file] do navegador nativo (ref ou seletor, até 5MB).",
            schema: json!({
                "type": "object",
                "properties": {
                    "ref": { "type": "integer" },
                    "selector": { "type": "string" },
                    "path": { "type": "string" }
                },
                "required": ["path"]
            }),
            requires_approval: true,
        },
        BrowserTool {
            name: "browser_eval",
            description: "Executa JavaScript na página do navegador nativo e retorna o resultado serializado. Controle total da página; requer aprovação.",
            schema: json!({
                "type": "object",
                "properties": { "script": { "type": "string" } },
                "required": ["script"]
            }),
            requires_approval: true,
        },
        BrowserTool {
            name: "browser_execute",
            description: "Alias de browser_eval: executa JavaScript na página do navegador nativo. Requer aprovação.",
            schema: json!({
                "type": "object",
                "properties": { "script": { "type": "string" } },
                "required": ["script"]
            }),
            requires_approval: true,
        },
        BrowserTool {
            name: "browser_tabs",
            description: "Abas reais do navegador nativo: action=list|new|close|activate; new abre aba e navega para url; close/activate usam tab (id da listagem; sem tab, a ativa).",
            schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "new", "close", "activate"] },
                    "url": { "type": "string" },
                    "tab": { "type": "integer" }
                }
            }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_handoff",
            description: "Entrega o navegador nativo para o usuário: abre o drawer na frente e retorna o estado atual.",
            schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_screenshot",
            description: "Screenshot PNG da aba do navegador nativo (Windows/WebView2 CapturePreview), salvo em .onethy-browser/ no workspace; retorna o caminho. Fora do Windows retorna erro claro.",
            schema: json!({ "type": "object", "properties": { "path": { "type": "string" } } }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_screenshot_diff",
            description: "Diff de screenshots. LIMITAÇÃO: sem baseline gerenciado; retorna erro claro. Use browser_screenshot.",
            schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_pdf",
            description: "Gerar PDF da página. LIMITAÇÃO: não suportado no WebView nativo; retorna erro claro (limitação do WebView nativo).",
            schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_network",
            description: "Captura de rede. LIMITAÇÃO: exige CDP, não suportado no WebView nativo; retorna erro claro (limitação do WebView nativo).",
            schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_recording",
            description: "Gravação da aba. LIMITAÇÃO: exige CDP, não suportado no WebView nativo; retorna erro claro (limitação do WebView nativo).",
            schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        },
    ];
    for tool in tools {
        registry.register(std::sync::Arc::new(tool));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_url_accepts_http_and_bare_domain() {
        assert_eq!(validate_http_url("https://example.com").unwrap(), "https://example.com");
        assert_eq!(validate_http_url("example.com").unwrap(), "https://example.com");
        assert!(validate_http_url("javascript:alert(1)").is_err());
        assert!(validate_http_url("file:///etc/passwd").is_err());
        assert!(validate_http_url("duas palavras").is_err());
    }

    #[tokio::test]
    async fn dispatch_without_desktop_errors_then_queue_roundtrip() {
        // Um teste só: o estado da ponte é global e testes paralelos brigariam.
        if let Ok(mut s) = state().lock() {
            s.last_heartbeat = None;
            s.queue.clear();
            s.waiters.clear();
        }
        let err = dispatch("snapshot", json!({})).await.unwrap_err();
        assert!(err.contains("desktop"), "{err}");

        heartbeat(true, "https://example.com");
        let handle = tokio::spawn(async { dispatch("snapshot", json!({})).await });
        let mut pending = Vec::new();
        for _ in 0..100 {
            pending = take_pending();
            if !pending.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].action, "snapshot");
        assert!(complete(&pending[0].id, Ok(json!({ "title": "Example" }))));
        let result = handle.await.unwrap().unwrap();
        assert_eq!(result["title"], "Example");

        // Claim atômico: dois executores (drawer + painel) disputando o
        // long-poll — só um recebe o comando, o outro recebe vazio.
        let handle = tokio::spawn(async { dispatch("snapshot", json!({})).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let (a, b) = tokio::join!(
            tokio::task::spawn_blocking(take_pending),
            tokio::task::spawn_blocking(take_pending),
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(a.len() + b.len(), 1, "comando entregue uma única vez");
        let winner = if a.is_empty() { &b[0] } else { &a[0] };
        assert!(complete(&winner.id, Ok(json!({ "ok": true }))));
        handle.await.unwrap().unwrap();

        // Meta título/favicon por aba aparece no status.
        set_meta(3, "Exemplo", "https://example.com/favicon.ico", "https://example.com");
        assert_eq!(status()["meta"]["3"]["title"], "Exemplo");
    }
}
