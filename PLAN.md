# Plano: Paridade de Chat OnethyCode Rust

## Objetivo
Implementar todas as funcionalidades de chat do OpenCode V2 e do OnethyCode antigo
no OnethyCode Rust, em TUI, Desktop e servidor, com foco em paridade real de uso.

## Escopo (inventário)
Baseado na análise do código atual (TUI, servidor, core, desktop).

### Já implementado
- Prompt normal/shell, streaming texto/reasoning, tool notes, permissões inline,
  forms inline, interrupt, histórico, autocomplete, diálogos (sessions/agents/models/
  themes/mcp/customizations/diffs/logs/status/memory/help), fork, compact, undo/redo,
  rename, export/import backend, goals, fusion/auto, autopilot/interactive, agents,
  reasoning effort/variant, thinking, sidebar, mouse scroll.
- Servidor: prompt, command, interrupt, diff, messages, instructions, fork/move,
  shell, synthetic, export/import, forms, compact, revert, context, inbox, env,
  generate, review, permission, voice_session.

### Faltando / parcial
1. Anexos (arquivos/imagens) no prompt — TUI e Desktop.
2. Voice session na UI (TUI/Desktop).
3. Paridade do Desktop (slash commands, diffs, review, compact, undo/redo, fork,
   rename, search, export/share, context, token/cost).
4. Busca end-to-end na UI.
5. Edição/regeneração de mensagem.
6. Permissões granulares de tools.
7. Export/share no TUI (verificar chamadas backend).
8. Tratamento de /goal no TUI.
9. Multi-modal (paste de imagem).

## Fases

### Fase 1 — Anexos e multi-modal (prioridade alta)
- TUI: permitir selecionar arquivos/imagens e enviar em `PromptRequestV2.files`.
- Desktop: upload de arquivo, preview, envio.
- Servidor: já aceita `files`; validar MIME/tamanho e armazenar.
- Testes: envio com anexo e leitura pelo modelo.

### Fase 2 — Desktop parity (prioridade alta)
- Implementar slash commands no Desktop (chamar `/api/session/:id/command`).
- Diffs/review UI (listar + decidir).
- Compact, undo/redo, fork, rename.
- Search UI (workspace + semantic).
- Export/share.
- Context breakdown panel.
- Token/cost display.

### Fase 3 — Voice (prioridade média)
- TUI: comando `/voice` ou botão, integrar `/api/session/:id/voice`.
- Desktop: botão de voz, streaming de áudio, transcrição.

### Fase 4 — Edição/regeneração e permissões (prioridade média)
- Editar mensagem do usuário e regenerar resposta.
- Permissões granulares por tool (allow/deny por tool, não só once/always).

### Fase 5 — Busca e UX (prioridade baixa)
- Busca de sessões/mensagens (já existe backend `search`).
- Export/share no TUI (verificar e completar).
- /goal handling no TUI.

## Critérios de aceite
- Cada feature tem teste de integração ou smoke test no browser/TUI.
- `cargo check` passa para todos os crates afetados.
- Sem regressão nas rotas existentes (testes de descoberta e goal).
- Documentação atualizada (help dialog, README).

## Próximos passos imediatos
1. Implementar Fase 1 (anexos) — TUI + Desktop + servidor.
2. Implementar Fase 2 (Desktop parity) — slash commands primeiro.
3. Validar com testes reais no onethydev.

## Notas
- Manter compatibilidade com protocolo V2 existente.
- Não duplicar lógica: reusar GoalManager, CommandInfoV2 template, etc.
- Caching de descoberta já implementado (30s TTL).