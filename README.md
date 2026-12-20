# OnethyCode (100% Rust)

Plataforma de desenvolvimento assistido por IA reescrita em **Rust puro** — **zero Electron**, **zero Node.js/Bun em tempo de execução** e inicialização instantânea com WebView2 nativo no Windows.

---

## Instalação no Windows (Produção)

### Opção 1 — Comando rápido (PowerShell)

Instala automaticamente a versão mais recente (`OnethyCode.exe`, `onethy.exe` e `web-ui`), adiciona ao `PATH` do usuário e cria os atalhos no Menu Iniciar e na Área de Trabalho:

```powershell
irm https://raw.githubusercontent.com/danie2022157-ui/onethy-code-rust/main/scripts/install.ps1 | iex
```

Para instalar uma versão específica ou sem abrir o app ao final:

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/danie2022157-ui/onethy-code-rust/main/scripts/install.ps1))) -Version v0.2.0 -NoLaunch
```

### Opção 2 — Download manual (GitHub Releases)

1. Acesse a página de [Releases](https://github.com/danie2022157-ui/onethy-code-rust/releases/latest).
2. Baixe os três arquivos:
   - `OnethyCode.exe` (aplicativo Desktop Tauri v2 / WebView2)
   - `onethy.exe` (CLI, servidor HTTP/SSE e TUI nativa)
   - `web-ui.zip` (interface Web empacotada)
3. Extraia tudo para `%LOCALAPPDATA%\Programs\OnethyCode\` (com a pasta `web-ui\` ao lado dos executáveis).
4. Execute `OnethyCode.exe` ou rode `onethy` no terminal.

### Opção 3 — Compilar pelo código-fonte

**Pré-requisitos:**
- [Rust](https://rustup.rs/) (`stable`)
- Para o app Desktop (`onethy-desktop`): Visual Studio Build Tools (`Desktop development with C++`) e toolchain `x86_64-pc-windows-msvc`
- Para recompilar a Web UI (`ui/`): [Bun](https://bun.sh/)

```powershell
git clone https://github.com/danie2022157-ui/onethy-code-rust.git
cd onethy-code-rust

# Verificar lint e testes
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Compilar CLI / Servidor / TUI
cargo build --release -p onethy-cli

# Compilar Desktop nativo Tauri v2 (WebView2)
cargo build --release --manifest-path crates\onethy-desktop\Cargo.toml

# (Opcional) Compilar Web UI independente
cd ui
bun install
cd packages\app
bun run build
```

---

## Produção vs Desenvolvimento (`onethydev`)

Os ambientes ficam completamente isolados para você usar o app de produção no dia a dia e abrir o modo dev apenas quando quiser testar mudanças:

| Ambiente | Como abrir | Porta | Pasta de dados |
| :--- | :--- | :---: | :--- |
| **Produção** | Atalho **OnethyCode** / `OnethyCode.exe` | `4096` | `%APPDATA%\onethycode` |
| **Desenvolvimento** | Comando `onethydev` | `4097` | `%LOCALAPPDATA%\onethycode-dev` |

### Subcomandos do `onethydev`

| Comando | O que faz |
| :--- | :--- |
| `onethydev` | Compila em modo debug rápido, sobe o servidor na porta `4097`, abre a janela e recarrega ao salvar `.rs`/`Cargo.toml` |
| `onethydev tui` | Compila incrementalmente e abre a TUI nativa em Rust |
| `onethydev desktop` | Compila e testa o shell Desktop Tauri v2 em debug (sem tocar produção) |
| `onethydev ui` | Sobe o backend Rust + Vite HMR para editar a Web UI sem recompilar Rust |
| `onethydev sync` | Compila `ui/packages/app` e sincroniza `dist` para `web-ui/` do repositório |
| `onethydev logs` | Acompanha os logs estruturados em tempo real |
| `onethydev doctor` | Executa diagnóstico completo do ambiente, servidor, modelos, agentes e ferramentas |

### Subcomandos do `onethy` (CLI de produção)

```powershell
onethy                     # Abre a interface principal / TUI
onethy serve --port 4096   # Inicia o servidor HTTP/SSE local
onethy doctor              # Verifica ambiente, ferramentas e conectividade
```

---

## Funcionalidades

### Modelos, Provedores e Autenticação
- Suporte nativo via streaming SSE usando TLS nativo do Windows (`native-tls` / SChannel):
  - **OpenAI** (Chat Completions e **Responses API**)
  - **Anthropic** (Claude)
  - **Google Gemini**
  - **OpenRouter** (incluindo modelos gratuitos `:free`, headers corretos, tratamento de erros de stream e fallback automático quando o modelo não suporta *tools*)
  - **Endpoints locais / compatíveis** (ex.: Ollama)
- **Anexos multimodais** (imagens/arquivos) enviados diretamente para OpenAI, Anthropic e Gemini.
- **Conexão via API Key ou OAuth** (Device Flow para **OpenCode Console** e **GitHub Copilot**; PKCE loopback para **OpenRouter**, **OpenAI/ChatGPT**, **GitLab** e **Google** quando `GOOGLE_OAUTH_CLIENT_ID` estiver configurada).
- Troca, ativação, renomeação e remoção de múltiplas credenciais por provedor com atualização instantânea via SSE (`integration.updated`).

### Navegador Nativo Rust (CDP) + MCP `onethy-playwright`
- Navegador Chromium controlado diretamente via **Chrome DevTools Protocol (CDP) em Rust** com streaming ao vivo por WebSocket.
- **MCP `onethy-playwright` sempre ativo** (22 ferramentas integradas para navegação, clique, digitação, captura, avaliação JS e inspeção).
- **Interface minimalista com menu hambúrguer** (100% ícones SVG inline):
  - Barra de abas compacta com criação e fechamento rápido.
  - Omnibox unificada em pílula com indicador HTTPS/globo e estrela de favorito embutida.
  - Barra de favoritos oculta por padrão (alternável no menu).
  - Menu hambúrguer com status ao vivo do MCP, seletor segmentado de viewport (`1280` / `1024` / `Tablet` / `Mobile`), **Screenshot (PNG)**, **Exportar PDF**, **DevTools** (Console, Network, Storage, Snapshot & Eval) com badge de erros, limpeza de cookies/storage e abertura no navegador externo.
  - Inspetor de elementos para enviar seletores diretamente para o chat e banner de intervenção manual (*handoff*).

### TUI Nativa em Rust (`onethy-tui`)
- Construída com `ratatui` + `crossterm` seguindo o visual clássico do OnethyCode.
- Suporte a sessões, troca de modelos, paleta de comandos, renderização de markdown, indicadores de status e recuperação segura caso o servidor desconecte (sem perder o texto digitado).

### Desktop Nativo Tauri v2 (`onethy-desktop`)
- Baseado no **WebView2 nativo do Windows** (zero Electron, binário leve e rápido).
- Ícone na bandeja do sistema (*tray*), notificações nativas, protocolo de deep link `onethycode://`, seletores nativos de pasta/arquivos, abertura no Explorer/VS Code/Cursor/Windows Terminal, suporte a SSH e verificador/downloader de atualizações via GitHub Releases.

### Agentes, Ferramentas e Persistência
- **Loop de agente multi-step** com modos **Autopilot** (execução automática) e **Interativo** (aprovação de permissões).
- **Ferramentas de workspace:** `read_file`, `write_file`, `edit_file`, `list_dir`, `glob`, `grep`, `shell`, `git_status`, `git_diff`, `memory_*` e suporte a servidores MCP externos (stdio/HTTP) e cliente WebSocket.
- **Revert com snapshot real de arquivos** (restaura arquivos modificados/criados no disco para o estado anterior).
- **File watcher em tempo real** (`notify`) emitindo eventos SSE ao alterar arquivos no projeto.
- **Terminal PTY integrado** e **SSH** com leitura automática de `~/.ssh/config`.
- **Automações e agendador** (`in`, `every` e expressões `cron`).
- **Logs estruturados e organizados** com redação automática de segredos, filtro por origem/nível/busca e exportação.
- **Banco local ACID em Rust (`redb`)** e **Global Memory Bank** (`%APPDATA%\onethycode\memory`) com importação de dados legados SQLite.

---

## Arquitetura do Workspace

| Crate / Pasta | Responsabilidade |
| :--- | :--- |
| `crates/onethy-protocol` | Modelos de domínio compartilhados, eventos SSE, schemas v2 de provedores, integrações, sessões e MCP |
| `crates/onethy-storage` | Banco local ACID (`redb`), `config.toml`, Memory Bank, descoberta de customizações e importação SQLite legada |
| `crates/onethy-browser` | Motor CDP nativo em Rust, gerenciamento de abas/viewport, captura PNG/PDF, bookmarks e ferramentas `onethy-playwright` |
| `crates/onethy-tools` | Ferramentas de arquivo, busca, shell, Git, memória, missões/cura e guard de permissões |
| `crates/onethy-providers` | Catálogo de modelos e clientes streaming SSE (OpenAI Chat/Responses, Anthropic, Gemini, OpenRouter) |
| `crates/onethy-core` | Engine de sessão v2, loop de agente, OAuth (Device Flow + PKCE), snapshots, watcher, PTY, SSH, logs, scheduler e updater |
| `crates/onethy-server` | Servidor HTTP/SSE/WebSocket (`axum` + `tokio`), API v2 completa e UI do Navegador Nativo (`browser_ui.html`) |
| `crates/onethy-tui` | Interface de terminal nativa (`ratatui` + `crossterm`) |
| `crates/onethy-cli` | Binário standalone `onethy.exe` (CLI, servidor, TUI e diagnóstico) |
| `crates/onethy-desktop` | Shell Desktop nativo Tauri v2 (`OnethyCode.exe`, WebView2, tray, notificações, deep link) |
| `ui/` | Workspace independente da Web UI (SolidJS + Vite) |

---

## Verificação e Desenvolvimento

```powershell
# Lint rigoroso (zero warnings)
cargo clippy --workspace --all-targets -- -D warnings

# Suíte de testes de todos os crates
cargo test --workspace

# Atualizar apenas a build de desenvolvimento
cargo build -p onethy-cli
```

## Licença

Distribuído sob a licença **MIT**.
