<div align="center">

# OnethyCode

### Engenharia de software com IA — do planejamento ao código verificado.

**Seu workspace open source de desenvolvimento com IA — no aplicativo Desktop nativo, na Web UI e no terminal (CLI/TUI).**

AutoMode & Auto Pensamento · Subagentes paralelos · 29 super-tools enxutas · Navegador GPU Nativo (WebView2 + CDP) · Controle Desktop 100% Nativo · `/grill-me` · Prompt Caching · Auto-Update verificado

[![Licença MIT](https://img.shields.io/badge/Licen%C3%A7a-MIT-C8A45D?style=flat-square)](LICENSE)
[![Versão](https://img.shields.io/github/v/release/danie2022157-ui/onethy-code-rust?style=flat-square&label=Vers%C3%A3o&color=161616)](https://github.com/danie2022157-ui/onethy-code-rust/releases/latest)
[![Interface](https://img.shields.io/badge/Interface-Desktop%20%2B%20Web%20%2B%20TUI%20%2B%20CLI-2563EB?style=flat-square)](#interface-e-comandos)
[![Super-Tools](https://img.shields.io/badge/Super--Tools-29%20(89%2B%20a%C3%A7%C3%B5es)-10B981?style=flat-square)](#3-29-super-tools-enxutas-e-controle-de-permissões)

<a href="https://github.com/danie2022157-ui/onethy-code-rust/releases/latest"><img src="https://img.shields.io/badge/Download-Windows%20x64-C8A45D?style=for-the-badge&logo=windows&logoColor=white" alt="Download OnethyCode para Windows" /></a>
<a href="https://github.com/danie2022157-ui/onethy-code-rust/releases/latest"><img src="https://img.shields.io/github/v/release/danie2022157-ui/onethy-code-rust?style=for-the-badge&label=Release&color=161616" alt="Última release" /></a>

<br /><br />

<img src="docs/screenshots/01-home-workspace.png" width="94%" alt="OnethyCode — Workspace principal com sessões, projetos, customizações e composer inteligente" />

**Planeje. Pesquise. Programe. Navegue. Teste. Revise. Continue.**

[Começar](#comece-em-minutos) · [Capturas de Tela](#galeria-da-interface) · [Funcionalidades](#funcionalidades-em-detalhes) · [Subagentes & AutoMode](#2-automode-omni-fusion-e-auto-pensamento) · [Navegador GPU & Desktop](#4-navegador-gpu-nativo-webview2--cdp-e-controle-desktop) · [Performance](#6-otimizações-de-performance-zero-perda-de-qualidade) · [Arquitetura](#arquitetura-do-sistema) · [Atualizações](#sistema-de-atualizações) · [English](#english-overview)

</div>

> [!NOTE]
> O **OnethyCode** é construído com motor nativo de alta performance (inicialização instantânea, zero Electron, zero Node.js/Bun em tempo de execução) e armazenamento local ACID. Provedores de IA e integrações MCP utilizam suas próprias credenciais e permissões explícitas.

---

## Comece em minutos

### Windows — Instalação rápida (Desktop + Terminal)

**Opção 1 — Comando único no PowerShell (Recomendado)**

Baixa a última release do GitHub, valida a integridade via **SHA-256** (`SHA256SUMS.txt`), instala `OnethyCode.exe`, `onethy.exe` e `web-ui` em `%LOCALAPPDATA%\Programs\OnethyCode\` (com backup/rollback automático), registra o `PATH` do usuário e cria os atalhos no Menu Iniciar e na Área de Trabalho:

```powershell
irm https://raw.githubusercontent.com/danie2022157-ui/onethy-code-rust/main/scripts/install.ps1 | iex
```

Para instalar uma versão específica ou sem abrir o app ao final:

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/danie2022157-ui/onethy-code-rust/main/scripts/install.ps1))) -Version v0.2.0 -NoLaunch
```

**Opção 2 — Download manual nas [Releases](https://github.com/danie2022157-ui/onethy-code-rust/releases/latest)**

1. Baixe `OnethyCode.exe` (Desktop), `onethy.exe` (CLI/Servidor/TUI) e `web-ui.zip`.
2. Extraia tudo para `%LOCALAPPDATA%\Programs\OnethyCode\` (com a pasta `web-ui\` ao lado dos executáveis).
3. Execute `OnethyCode.exe` ou abra o terminal e digite `onethy`.

**Opção 3 — Compilar pelo código-fonte**

```powershell
git clone https://github.com/danie2022157-ui/onethy-code-rust.git
cd onethy-code-rust

# Compilar CLI, Servidor HTTP/SSE e TUI
cargo build --release -p onethy-cli

# Compilar aplicativo Desktop nativo (WebView2)
cargo build --release --manifest-path crates\onethy-desktop\Cargo.toml
```

### Comandos essenciais após instalar

```powershell
onethy                     # Abre a TUI interativa no terminal
onethy desktop             # Abre o aplicativo Desktop de produção
onethy serve --port 4096   # Inicia o servidor HTTP/SSE/WebSocket local
onethy update --check      # Verifica novas versões (SemVer)
onethy update              # Baixa, valida SHA-256 e aplica atualização com rollback
onethy doctor              # Diagnóstico completo do ambiente, modelos e navegador
```

---

## Galeria da Interface

<table>
  <tr>
    <td width="50%" align="center">
      <img src="docs/screenshots/02-chat-session.png" alt="Chat com modelo ativo, nível de pensamento e ferramentas" />
      <br /><sub><strong>Chat Inteligente</strong> — exibe o modelo ativo, nível de pensamento localizado (ex.: <em>Pensamento: Baixo</em>), raciocínio expansível, resumo de ferramentas e contagem de linhas criadas/editadas/excluídas.</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/screenshots/03-context-inspector.png" alt="Inspetor de Contexto na sidebar unificada" />
      <br /><sub><strong>Inspetor de Contexto</strong> — treemap visual, taxa de acerto de cache, gráfico por turno (Adic./Total/Cache) e detalhamento por categoria e regras.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img src="docs/screenshots/04-native-browser.png" alt="Navegador GPU Nativo na sidebar unificada" />
      <br /><sub><strong>Navegador GPU Nativo (WebView2 + CDP Direto)</strong> — renderização acelerada por GPU a 60/120 FPS dentro da sidebar unificada, cursor visual em tempo real estilo Antigravity, DevTools nativo do Chromium, abas/perfis persistentes e 31 ações na super-tool <code>browser</code>.</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/screenshots/05-customizations.png" alt="Hub de Customizações — Agentes, Skills, MCP, Hooks e Plugins" />
      <br /><sub><strong>Hub de Customizações</strong> — gestão centralizada de Agentes, Skills, Servidores MCP, Hooks, Instruções, Plugins, Canvases e Ferramentas.</sub>
    </td>
  </tr>
</table>

---

## Sumário

1. [O que é o OnethyCode?](#o-que-é-o-onethycode)
2. [Visão geral das capacidades](#visão-geral-das-capacidades)
3. [Funcionalidades em detalhes](#funcionalidades-em-detalhes)
4. [Sistema de Subagentes e Orquestração](#sistema-de-subagentes-e-orquestração)
5. [Memória, Contexto e Continuidade](#memória-contexto-e-continuidade)
6. [Produção vs Desenvolvimento (`onethydev`)](#produção-vs-desenvolvimento-onethydev)
7. [Sistema de Atualizações](#sistema-de-atualizações)
8. [Interface e Comandos](#interface-e-comandos)
9. [Arquitetura do Sistema](#arquitetura-do-sistema)
10. [Segurança, Privacidade e Controle](#segurança-privacidade-e-controle)
11. [Qualidade e Testes](#qualidade-e-testes)
12. [Perguntas Frequentes](#perguntas-frequentes)
13. [English Overview](#english-overview)

---

## O que é o OnethyCode?

O **OnethyCode** é um ambiente completo de engenharia de software assistido por IA que une **modelos configuráveis, roteamento inteligente de modelo e esforço de raciocínio, subagentes paralelos, navegador GPU nativo (WebView2 + CDP direto), controle desktop nativo do Windows (Win32 + UI Automation), entrevista `/grill-me`, 29 super-tools enxutas e revisão de código** em uma arquitetura Rust unificada.

Ele apoia o ciclo real de engenharia: **alinhar (`/grill-me`) → planejar → pesquisar → implementar → navegar/testar → controlar desktop → revisar diffs → retomar contexto**.

| Módulo | Responsabilidade |
| :--- | :--- |
| **Omni Fusion (AutoMode)** | Seleção automática de modelo por complexidade/tier e pool configurável (Fusion Matrix) |
| **Auto Pensamento** | Escalonamento dinâmico de esforço de raciocínio (`low` / `medium` / `high` / `xhigh` / `max`) para agentes e subagentes |
| **Subagentes Paralelos** | Delegação concorrente com `JoinSet`, sessões-filhas rastreáveis e limite seguro de profundidade |
| **Navegador GPU Nativo** | WebView2 multi-webview acelerado por GPU (60/120 FPS, 0ms input) + CDP direto + cursor visual em tempo real estilo Antigravity + fallback CEF |
| **Controle Desktop Nativo** | Super-tool `desktop_control` 100% em Rust (Win32 + Windows UI Automation `@eN`, 26 ações, screenshots com visão automática, zero MCP) |
| **Entrevista `/grill-me`** | Modo interativo passo a passo que investiga o código antes de perguntar e alinha o plano completo antes de editar |
| **Performance Zero-Loss** | 29 super-tools (~70% menos tokens de schema), Prompt Caching (Anthropic + OpenAI), pool HTTP/2, ondas paralelas de leitura e range scans no `redb` |
| **Memory Bank & Hooks** | Memória persistente local/global, `AGENTS.md`/`ONETHY.md`/`CLAUDE.md`, Skills (`SKILL.md`), CRUD completo de MCPs e Hooks de ciclo completo |

---

## Visão geral das capacidades

| Área | Funcionalidade | Destaques |
| :--- | :--- | :--- |
| **Desktop & Web UI** | App Desktop nativo (Tauri v2 / WebView2) + Web UI servida localmente | Zero Electron, tray, deep link `onethycode://`, seletores nativos de pasta/arquivo, notificações |
| **Chat & Diffs** | Streaming SSE em tempo real com raciocínio expansível | Exibe **modelo ativo + nível de pensamento** em cada resposta, resumo de **arquivos criados/editados/excluídos** e contagem **`+linhas / -linhas`** |
| **Seletor de Modelos** | Modal compacto com busca, favoritos, recentes e preview lateral | Cartão lateral com provedor, contexto e matriz de capacidades (Imagem, PDF, Áudio, Vídeo, Raciocínio, Ferramentas) + barra de esforço inferior |
| **AutoMode & Auto Pensamento** | Roteamento independente de modelo e esforço no engine | Sincronizado entre Web UI, Desktop, TUI e API; aplicado consistentemente a **agentes principais e subagentes** |
| **Sidebar Unificada** | Painel lateral único integrado à sessão | **Arquivos**, **Contexto** (treemap + gráfico + cache), **Navegador** (CEF), **Revisão Linha a Linha**, **Logs do Sistema**, **`/btw`** e **Terminal PTY** |
| **Navegador GPU Nativo** | WebView2 multi-webview acelerado por GPU + CDP direto (com fallback CEF) | 60/120 FPS nativo, cursor visual em tempo real das ações da IA, abas/perfis persistentes, Element Picker, DevTools nativo e 31 ações em `browser` |
| **Controle Desktop Nativo** | Win32 FFI + Windows UI Automation diretamente no binário Rust | 26 ações (`desktop_control`): screenshots com visão automática, mouse/teclado/atalhos, janelas/processos, árvore UIA `@eN`, clipboard e lotes atômicos — zero MCP |
| **Entrevista `/grill-me`** | Comando nativo no Desktop, Web UI, API e TUI | Explora o codebase primeiro, faz perguntas estruturadas com opções recomendadas e gera o plano alinhado antes de editar |
| **Internacionalização (i18n)** | Idioma global controlado pelas Configurações | Interface principal, badges do chat, cards de subagentes e todos os painéis (Navegador, Contexto, Revisão, Logs, `/btw`) seguem o idioma selecionado ao vivo |
| **TUI Nativa** | Interface de terminal completa (`ratatui` + `crossterm`) | Sessões, `/auto`, `/models`, `/templates`, `/find`, `/pin`, `/tips`, reconexão segura |
| **Auto-Update** | Verificação SemVer, download multi-artefato e apply atômico | Validação **SHA-256** (`SHA256SUMS.txt`), backup/rollback automático, `onethy update` e integração Desktop/Web |

---

## Funcionalidades em detalhes

### 1. Modelos, Provedores e Seletor Inteligente

- **Streaming SSE nativo** via TLS do sistema operacional (`native-tls` / SChannel no Windows):
  - **OpenAI** (Chat Completions e **Responses API**, incluindo OAuth ChatGPT/Codex)
  - **Anthropic** (Claude, com suporte a `thinking.budget_tokens`)
  - **Google Gemini** (com suporte a `thinkingConfig`)
  - **OpenRouter** (incluindo modelos `:free` e fallback automático quando tools não são suportadas)
  - **GitHub Copilot** (Device Flow + sincronização dinâmica de catálogo)
  - **Provedores personalizados e endpoints locais** (Ollama, proxies OpenAI-compatíveis, etc.)
- **Modal de seleção de modelos otimizado**:
  - Busca instantânea, seções de Favoritos, Recentes e por Provedor.
  - **Painel lateral de detalhes** ao passar o mouse: Provedor, janela de Contexto formatada e checklist de capacidades (**Imagem**, **PDF**, **Áudio**, **Vídeo**, **Raciocínio**, **Ferramentas**).
  - **Barra segmentada de esforço** na base (`Low` · `Medium` · `High` · `XHigh` · `Max`) para ajuste imediato.
- **Transparência total no chat**:
  - Cada resposta do assistente exibe o **agente, modelo usado e badge de esforço de pensamento** (no idioma configurado).
  - Alterações de arquivos exibem resumo automático (`arquivos criados · editados · excluídos`) com total **`+N / -M`** e badges por arquivo.

### 2. AutoMode (Omni Fusion) e Auto Pensamento

O roteamento vive centralizado no engine (`crates/onethy-core/src/automode.rs`) e é sincronizado automaticamente via `PATCH /api/config` sempre que alterado na Web UI, Desktop ou TUI:

| AutoMode (Modelo) | Auto Pensamento | Agente Principal | Subagentes |
| :---: | :---: | :--- | :--- |
| **OFF** | **OFF** | Mantém modelo manual + esforço manual exatos | Herdam modelo e esforço exatos do turno pai |
| **OFF** | **ON** | Mantém modelo manual e roteia apenas o esforço pelo prompt | Herdam modelo pai e roteiam esforço pelo prompt do subagente |
| **ON** | **OFF** | Roteia modelo por complexidade/tier/pool, mantém esforço manual | Roteiam modelo pelo prompt do subagente (no pool/tier), mantêm esforço |
| **ON** | **ON** | Roteia **modelo e esforço** dinamicamente por complexidade | Roteiam **modelo e esforço** independentemente por tarefa |

- **Fusion Matrix (Pool de modelos permitidos)**: os modelos permitidos configurados na UI são sincronizados com o backend (`selectedModels`) e respeitados tanto no agente principal quanto nos subagentes.
- **Níveis (Tiers)**: `Auto` (por complexidade), `Efficiency` (rápido/econômico), `Balanced` (uso geral) e `Intelligence` (raciocínio pesado).

### 3. 29 Super-Tools Enxutas e Controle de Permissões

Para maximizar a velocidade e reduzir o consumo fixo de tokens em ~**70%** por turno sem perder nenhuma capacidade, as 89 capacidades nativas foram consolidadas em **29 super-tools enxutas** (com **100% de compatibilidade retroativa** para todos os nomes antigos como `browser_*`, `lsp_*`, `git_*`, `memory_*`, `schedule_*`, `goal_*` e `omni_*`), além de ferramentas dinâmicas de servidores **MCP** conectados:

| Grupo | Super-Tools Expostas |
| :--- | :--- |
| **Arquivos, Mídia & Edição** | `read_file`, `write_file`, `edit_file`, `delete_file`, `patch`, `list_dir`, `glob`, `grep`, `read_media` (imagens com visão automática + PDF/DOCX/XLSX/CSV/SVG) |
| **Execução & Processos** | `shell` (PowerShell UTF-8 + fallback `&&` + `wsl_distro`), `background_task` (`start\|list\|logs\|stop\|stop_all` para servidores dev), `codemode_exec` |
| **Navegador GPU (31 ações)** | `browser` (`open`, `navigate`, `snapshot`, `click`, `fill`, `fill_form`, `press`, `scroll`, `wait`, `screenshot`, `eval`, `console`, `network`, `cookies`, `handoff`, `set_viewport`, `find`, etc.) |
| **Controle Desktop (26 ações)** | `desktop_control` (`status`, `screenshot`, `windows`, `focus_window`, `launch`, `click`, `double_click`, `drag`, `scroll`, `type`, `key`, `hotkey`, `snapshot` UIA `@eN`, `click_ref`, `clipboard`, `batch`, etc.) |
| **Inteligência & Git** | `lsp` (`status\|diagnostics\|hover\|definition\|references`), `semantic_search` (`search\|index`), `git` (`status\|diff\|commit\|checkpoint\|worktree_*`) |
| **Web, Imagem & Orquestração** | `webfetch`, `websearch`, `generate_image`, `subagent`, `question`, `skill`, `todowrite`, `memory`, `schedule`, `goal`, `mcp`, `omni` |

- **Execução contínua garantida**: limite padrão de 120 passos por turno (`max_steps = 120`), flush seguro de tool calls no fim de stream e paginação real (`order=desc` + cursor) preservando o histórico completo.
- **Modos de permissão sincronizados**: **Autopilot** (execução contínua) e **Interativo / Perguntar** (aprovação antes de ações sensíveis).
- **Revert real por snapshot**: arquivos modificados ou criados antes de cada edição são fotografados e podem ser restaurados diretamente.

### 4. Navegador GPU Nativo (WebView2 + CDP) e Controle Desktop

- **Navegador GPU Nativo (`gpu_browser.rs` + `onethy-browser`)**:
  - No Desktop Windows, cada aba roda em um **child WebView2 nativo composto diretamente na GPU (60/120 FPS, 0 ms de latência)** sem streaming de bitmap em canvas, com sincronização instantânea de viewport sobre o WebSocket autenticado (e fallback automático para o motor CEF isolado em modo servidor web puro).
  - **CDP Direto + Acompanhamento Visual estilo Antigravity**: todas as 31 ações da super-tool `browser` operam diretamente na aba viva via `ICoreWebView2::CallDevToolsProtocolMethod`, exibindo borda luminosa, selo *"OnethyCode AI"* e cursor/clique animado em tempo real enquanto a IA navega.
  - **Colaboração Humano + Agente**: abas persistentes (mantendo seus logins salvos) e anônimas, perfis isolados, `handoff` para login/2FA/CAPTCHA, Element Picker, viewport responsivo (`Desktop`/`Tablet`/`Mobile`) e DevTools nativo do Chromium.
- **Controle Desktop 100% Nativo (`desktop_control.rs`)**:
  - Implementado inteiramente em Rust com Win32 FFI + Windows UI Automation (`@e1..@eN`), sem depender de MCP ou `agent-desktop`.
  - Screenshots capturados via `desktop_control` (e `browser` / `read_media`) são automaticamente anexados como blocos de visão para modelos multimodais.

### 5. Customizações, `/grill-me`, Skills, MCP e Hooks

- **Entrevista técnica `/grill-me`**: disponível no chat, API e TUI; faz a IA inspecionar o código antes de perguntar, conduzir uma entrevista estruturada com opções recomendadas via `question` e só editar após aprovação explícita do plano alinhado.
- **Instruções de projeto e globais**: `AGENTS.md`, `ONETHY.md`, `CLAUDE.md` e instruções globais são injetados automaticamente no prompt do sistema a cada turno.
- **Auto-load de Skills (`SKILL.md`)**: skills compatíveis com a intenção do prompt entram automaticamente no contexto (top 3 relevantes).
- **Ciclo completo de Hooks (`hooks_runtime.rs`)**: `before_prompt`, `before_tool` (bloqueio real via `exit 2` ou `{"block": true}`), `after_tool` e `after_prompt`, com cache por turno e botão **Testar Hook** na UI.
- **CRUD completo de servidores MCP (stdio e HTTP)**: adicione, edite, teste saúde (timeout 10s) e remova servidores MCP diretamente pela interface de Customizações.

### 6. Otimizações de Performance (Zero Perda de Qualidade)

1. **Prompt Caching nativo**: breakpoints `cache_control: { "type": "ephemeral" }` automáticos no Anthropic (system prompt + último schema de tool + turno atual) e `prompt_cache_key` estável por sessão na OpenAI — reduzindo latência (TTFT) em 50–80% e custo em até 90% em tarefas multi-step.
2. **Pool HTTP/TLS global + HTTP/2**: cliente `reqwest` compartilhado (`OnceLock`) com `tcp_nodelay` e keep-alive elimina handshakes TLS repetidos entre passos.
3. **Execução paralela em ondas de leitura**: múltiplas chamadas somente-leitura no mesmo passo (`read_file`, `grep`, `glob`, `list_dir`, `lsp`, `webfetch`, `websearch`, `git status/diff`, etc.) rodam simultaneamente via `join_all`, mantendo ferramentas de escrita/shell/browser/desktop estritamente sequenciais.
4. **Loop de motor enxuto**: reutilização direta do `ToolRegistry`, checagem `requires_approval` em O(log N) sem serializar schemas e cache de hooks por turno.
5. **Range scans no `redb`**: leitura, upsert, truncamento e remoção de mensagens por faixa de prefixo da sessão sem varredura completa da tabela.

### 7. Idioma Global (Configurações)

Toda a interface — incluindo a Web UI principal, o badge de esforço de pensamento no chat, os cards de subagentes, os resumos de diff, as guias da sidebar e os 5 painéis embutidos (**Navegador**, **Contexto**, **Revisão de Código**, **Logs do Sistema** e **`/btw`**) — sincroniza automaticamente com o idioma escolhido em **Configurações** (`oc_locale`), atualizando ao vivo sem precisar recarregar.

---

## Sistema de Subagentes e Orquestração

Quando o agente principal precisa investigar múltiplas frentes ou delegar subtarefas especializadas, ele invoca a ferramenta `subagent`:

```mermaid
flowchart TD
    U[Prompt do Usuário] --> P[Agente Principal · Sessão Pai]
    P --> D{Múltiplos subagentes no mesmo passo?}
    D -->|Sim| PAR[Dispatch Paralelo via tokio::JoinSet]
    D -->|Não| SEQ[Execução Direta]
    PAR --> R1[Subagente 1 · Sessão-Filha]
    PAR --> R2[Subagente 2 · Sessão-Filha]
    SEQ --> R1
    R1 --> AM[AutoMode / Auto Pensamento por prompt da tarefa]
    R2 --> AM
    AM --> CARD[Card em tempo real no Chat: Agente · Tarefa · Modelo · Pensamento · Status]
    CARD --> RET[Retorno consolidado ao Agente Principal]
```

- **Isolamento em sessão-filha real (`parent_id`)**: cada subagente cria sua própria sessão rastreável no armazenamento local, com histórico próprio, acesso às ferramentas de workspace/navegador/MCP e hooks ativos.
- **Fan-out paralelo real**: múltiplas chamadas `subagent` no mesmo passo são executadas simultaneamente via `tokio::task::JoinSet`.
- **Guarda de profundidade (`MAX_SUBAGENT_DEPTH = 2`)**: impede recursão infinita permitindo subagentes auxiliares controlados.
- **Card transparente no chat**: exibe em tempo real `{Agente} · {Tarefa}` junto com `{Modelo} · {Pensamento} · {status}`.

---

## Memória, Contexto e Continuidade

- **Inspetor de Contexto**: mostra uso percentual da janela de contexto, taxa de acerto de cache, treemap interativo, gráfico por mensagem (`Adic.` / `Total` / `Cache`), breakdown detalhado e exportação em JSON bruto.
- **Memory Bank local**:
  - Por projeto: `<projeto>/.omnicode/memory-bank/` (`project-brief.md`, `system-patterns.md`, `tech-context.md`, `active-context.md`).
  - Global do usuário: `%APPDATA%\onethycode\memory\`.
- **Sessões `/btw`**: perguntas rápidas paralelas sobre a conversa atual sem poluir o histórico principal da sessão.
- **Armazenamento ACID em `redb`** com importação automática de dados legados (`onethy import-legacy`).

---

## Produção vs Desenvolvimento (`onethydev`)

Os ambientes de produção e desenvolvimento ficam completamente isolados:

| Ambiente | Como abrir | Porta | Pasta de dados |
| :--- | :--- | :---: | :--- |
| **Produção** | Atalho **OnethyCode** / `OnethyCode.exe` / `onethy` | `4096` | `%APPDATA%\onethycode` |
| **Desenvolvimento** | `onethydev` | `4097` | `%LOCALAPPDATA%\onethycode-dev` |

Para instalar o shim `onethydev` no Windows:

```powershell
.\scripts\onethydev.ps1 install
```

| Subcomando `onethydev` | O que faz |
| :--- | :--- |
| `onethydev` | Compila debug, abre o shell Desktop dev na porta `4097` e ativa hot-reload automático |
| `onethydev tui` | Compila incrementalmente e abre a TUI em modo dev |
| `onethydev ui` | Sobe backend + Vite HMR para desenvolver a Web UI |
| `onethydev sync` | Compila `ui/packages/app` e sincroniza para `web-ui/` |
| `onethydev logs` / `doctor` | Acompanha logs estruturados ou executa diagnóstico |

---

## Sistema de Atualizações

O sistema de atualização do OnethyCode suporta **verificação SemVer real**, **validação de integridade SHA-256**, **staging multi-artefato** (`OnethyCode.exe`, `onethy.exe`, `web-ui.zip`) e **aplicação atômica com backup e rollback**:

- **Pelo terminal (CLI)**:
  ```powershell
  onethy update --check      # Consulta a última release sem baixar
  onethy update              # Baixa, valida SHA-256, substitui com backup e reinicia
  onethy update --no-restart # Aplica a atualização sem reabrir o Desktop automaticamente
  ```
- **Pelo aplicativo Desktop / Web UI**:
  - `GET /api/experimental/desktop/check-updates` — compara versão atual vs última release no GitHub (SemVer estrito, sem falsos alertas de downgrade) e retorna release notes e lista de artefatos.
  - `POST /api/experimental/desktop/download-update` — baixa os artefatos em `%LOCALAPPDATA%\onethycode\updates\<tag>\` e valida todos os hashes contra `SHA256SUMS.txt`.
  - `POST /api/experimental/desktop/apply-update` — realiza backup `.bak`, substitui os binários e `web-ui\` com rollback automático em caso de erro e reinicia o aplicativo.

---

## Interface e Comandos

### Comandos da CLI (`onethy`)

```powershell
onethy                                   # Abre a TUI nativa
onethy desktop                           # Abre o aplicativo Desktop
onethy serve --host 127.0.0.1 --port 4096 # Sobe servidor HTTP/SSE/WebSocket
onethy run "explique este projeto"       # Execução headless de um prompt
onethy update [--check] [--no-restart]   # Verifica e aplica atualizações
onethy browser status                    # Estado do motor CEF nativo
onethy browser install                   # Baixa/provisiona o motor CEF
onethy agents list                       # Lista agentes configurados
onethy skills list                       # Lista skills descobertas
onethy memory list                       # Lista arquivos do Memory Bank
onethy logs --follow                     # Acompanha logs em tempo real
onethy service status                    # Estado do serviço em segundo plano
onethy doctor                            # Diagnóstico completo do sistema
```

### Comandos na TUI

| Comando | Finalidade |
| :--- | :--- |
| `/help` ou `?` | Lista comandos e atalhos disponíveis |
| `/models` | Seleciona provedor, modelo e esforço de raciocínio |
| `/auto` | Liga/desliga AutoMode (Omni Fusion) e alterna tier |
| `/sessions` | Lista, retoma e gerencia sessões (com `/pin` para fixar) |
| `/find <texto>` | Busca em todas as sessões salvas |
| `/grill-me` | Inicia entrevista interativa de alinhamento de plano/arquitetura antes de editar |
| `/templates` | Prompts prontos (bug, feature, review, explain, test, refactor) |
| `/tips` | Dicas rápidas de produtividade |

---

## Arquitetura do Sistema

```mermaid
flowchart TD
    U[Desenvolvedor] --> DESK[Desktop Tauri v2 / WebView2]
    U --> WEB[Web UI SolidJS]
    U --> TUI[TUI Nativa Ratatui]
    U --> CLI[CLI onethy]
    DESK --> SRV[Servidor HTTP / SSE / WS · Axum]
    WEB --> SRV
    TUI --> SRV
    CLI --> CORE[OnethyEngine · Core]
    SRV --> CORE
    CORE --> AUTO[AutoMode & Auto Pensamento]
    CORE --> SUB[Subagentes Paralelos · JoinSet]
    CORE --> PROV[Provedores SSE + Prompt Caching + HTTP/2]
    CORE --> TOOLS[29 Super-Tools Enxutas + Desktop Win32 + MCP + Hooks]
    CORE --> STORE[Armazenamento ACID redb Range-Scan + Memory Bank]
    TOOLS --> GPU[Navegador GPU WebView2 + CDP Direto / Fallback CEF]
    CORE --> UPD[Auto-Updater · SemVer + SHA-256 + Rollback]
```

### Estrutura do Workspace

| Crate / Pasta | Responsabilidade |
| :--- | :--- |
| `crates/onethy-protocol` | Schemas v2, eventos SSE, tipos de sessão, provedores, AutoMode e MCP |
| `crates/onethy-storage` | Banco ACID (`redb` com range scans), `config.toml`, Memory Bank, descoberta de customizações e importação legada |
| `crates/onethy-browser` | Runtime de navegador, CDP, overlay visual do agente, abas/perfis, permissões e backend CEF fallback |
| `crates/onethy-tools` | 29 super-tools enxutas (89+ ações com aliases retroativos), `desktop_control` Win32+UIA, `background_task`, `read_media` e `browser` |
| `crates/onethy-providers` | Catálogo dinâmico, pool HTTP/2 compartilhado, Prompt Caching nativo (Anthropic/OpenAI) e streaming SSE com raciocínio |
| `crates/onethy-core` | Engine de sessão v2, ondas paralelas de leitura, subagentes paralelos, AutoMode/Auto Pensamento, LSP, OAuth, snapshots, hooks, PTY, SSH e updater |
| `crates/onethy-server` | Servidor HTTP/SSE/WebSocket (`axum`), paginação `order=desc`/cursor, Browser Gateway e painéis embutidos |
| `crates/onethy-tui` | Interface de terminal nativa (`ratatui` + `crossterm`) |
| `crates/onethy-cli` | Binário standalone `onethy.exe` |
| `crates/onethy-desktop` | Aplicativo Desktop nativo Tauri v2 (`OnethyCode.exe`) + `WebView2GpuBackend` multi-webview |
| `ui/` | Código-fonte da Web UI (SolidJS + Vite) |
| `scripts/` | `install.ps1` (instalador produção com SHA-256) e `onethydev.ps1` (ambiente dev isolado) |

---

## Segurança, Privacidade e Controle

1. **Permissões explícitas**: modo Interativo solicita aprovação para ações sensíveis; Autopilot pode ser alternado por projeto ou globalmente.
2. **Redação automática de segredos**: chaves de API e tokens são redigidos nos logs estruturados e na exportação de customizações.
3. **Verificação de integridade**: downloads de atualização e do motor CEF são validados por SHA-256 antes da aplicação.
4. **Isolamento de diretórios**: produção (`%APPDATA%\onethycode`) e desenvolvimento (`%LOCALAPPDATA%\onethycode-dev`) nunca compartilham banco de dados nem perfis de navegador.
5. **Hooks com bloqueio seguro**: hooks `before_tool` podem vetar chamadas de ferramenta antes da execução.

---

## Qualidade e Testes

```powershell
# Lint rigoroso (zero warnings em todos os alvos)
cargo clippy --workspace --all-targets -- -D warnings

# Suíte de testes do workspace
cargo test --workspace
```

---

## Perguntas Frequentes

<details>
<summary><strong>O OnethyCode precisa de Node.js, Bun ou Electron para rodar?</strong></summary>

Não. A instalação de produção utiliza apenas executáveis nativos (`OnethyCode.exe` e `onethy.exe`) + `web-ui` estática. O Desktop usa o WebView2 nativo do Windows.

</details>

<details>
<summary><strong>O AutoMode e o Auto Pensamento funcionam também para subagentes?</strong></summary>

Sim. Quando ativados, tanto o agente principal quanto cada subagente roteiam modelo (respeitando o tier e o pool da Fusion Matrix) e/ou esforço de raciocínio de acordo com a complexidade da própria tarefa. Quando desativados, o modelo e o esforço selecionados manualmente são preservados sem alteração.

</details>

<details>
<summary><strong>Como o Navegador Nativo funciona sem consumir memória o tempo todo?</strong></summary>

O motor CEF só é iniciado quando você abre a primeira aba ou quando o agente invoca uma ferramenta `browser_*`. Antes disso, o consumo é zero.

</details>

<details>
<summary><strong>Como atualizar o OnethyCode?</strong></summary>

Execute `onethy update` no terminal ou use o verificador de atualizações no aplicativo. Ele compara versões por SemVer, valida os arquivos com `SHA256SUMS.txt`, faz backup antes de substituir e reverte automaticamente se algo falhar.

</details>

---

## English Overview

**OnethyCode** is an open-source, native AI software engineering workspace spanning a lightweight **Tauri v2 Desktop app**, **Web UI**, **Terminal TUI**, and **CLI** — with zero Electron and zero Node.js/Bun runtime overhead.

**Highlights:**
- **AutoMode (Omni Fusion) & Auto Thinking**: independent model routing (with configurable Fusion Matrix pool & tiers) and dynamic reasoning effort routing (`low` / `medium` / `high` / `xhigh` / `max`) across both main agents and parallel subagents.
- **Chat Transparency**: every assistant reply displays the active model and localized reasoning effort badge; file edits show created/edited/deleted counts with `+additions / -deletions`.
- **29 Compact Super-Tools (~70% Lower Prompt Overhead) + Native Windows Desktop Control**: 89+ capabilities consolidated into 29 lean super-tools (`browser`, `desktop_control`, `lsp`, `git`, `memory`, `schedule`, `goal`, `mcp`, `omni`, `background_task`, `read_media`, etc.) with 100% backwards-compatible legacy aliases, pure Rust Win32 + UI Automation (`@eN`) desktop control (zero MCP), real file-snapshot revert, full MCP CRUD, `/grill-me` design interviews, and full hooks lifecycle.
- **Native GPU Browser (WebView2 + Direct CDP)**: hardware-accelerated 60/120 FPS multi-webview browser inside the unified right sidebar with real-time Antigravity-style visual AI cursor overlay, persistent login profiles, human-in-the-loop handoff, Element Picker, responsive viewports, and native Chromium DevTools (with isolated CEF fallback for standalone web mode).
- **Zero-Loss Performance Engine**: native Anthropic & OpenAI Prompt Caching, shared HTTP/2 connection pool, parallel read-only tool waves (`join_all`), continuous multi-step execution (`max_steps = 120`), and `redb` prefix range scans.
- **Verified Auto-Updater**: strict SemVer checks, multi-asset download (`OnethyCode.exe`, `onethy.exe`, `web-ui.zip`), `SHA256SUMS.txt` verification, backup/rollback atomic apply, and `onethy update`.
- **Live Settings Localization**: full UI, chat metadata, and all embedded panels dynamically follow the language configured in Settings.

**Quick Install (Windows PowerShell):**

```powershell
irm https://raw.githubusercontent.com/danie2022157-ui/onethy-code-rust/main/scripts/install.ps1 | iex
```

---

<div align="center">

**OnethyCode — desenvolva com mais contexto, ferramentas e controle.**

Licença [MIT](LICENSE) · [Releases](https://github.com/danie2022157-ui/onethy-code-rust/releases) · [Issues](https://github.com/danie2022157-ui/onethy-code-rust/issues)

</div>
