const DEFAULT_WS = "ws://127.0.0.1:4097/api/browser/extension/ws";
const dot = document.getElementById("dot");
const statusEl = document.getElementById("status");
const wsInput = document.getElementById("wsUrl");
const msgEl = document.getElementById("msg");

function refresh() {
  chrome.storage.local.get({ connected: false, wsUrl: DEFAULT_WS }, (res) => {
    const on = Boolean(res.connected);
    dot.classList.toggle("on", on);
    statusEl.textContent = on ? "Conectado" : "Desconectado";
    wsInput.value = res.wsUrl || DEFAULT_WS;
  });
}

document.getElementById("btnLend").onclick = () => {
  chrome.runtime.sendMessage({ type: "lend-current" }, (res) => {
    msgEl.textContent = res?.ok ? `Aba compartilhada: ${res.title}` : "Nenhuma aba ativa encontrada.";
  });
};

document.getElementById("btnReconnect").onclick = () => {
  chrome.storage.local.set({ wsUrl: wsInput.value.trim() || DEFAULT_WS }, () => {
    chrome.runtime.sendMessage({ type: "reconnect" }, () => {
      msgEl.textContent = "Reconectando...";
      setTimeout(refresh, 700);
    });
  });
};

refresh();
