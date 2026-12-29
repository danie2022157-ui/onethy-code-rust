# OnethyCode Browse (Extensão Edge / Chrome)

Extensão Manifest V3 que conecta suas **abas reais** (com logins, cookies e extensões já abertos) ao servidor local do OnethyCode via WebSocket (`ws://127.0.0.1:4097/api/browser/extension/ws`).

## Como instalar no Edge ou Chrome
1. Abra `edge://extensions` (ou `chrome://extensions`).
2. Ative **Modo de desenvolvedor**.
3. Clique em **Carregar sem compactação** (*Load unpacked*).
4. Selecione esta pasta: `extensions/onethy-browse`.
5. Abra o ícone **OnethyCode Browse** na barra e clique em **Reconectar** (se o `onethydev` estiver ativo, ela conecta automaticamente).

## Recursos
- Mantém suas abas do agente organizadas no grupo recolhido **OnethyCode**.
- **Emprestar aba atual**: compartilha a aba ativa com o agente sem precisar copiar cookies ou fazer login novamente.
- Suporta `tabs.list`, `tabs.open`, `navigate`, `snapshot`, `click` e `evaluate` via `/api/browser/extension/command`.
