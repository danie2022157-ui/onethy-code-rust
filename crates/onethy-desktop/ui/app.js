(() => {
  let apiBase = "";
  let currentSessionId = null;
  let permissionMode = "autopilot";
  let providers = [];
  let streamingText = "";
  let activePermission = null;
  let activeTerminalId = null;
  let termSocket = null;

  const els = {
    sessions: document.getElementById("sessions-list"),
    memories: document.getElementById("memory-list"),
    messages: document.getElementById("messages"),
    agentSelect: document.getElementById("agent-select"),
    providerSelect: document.getElementById("provider-select"),
    modelInput: document.getElementById("model-input"),
    effortSelect: document.getElementById("effort-select"),
    modeToggle: document.getElementById("mode-toggle"),
    healthBadge: document.getElementById("health-badge"),
    promptInput: document.getElementById("prompt-input"),
    sendBtn: document.getElementById("send-btn"),
    newSessionBtn: document.getElementById("new-session-btn"),
    newMemoryBtn: document.getElementById("new-memory-btn"),
    permBanner: document.getElementById("permission-banner"),
    permSummary: document.getElementById("permission-summary"),
    permOnce: document.getElementById("perm-once"),
    permAlways: document.getElementById("perm-always"),
    permDeny: document.getElementById("perm-deny"),
    terminalToggle: document.getElementById("terminal-toggle"),
    terminalDrawer: document.getElementById("terminal-drawer"),
    terminalClose: document.getElementById("terminal-close"),
    terminalNew: document.getElementById("terminal-new"),
    terminalOutput: document.getElementById("terminal-output"),
    terminalCmd: document.getElementById("terminal-cmd"),
    browserToggle: document.getElementById("browser-toggle"),
    browserDrawer: document.getElementById("browser-drawer"),
    browserClose: document.getElementById("browser-close"),
    browserBadge: document.getElementById("browser-badge"),
    browserUrl: document.getElementById("browser-url"),
    browserGo: document.getElementById("browser-go"),
    browserSnap: document.getElementById("browser-snap"),
    browserShot: document.getElementById("browser-shot"),
    browserOutput: document.getElementById("browser-output"),
    modal: document.getElementById("modal"),
    modalTitle: document.getElementById("modal-title"),
    modalBody: document.getElementById("modal-body"),
    modalClose: document.getElementById("modal-close"),
  };

  async function resolveApiBase() {
    if (window.__TAURI__?.core?.invoke) {
      apiBase = await window.__TAURI__.core.invoke("get_server_url");
    } else {
      apiBase = window.location.origin;
    }
  }

  async function api(path, options) {
    const res = await fetch(`${apiBase}${path}`, {
      headers: { "Content-Type": "application/json" },
      ...options,
    });
    if (!res.ok) {
      const err = await res.json().catch(() => ({ error: `HTTP ${res.status}` }));
      throw new Error(err.error || `HTTP ${res.status}`);
    }
    if (res.status === 204) return null;
    return res.json();
  }

  function renderMode() {
    const isAuto = permissionMode === "autopilot";
    els.modeToggle.textContent = isAuto ? "Autopilot" : "Interativo";
    els.modeToggle.className = `btn ${isAuto ? "mode-autopilot" : "mode-interactive"}`;
  }

  function renderPermissionBanner(perm) {
    activePermission = perm;
    if (!perm) {
      els.permBanner.classList.add("hidden");
      return;
    }
    els.permSummary.textContent = `Aprovação solicitada: ${perm.tool} ${JSON.stringify(perm.args)}`;
    els.permBanner.classList.remove("hidden");
  }

  async function loadAgents() {
    const agents = await api("/api/agents");
    els.agentSelect.innerHTML = "";
    for (const a of agents) {
      const opt = document.createElement("option");
      opt.value = a.id;
      opt.textContent = `${a.name}${a.builtin ? "" : " (Custom)"}`;
      els.agentSelect.appendChild(opt);
    }
  }

  async function loadProviders() {
    providers = await api("/api/providers");
    const cfg = await api("/api/config");
    permissionMode = cfg.permission_mode || "autopilot";
    renderMode();

    els.providerSelect.innerHTML = "";
    for (const p of providers) {
      const opt = document.createElement("option");
      opt.value = p.id;
      opt.textContent = `${p.label}`;
      if (p.id === cfg.default_provider) opt.selected = true;
      els.providerSelect.appendChild(opt);
    }
    els.modelInput.value = cfg.default_model || "";
  }

  async function loadSessions() {
    const list = await api("/api/sessions");
    if (list.length === 0) {
      const created = await api("/api/sessions", { method: "POST", body: "{}" });
      currentSessionId = created.id;
      return loadSessions();
    }
    if (!currentSessionId || !list.some((s) => s.id === currentSessionId)) {
      currentSessionId = list[0].id;
    }
    els.sessions.innerHTML = "";
    for (const s of list) {
      const btn = document.createElement("button");
      btn.className = `list-item ${s.id === currentSessionId ? "active" : ""}`;
      btn.textContent = s.title || s.id;
      btn.onclick = () => {
        currentSessionId = s.id;
        streamingText = "";
        void loadSessions();
        void loadMessages();
      };
      els.sessions.appendChild(btn);
    }
  }

  async function loadMessages() {
    if (!currentSessionId) return;
    const msgs = await api(`/api/sessions/${currentSessionId}/messages`);
    els.messages.innerHTML = "";
    for (const m of msgs) {
      const div = document.createElement("div");
      div.className = `msg ${m.role}`;
      const lines = (m.parts || []).map((p) => {
        if (p.type === "text") return p.text;
        if (p.type === "reasoning") return `[Pensamento]\n${p.text}`;
        if (p.type === "tool_use") return `[Tool -> ${p.name}] ${JSON.stringify(p.input)}`;
        if (p.type === "tool_result") return `[Tool <- ${p.name}] ${p.output}`;
        return "";
      });
      div.textContent = lines.filter(Boolean).join("\n\n");
      if (div.textContent) els.messages.appendChild(div);
    }
    if (streamingText) {
      const live = document.createElement("div");
      live.className = "msg assistant";
      live.textContent = streamingText;
      els.messages.appendChild(live);
    }
    els.messages.scrollTop = els.messages.scrollHeight;
  }

  async function loadMemory() {
    const items = await api("/api/memory");
    els.memories.innerHTML = "";
    for (const item of items) {
      const btn = document.createElement("button");
      btn.className = "list-item";
      btn.textContent = item.name;
      btn.onclick = async () => {
        const doc = await api(`/api/memory/${encodeURIComponent(item.name)}`);
        openMemoryEditor(doc.name, doc.content);
      };
      els.memories.appendChild(btn);
    }
  }

  function openMemoryEditor(name, content) {
    els.modalTitle.textContent = `Memória: ${name}`;
    els.modalBody.innerHTML = "";
    const area = document.createElement("textarea");
    area.rows = 12;
    area.value = content;
    const saveBtn = document.createElement("button");
    saveBtn.className = "btn primary";
    saveBtn.textContent = "Salvar";
    saveBtn.onclick = async () => {
      await api(`/api/memory/${encodeURIComponent(name)}`, {
        method: "PUT",
        body: JSON.stringify({ content: area.value }),
      });
      els.modal.close();
      await loadMemory();
    };
    els.modalBody.append(area, saveBtn);
    els.modal.showModal();
  }

  async function openCustomizations(kind) {
    if (kind === "agents") {
      const agents = await api("/api/agents");
      els.modalTitle.textContent = `Agentes (${agents.length})`;
      els.modalBody.innerHTML = `<pre>${agents
        .map((a) => `${a.name} [${a.id}] — effort: ${a.effort}\n  ${a.description}`)
        .join("\n\n")}</pre>`;
    } else if (kind === "skills") {
      const skills = await api("/api/skills");
      els.modalTitle.textContent = `Skills (${skills.length})`;
      els.modalBody.innerHTML = `<pre>${
        skills.length
          ? skills.map((s) => `${s.name} (${s.source})\n  ${s.description}\n  ${s.path}`).join("\n\n")
          : "Nenhuma SKILL.md encontrada em %APPDATA%\\onethycode\\skills ou .onethy\\skills."
      }</pre>`;
    } else if (kind === "instructions") {
      const docs = await api("/api/instructions");
      els.modalTitle.textContent = `Instruções (${docs.length})`;
      els.modalBody.innerHTML = `<pre>${
        docs.length
          ? docs.map((d) => `[${d.scope}] ${d.name} (${d.path})\n${d.content}`).join("\n---\n")
          : "Nenhuma instrução encontrada."
      }</pre>`;
    } else if (kind === "mcp") {
      const mcps = await api("/api/mcp");
      els.modalTitle.textContent = "Servidores MCP";
      const nativeLine =
        "onethy-browser [Nativo · Sempre ativo] — CDP direto em Rust (6 ferramentas browser_*, zero Electron)";
      const externalLines = mcps.map((m) => `${m.name} [${m.status}] — ${m.tool_count} ferramentas`);
      els.modalBody.innerHTML = `<pre>${[nativeLine, ...externalLines].join("\n\n")}</pre>`;
    } else if (kind === "hooks") {
      const hooks = await api("/api/hooks");
      els.modalTitle.textContent = `Hooks (${hooks.length})`;
      els.modalBody.innerHTML = `<pre>${
        hooks.length
          ? hooks.map((h) => `${h.name} (${h.event}) -> ${h.command}`).join("\n")
          : "Nenhum hook configurado em config.toml."
      }</pre>`;
    } else if (kind === "tools") {
      const tools = await api("/api/tools");
      els.modalTitle.textContent = `Ferramentas Nativas Rust (${tools.length})`;
      els.modalBody.innerHTML = `<pre>${tools.map((t) => `${t.name} — ${t.description}`).join("\n")}</pre>`;
    }
    els.modal.showModal();
  }

  async function ensureTerminal() {
    if (!activeTerminalId) {
      const term = await api("/api/terminals", { method: "POST", body: "{}" });
      activeTerminalId = term.id;
      els.terminalOutput.textContent = `Terminal ${term.id} (${term.shell}) iniciado em ${term.cwd}\n`;
    }
    if (termSocket) termSocket.close();
    const wsUrl = apiBase.replace(/^http/i, "ws") + `/api/terminals/${activeTerminalId}/ws`;
    termSocket = new WebSocket(wsUrl);
    termSocket.onmessage = (ev) => {
      els.terminalOutput.textContent += ev.data;
      els.terminalOutput.scrollTop = els.terminalOutput.scrollHeight;
    };
  }

  async function refreshBrowserStatus() {
    const status = await api("/api/browser/status");
    els.browserBadge.textContent = status.running
      ? `CDP ativo (${status.tab_count} aba(s))`
      : status.available
        ? "CDP pronto"
        : "Browser não encontrado";
  }

  async function sendPrompt() {
    const text = els.promptInput.value.trim();
    if (!text || !currentSessionId) return;
    els.promptInput.value = "";
    streamingText = "";
    await api(`/api/sessions/${currentSessionId}/prompt`, {
      method: "POST",
      body: JSON.stringify({
        prompt: text,
        agent_id: els.agentSelect.value || "omni",
        provider_id: els.providerSelect.value,
        model: els.modelInput.value.trim() || undefined,
        effort: els.effortSelect.value,
        permission_mode: permissionMode,
      }),
    });
  }

  function connectEvents() {
    const events = new EventSource(`${apiBase}/api/events`);
    events.onmessage = (ev) => {
      const payload = JSON.parse(ev.data);
      if (payload.event === "text_delta" && payload.data.session_id === currentSessionId) {
        streamingText += payload.data.delta;
        void loadMessages();
      } else if (payload.event === "message_appended" && payload.data.message.session_id === currentSessionId) {
        streamingText = "";
        void loadMessages();
      } else if (payload.event === "permission_requested") {
        renderPermissionBanner(payload.data.permission);
      } else if (payload.event === "permission_resolved") {
        renderPermissionBanner(null);
      } else if (payload.event === "run_finished") {
        streamingText = "";
        void loadSessions();
        void loadMessages();
      } else if (payload.event === "run_error") {
        streamingText = `[Erro] ${payload.data.error}`;
        void loadMessages();
      }
    };
  }

  async function resolvePerm(decision) {
    if (!activePermission) return;
    await api(`/api/permissions/${activePermission.id}/resolve`, {
      method: "POST",
      body: JSON.stringify({ decision }),
    });
    renderPermissionBanner(null);
  }

  async function boot() {
    await resolveApiBase();
    const h = await api("/api/health");
    els.healthBadge.textContent = `Rust v${h.version}`;
    await Promise.all([loadAgents(), loadProviders(), loadSessions(), loadMemory(), refreshBrowserStatus()]);
    await loadMessages();
    connectEvents();
  }

  els.sendBtn.onclick = () => void sendPrompt();
  els.promptInput.addEventListener("keydown", (e) => {
    if (e.key === "Enter" && e.ctrlKey) {
      e.preventDefault();
      void sendPrompt();
    }
  });
  els.providerSelect.onchange = () => {
    const selected = providers.find((p) => p.id === els.providerSelect.value);
    if (selected) els.modelInput.value = selected.default_model;
  };
  els.modeToggle.onclick = () => {
    permissionMode = permissionMode === "autopilot" ? "interactive" : "autopilot";
    renderMode();
  };
  els.newSessionBtn.onclick = async () => {
    const created = await api("/api/sessions", {
      method: "POST",
      body: JSON.stringify({ agent_id: els.agentSelect.value || "omni", effort: els.effortSelect.value }),
    });
    currentSessionId = created.id;
    await loadSessions();
    await loadMessages();
  };
  els.newMemoryBtn.onclick = () => {
    const name = window.prompt("Nome do documento (.md):");
    if (name) openMemoryEditor(name, "# Nova Nota\n");
  };
  document.querySelectorAll("[data-custom]").forEach((btn) => {
    btn.addEventListener("click", () => void openCustomizations(btn.getAttribute("data-custom")));
  });
  els.permOnce.onclick = () => void resolvePerm("allow_once");
  els.permAlways.onclick = () => void resolvePerm("allow_always");
  els.permDeny.onclick = () => void resolvePerm("deny");

  els.terminalToggle.onclick = async () => {
    els.terminalDrawer.classList.toggle("hidden");
    if (!els.terminalDrawer.classList.contains("hidden")) await ensureTerminal();
  };
  els.terminalClose.onclick = () => els.terminalDrawer.classList.add("hidden");
  els.terminalNew.onclick = async () => {
    activeTerminalId = null;
    await ensureTerminal();
  };
  els.terminalCmd.addEventListener("keydown", async (e) => {
    if (e.key === "Enter" && activeTerminalId) {
      const cmd = els.terminalCmd.value;
      els.terminalCmd.value = "";
      await api(`/api/terminals/${activeTerminalId}/write`, {
        method: "POST",
        body: JSON.stringify({ input: `${cmd}\n` }),
      });
    }
  });

  els.browserToggle.onclick = async () => {
    els.browserDrawer.classList.toggle("hidden");
    await refreshBrowserStatus();
  };
  els.browserClose.onclick = () => els.browserDrawer.classList.add("hidden");
  els.browserGo.onclick = async () => {
    try {
      const tab = await api("/api/browser/navigate", {
        method: "POST",
        body: JSON.stringify({ url: els.browserUrl.value.trim() }),
      });
      els.browserOutput.textContent = JSON.stringify(tab, null, 2);
      await refreshBrowserStatus();
    } catch (err) {
      els.browserOutput.textContent = `Erro CDP: ${err.message}`;
    }
  };
  els.browserSnap.onclick = async () => {
    const res = await api("/api/browser/snapshot", { method: "POST" });
    els.browserOutput.textContent = res.snapshot;
  };
  els.browserShot.onclick = async () => {
    const res = await api("/api/browser/screenshot", { method: "POST" });
    els.browserOutput.textContent = `Screenshot salvo em: ${res.path}`;
  };
  els.modalClose.onclick = () => els.modal.close();

  void boot();
})();
