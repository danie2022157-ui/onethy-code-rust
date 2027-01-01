<div align="center">

# OnethyCode

### Engenharia de software com IA — do planejamento ao código verificado.

**Seu workspace open source de desenvolvimento com IA — no aplicativo Desktop nativo, na Web UI e no terminal (CLI/TUI).**

AutoMode & Auto Pensamento · Subagentes paralelos · 85 ferramentas nativas · Navegador CEF integrado · Inspetor de Contexto · Revisão de Código · Customizações & Hooks · Auto-Update verificado

[![Licença MIT](https://img.shields.io/badge/Licen%C3%A7a-MIT-C8A45D?style=flat-square)](LICENSE)
[![Versão](https://img.shields.io/github/v/release/danie2022157-ui/onethy-code-rust?style=flat-square&label=Vers%C3%A3o&color=161616)](https://github.com/danie2022157-ui/onethy-code-rust/releases/latest)
[![Interface](https://img.shields.io/badge/Interface-Desktop%20%2B%20Web%20%2B%20TUI%20%2B%20CLI-2563EB?style=flat-square)](#interface-e-comandos)
[![Ferramentas](https://img.shields.io/badge/Ferramentas%20Nativas-85-10B981?style=flat-square)](#3-85-ferramentas-nativas-e-controle-de-permissões)

<a href="https://github.com/danie2022157-ui/onethy-code-rust/releases/latest"><img src="https://img.shields.io/badge/Download-Windows%20x64-C8A45D?style=for-the-badge&logo=windows&logoColor=white" alt="Download OnethyCode para Windows" /></a>
<a href="https://github.com/danie2022157-ui/onethy-code-rust/releases/latest"><img src="https://img.shields.io/github/v/release/danie2022157-ui/onethy-code-rust?style=for-the-badge&label=Release&color=161616" alt="Última release" /></a>

<br /><br />

<img src="docs/screenshots/01-home-workspace.png" width="94%" alt="OnethyCode — Workspace principal com sessões, projetos, customizações e composer inteligente" />

**Planeje. Pesquise. Programe. Navegue. Teste. Revise. Continue.**

[Começar](#comece-em-minutos) · [Capturas de Tela](#galeria-da-interface) · [Funcionalidades](#funcionalidades-em-detalhes) · [Subagentes & AutoMode](#2-automode-omni-fusion-e-auto-pensamento) · [Navegador Nativo](#4-navegador-nativo-integrado-browser-engine-cef) · [Arquitetura](#arquitetura-do-sistema) · [Atualizações](#sistema-de-atualizações) · [English](#english-overview)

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
      <img src="docs/screenshots/04-native-browser.png" alt="Navegador Nativo CEF na sidebar unificada" />
      <br /><sub><strong>Navegador Nativo CEF</strong> — motor isolado sob demanda dentro da sidebar unificada, com abas, perfil anônimo, viewport responsivo, DevTools, seletor de elementos e 31 ferramentas de agente.</sub>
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

O **OnethyCode** é um ambiente completo de engenharia de software assistido por IA que une **modelos configuráveis, roteamento inteligente de modelo e esforço de raciocínio, subagentes paralelos, navegador nativo CEF, ferramentas locais e revisão de código** em uma arquitetura unificada.

Ele apoia o ciclo real de engenharia: **entender o projeto → planejar → pesquisar → implementar → navegar/testar → revisar diffs → retomar contexto**.

| Módulo | Responsabilidade |
| :--- | :--- |
| **Omni Fusion (AutoMode)** | Seleção automática de modelo por complexidade/tier e pool configurável (Fusion Matrix) |
| **Auto Pensamento** | Escalonamento dinâmico de esforço de raciocínio (`low` / `medium` / `high` / `xhigh` / `max`) para agentes e subagentes |
| **Subagentes Paralelos** | Delegação concorrente com `JoinSet`, sessões-filhas rastreáveis e limite seguro de profundidade |
| **OnethyCode Browser Engine** | Motor CEF nativo isolado, WebSocket binário + WebGL, 31 ferramentas `browser_*`, handoff humano e DevTools |
| **Memory Bank** | Memória persistente local por projeto (`.omnicode/memory-bank/`) e global do usuário |
| **Omni Mission & Heal** | Grafo de tarefas com dependências, diagnóstico de erros e ciclos controlados de correção |
| **Customizações & Hooks** | Descoberta automática de `AGENTS.md`/`ONETHY.md`/`CLAUDE.md`, Skills (`SKILL.md`), Agentes, MCPs e Hooks de ciclo completo |

---

## Visão geral das capacidades

| Área | Funcionalidade | Destaques |
| :--- | :--- | :--- |
| **Desktop & Web UI** | App Desktop nativo (Tauri v2 / WebView2) + Web UI servida localmente | Zero Electron, tray, deep link `onethycode://`, seletores nativos de pasta/arquivo, notificações |
| **Chat & Diffs** | Streaming SSE em tempo real com raciocínio expansível | Exibe **modelo ativo + nível de pensamento** em cada resposta, resumo de **arquivos criados/editados/excluídos** e contagem **`+linhas / -linhas`** |
| **Seletor de Modelos** | Modal compacto com busca, favoritos, recentes e preview lateral | Cartão lateral com provedor, contexto e matriz de capacidades (Imagem, PDF, Áudio, Vídeo, Raciocínio, Ferramentas) + barra de esforço inferior |
| **AutoMode & Auto Pensamento** | Roteamento independente de modelo e esforço no engine | Sincronizado entre Web UI, Desktop, TUI e API; aplicado consistentemente a **agentes principais e subagentes** |
| **Sidebar Unificada** | Painel lateral único integrado à sessão | **Arquivos**, **Contexto** (treemap + gráfico + cache), **Navegador** (CEF), **Revisão Linha a Linha**, **Logs do Sistema**, **`/btw`** e **Terminal PTY** |
| **Navegador Nativo CEF** | Motor Chromium/CEF dedicado sob demanda | Zero RAM até abrir aba, zero-copy BGRA + WebGL, abas persistentes/anônimas, perfis, Element Picker, DevTools e 31 tools `browser_*` |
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

### 3. 85 Ferramentas Nativas e Controle de Permissões

O catálogo nativo registra **85 ferramentas** (13 base + 31 estendidas + 10 avançadas + 31 de navegador), além de ferramentas dinâmicas de servidores **MCP** conectados:

| Grupo | Exemplos de Ferramentas |
| :--- | :--- |
| **Arquivos & Edição** | `read_file`, `write_file`, `edit_file`, `delete_file`, `apply_patch`, `list_dir`, `glob`, `grep`, `file_diff` |
| **Execução & Sistema** | `shell`, `todo`, `question`, `schedule`, `desktop_control` |
| **Web & Mídia** | `webfetch`, `websearch`, `generate_image` |
| **Delegação & Missões** | `subagent`, `omni_mission`, `omni_bus` |
| **Engenharia & Git** | `git_status`, `git_diff`, `omni_checkpoint`, `omni_commit`, `omni_intelligence`, `omni_heal` |
| **Memória & Extensões** | `memory_*`, `omni_memory`, `skill`, `omni_mcp`, `mcp_resource` |
| **Navegador CEF (31)** | `browser_navigate`, `browser_snapshot`, `browser_click`, `browser_fill`, `browser_type`, `browser_press`, `browser_select`, `browser_hover`, `browser_drag`, `browser_scroll`, `browser_wait_for`, `browser_dialog`, `browser_upload`, `browser_eval`, `browser_tabs`, `browser_handoff`, `browser_take_screenshot`, `browser_screenshot_diff`, `browser_pdf`, `browser_network`, `browser_console`, `browser_emulate`, `browser_recording`, `browser_demonstrate`, etc. |

- **Modos de permissão sincronizados**: **Autopilot** (execução contínua) e **Interativo / Perguntar** (aprovação antes de ações sensíveis).
- **Revert real por snapshot**: arquivos modificados ou criados antes de cada edição são fotografados e podem ser restaurados diretamente.

### 4. Navegador Nativo Integrado (Browser Engine CEF)

O navegador do OnethyCode usa um **motor CEF isolado** (`crates/onethy-browser`) servido via Gateway WebSocket binário (`browser_gateway.rs`) diretamente na sidebar unificada:

- **Inicialização sob demanda (lazy)**: zero consumo de RAM/CPU até abrir uma aba.
- **Renderização acelerada**: frames `BGRA8` zero-copy renderizados via **WebGL GPU shader**, coalescimento de mouse/scroll a 60 Hz (`requestAnimationFrame`) e ack imediato de frames.
- **Colaboração Humano + Agente**:
  - Abas persistentes e anônimas, múltiplos perfis isolados, favoritos, histórico e detecção de portas locais.
  - **Handoff interativo (`browser_handoff`)**: o agente pausa para login, 2FA ou CAPTCHA e retoma quando você confirma.
  - **Seletor de Elementos (Element Picker)**: clique em qualquer componente da página e envie um comentário contextualizado direto para o chat.
  - **DevTools embutido**: Console, Network e Cookies/Storage em tempo real.
  - **Viewport responsivo**: alternância em 1 clique entre `Desktop`, `Tablet 768px` e `Mobile 390px`.

### 5. Customizações, Instruções, Skills, MCP e Hooks

- **Instruções de projeto e globais**: `AGENTS.md`, `ONETHY.md`, `CLAUDE.md` e instruções globais são injetados automaticamente no prompt do sistema a cada turno.
- **Auto-load de Skills (`SKILL.md`)**: skills compatíveis com a intenção do prompt entram automaticamente no contexto (top 3 relevantes).
- **Ciclo completo de Hooks (`hooks_runtime.rs`)**:
  - `before_prompt` (`UserPromptSubmit`)
  - `before_tool` (`PreToolUse` — suporta bloqueio real via `exit 2` ou `{"block": true}` e filtro por ferramenta via matcher regex/pipe)
  - `after_tool` (`PostToolUse`)
  - `after_prompt` (`Stop`)
  - Botão **Testar Hook** direto na UI (`POST /api/hooks/test`).
- **Servidores MCP (stdio e HTTP)** com teste de saúde, timeout de 10s, descoberta de tools e recursos.
- **Diagnóstico de erros visível**: arquivos de agente/skill/instrução com erro de sintaxe aparecem listados em `GET /api/customizations/errors`.

### 6. Idioma Global (Configurações)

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
    CORE --> PROV[Provedores SSE · OpenAI / Anthropic / Gemini / OpenRouter / Copilot]
    CORE --> TOOLS[85 Ferramentas Nativas + MCP + Hooks]
    CORE --> STORE[Armazenamento ACID redb + Memory Bank]
    TOOLS --> CEF[Browser Engine CEF · Gateway WS Binário]
    CORE --> UPD[Auto-Updater · SemVer + SHA-256 + Rollback]
```

### Estrutura do Workspace

| Crate / Pasta | Responsabilidade |
| :--- | :--- |
| `crates/onethy-protocol` | Schemas v2, eventos SSE, tipos de sessão, provedores, AutoMode e MCP |
| `crates/onethy-storage` | Banco ACID (`redb`), `config.toml`, Memory Bank, descoberta de customizações e importação legada |
| `crates/onethy-browser` | Motor nativo CEF, CDP, sessões/abas/perfis, permissões, frames BGRA e provisionamento |
| `crates/onethy-tools` | 85 ferramentas nativas (workspace, shell, Git, memória, missões, 31 tools de navegador) e permissões |
| `crates/onethy-providers` | Catálogo dinâmico e clientes streaming SSE com parâmetros de esforço de raciocínio por provedor |
| `crates/onethy-core` | Engine de sessão v2, subagentes paralelos, AutoMode/Auto Pensamento, OAuth, snapshots, hooks, PTY, SSH, logs, scheduler e updater |
| `crates/onethy-server` | Servidor HTTP/SSE/WebSocket (`axum`), Browser Gateway, painéis embutidos (Navegador, Contexto, Revisão, Logs, `/btw`) |
| `crates/onethy-tui` | Interface de terminal nativa (`ratatui` + `crossterm`) |
| `crates/onethy-cli` | Binário standalone `onethy.exe` |
| `crates/onethy-desktop` | Aplicativo Desktop nativo Tauri v2 (`OnethyCode.exe`) |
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
- **85 Native Tools + MCP + Full Hooks Lifecycle**: workspace editing with real file-snapshot revert, shell/PTY, Git, Memory Bank, `AGENTS.md`/`ONETHY.md`/`CLAUDE.md` auto-injection, `SKILL.md` auto-loading, and `before_prompt` / `before_tool` (blocking) / `after_tool` / `after_prompt` hooks.
- **Integrated Native CEF Browser**: lazy-started isolated CEF engine with WebGL GPU rendering, 31 `browser_*` agent tools, human-in-the-loop handoff, Element Picker, responsive viewports, and DevTools inside the unified right sidebar.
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
