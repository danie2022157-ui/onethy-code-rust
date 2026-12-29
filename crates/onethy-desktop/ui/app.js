(() => {
  let apiBase = "";
  let currentSessionId = null;
  let permissionMode = "autopilot";
  let providers = [];
  let streamingText = "";
  let activePermission = null;
  let activeTerminalId = null;
  let termSocket = null;
  let pendingAttachments = [];
  let voiceRecorder = null;
  let voiceChunks = [];
  let voicePeer = null;
  let voiceDataChannel = null;
  let voiceStream = null;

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
    fileInput: document.getElementById("file-input"),
    pendingFiles: document.getElementById("pending-files"),
    newSessionBtn: document.getElementById("new-session-btn"),
    newMemoryBtn: document.getElementById("new-memory-btn"),
    permBanner: document.getElementById("permission-banner"),
    permSummary: document.getElementById("permission-summary"),
    permOnce: document.getElementById("perm-once"),
    permAlways: document.getElementById("perm-always"),
    permDeny: document.getElementById("perm-deny"),
    permNever: document.getElementById("perm-never"),
    terminalToggle: document.getElementById("terminal-toggle"),
    terminalDrawer: document.getElementById("terminal-drawer"),
    terminalClose: document.getElementById("terminal-close"),
    terminalNew: document.getElementById("terminal-new"),
    terminalOutput: document.getElementById("terminal-output"),
    terminalCmd: document.getElementById("terminal-cmd"),
    browserToggle: document.getElementById("browser-toggle"),
    diffsToggle: document.getElementById("diffs-toggle"),
    voiceToggle: document.getElementById("voice-toggle"),
    voiceRecToggle: document.getElementById("voice-rec-toggle"),
    searchToggle: document.getElementById("search-toggle"),
    compactToggle: document.getElementById("compact-toggle"),
    undoToggle: document.getElementById("undo-toggle"),
    renameToggle: document.getElementById("rename-toggle"),
    exportToggle: document.getElementById("export-toggle"),
    importToggle: document.getElementById("import-toggle"),
    importFile: document.getElementById("import-file"),
    permsToggle: document.getElementById("perms-toggle"),
    browserDrawer: document.getElementById("browser-drawer"),
    browserClose: document.getElementById("browser-close"),
    browserBadge: document.getElementById("browser-badge"),
    browserOutput: document.getElementById("browser-output"),
    browserBack: document.getElementById("browser-back"),
    browserForward: document.getElementById("browser-forward"),
    browserReload: document.getElementById("browser-reload"),
    browserUrl: document.getElementById("browser-url"),
    browserGo: document.getElementById("browser-go"),
    browserStage: document.getElementById("browser-stage"),
    browserEmpty: document.getElementById("browser-empty"),
    browserTabs: document.getElementById("browser-tabs"),
    browserHistory: document.getElementById("browser-history"),
    browserFind: document.getElementById("browser-find"),
    browserFindInput: document.getElementById("browser-find-input"),
    browserZoomLabel: document.getElementById("browser-zoom-label"),
    browserStar: document.getElementById("browser-star"),
    browserBookmarksBtn: document.getElementById("browser-bookmarks-btn"),
    browserBookmarks: document.getElementById("browser-bookmarks"),
    browserPermission: document.getElementById("browser-permission"),
    browserGroupChip: document.getElementById("browser-group-chip"),
    browserGroupCount: document.getElementById("browser-group-count"),
    agentBadge: document.getElementById("agent-badge"),
    browserAgentState: document.getElementById("browser-agent-state"),
    browserIndicators: document.getElementById("browser-indicators"),
    browserAgentStop: document.getElementById("browser-agent-stop"),
    browserHandoff: document.getElementById("browser-handoff"),
    browserHandoffMessage: document.getElementById("browser-handoff-message"),
    browserHandoffOrigin: document.getElementById("browser-handoff-origin"),
    browserHandoffCancel: document.getElementById("browser-handoff-cancel"),
    handoffContinue: document.getElementById("handoff-continue"),
    modal: document.getElementById("modal"),
    modalTitle: document.getElementById("modal-title"),
    modalBody: document.getElementById("modal-body"),
    modalClose: document.getElementById("modal-close"),
  };

  async function resolveApiBase() {
    const invokeFn = window.__ONETHY_TAURI_INVOKE__
      || window.__TAURI__?.core?.invoke
      || window.__TAURI_INTERNALS__?.invoke;
    if (typeof invokeFn === "function") {
      apiBase = await invokeFn("get_server_url");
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

  const escHtml = (v) =>
    String(v ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));

  async function customizationErrorsHtml() {
    try {
      const res = await api("/api/customizations/errors");
      const errors = res?.errors ?? [];
      if (!errors.length) return "";
      return `<div class="custom-errors"><strong>⚠ ${errors.length} customização(ões) com erro:</strong><pre>${escHtml(
        errors.map((e) => `[${e.kind}] ${e.path}\n  ${e.message}`).join("\n")
      )}</pre></div>`;
    } catch {
      return "";
    }
  }

  function galleryHtml(templates) {
    const rows = templates
      .map(
        (t) =>
          `<div class="custom-row"><span><strong>${escHtml(t.name)}</strong> (${t.kind === "agent" ? "agente" : "skill"}) — ${escHtml(t.description)}</span>` +
          `<button class="btn ghost small" data-install-template="${escHtml(t.id)}">${t.installed ? "Reinstalar" : "Instalar"}</button></div>`
      )
      .join("");
    return `<div class="custom-gallery"><strong>Galeria de templates</strong>${rows}
      <div class="custom-row"><span>Levar customizações pra outra máquina (sem segredos)</span>
      <span><button class="btn ghost small" data-export-custom>Exportar</button>
      <button class="btn ghost small" data-import-custom>Importar</button></span></div>
      <div class="custom-status" data-custom-status></div></div>`;
  }

  function wireCustomizationActions(kind) {
    const status = els.modalBody.querySelector("[data-custom-status]");
    const say = (msg) => { if (status) status.textContent = msg; };
    els.modalBody.querySelectorAll("[data-install-template]").forEach((btn) => {
      btn.onclick = async () => {
        btn.disabled = true;
        try {
          const r = await api(`/api/customizations/templates/${btn.dataset.installTemplate}/install`, {
            method: "POST",
            body: JSON.stringify({ overwrite: true }),
          });
          say(`Template instalado: ${r.path}`);
          await loadAgents();
        } catch (e) {
          say(`Erro ao instalar: ${e.message}`);
        }
        btn.disabled = false;
      };
    });
    const exportBtn = els.modalBody.querySelector("[data-export-custom]");
    if (exportBtn) exportBtn.onclick = async () => {
      const bundle = await api("/api/customizations/export");
      const blob = new Blob([JSON.stringify(bundle, null, 2)], { type: "application/json" });
      const a = document.createElement("a");
      a.href = URL.createObjectURL(blob);
      a.download = "onethy-customizacoes.json";
      a.click();
      URL.revokeObjectURL(a.href);
      say("Exportado sem segredos (sem API keys; comandos de hook redigidos).");
    };
    const importBtn = els.modalBody.querySelector("[data-import-custom]");
    if (importBtn) importBtn.onclick = () => {
      const input = document.createElement("input");
      input.type = "file";
      input.accept = "application/json,.json";
      input.onchange = async () => {
        const file = input.files?.[0];
        if (!file) return;
        try {
          const bundle = JSON.parse(await file.text());
          const report = await api("/api/customizations/import", {
            method: "POST",
            body: JSON.stringify({ bundle, overwrite: false }),
          });
          say(`Importado: ${report.agents} agentes, ${report.skills} skills, ${report.instructions} instruções, ${report.hooks} hooks. Pulados: ${report.skipped.length}. Erros: ${report.errors.join("; ") || "nenhum"}`);
          await loadAgents();
        } catch (e) {
          say(`Erro ao importar: ${e.message}`);
        }
      };
      input.click();
    };
    els.modalBody.querySelectorAll("[data-test-mcp]").forEach((btn) => {
      btn.onclick = async () => {
        btn.disabled = true;
        btn.textContent = "Testando…";
        try {
          const r = await api(`/api/mcp/${encodeURIComponent(btn.dataset.testMcp)}/test`, { method: "POST", body: "{}" });
          btn.textContent = r.status === "connected" ? `✓ ${r.tool_count} tools` : `✗ ${r.error || r.status}`;
        } catch (e) {
          btn.textContent = `✗ ${e.message}`;
        }
        btn.disabled = false;
      };
    });
    els.modalBody.querySelectorAll("[data-run-hook]").forEach((btn) => {
      btn.onclick = async () => {
        btn.disabled = true;
        const out = els.modalBody.querySelector(`[data-hook-out="${CSS.escape(btn.dataset.runHook)}"]`);
        try {
          const r = await api("/api/hooks/test", {
            method: "POST",
            body: JSON.stringify({ name: btn.dataset.runHook }),
          });
          if (out) out.textContent = `exit ${r.exit_code}${r.stdout ? `\n${r.stdout}` : ""}${r.stderr ? `\n[stderr] ${r.stderr}` : ""}`;
        } catch (e) {
          if (out) out.textContent = `Erro: ${e.message}`;
        }
        btn.disabled = false;
      };
    });
  }

  async function openCustomizations(kind) {
    const errorsHtml = await customizationErrorsHtml();
    if (kind === "agents" || kind === "skills") {
      const [items, templates] = await Promise.all([
        api(kind === "agents" ? "/api/agents" : "/api/skills"),
        api("/api/customizations/templates").catch(() => []),
      ]);
      els.modalTitle.textContent = kind === "agents" ? `Agentes (${items.length})` : `Skills (${items.length})`;
      const list =
        kind === "agents"
          ? items.map((a) => `${a.name} [${a.id}] (${a.source || "builtin"}) — effort: ${a.effort}\n  ${a.description}`).join("\n\n")
          : items.length
            ? items.map((s) => `${s.name} (${s.source})${s.keywords?.length ? ` [gatilhos: ${s.keywords.join(", ")}]` : ""}\n  ${s.description}\n  ${s.path}`).join("\n\n")
            : "Nenhuma SKILL.md encontrada. Instale um template abaixo ou crie em .onethy/skills/<nome>/SKILL.md.";
      els.modalBody.innerHTML = `${errorsHtml}<pre>${escHtml(list)}</pre>${galleryHtml(templates.filter((t) => t.kind === (kind === "agents" ? "agent" : "skill")))}`;
    } else if (kind === "instructions") {
      const docs = await api("/api/instructions");
      els.modalTitle.textContent = `Instruções (${docs.length})`;
      els.modalBody.innerHTML = `${errorsHtml}<pre>${escHtml(
        docs.length
          ? docs.map((d) => `[${d.scope}] ${d.name} (${d.path})\n${d.content}`).join("\n---\n")
          : "Nenhuma instrução encontrada."
      )}</pre>`;
    } else if (kind === "mcp") {
      const mcps = await api("/api/mcp");
      els.modalTitle.textContent = "Servidores MCP";
      const rows = mcps.length
        ? mcps
            .map(
              (m) =>
                `<div class="custom-row"><span><strong>${escHtml(m.name)}</strong> [${escHtml(m.status)}] — ${m.tool_count} ferramentas${m.error ? `<br><small>${escHtml(m.error)}</small>` : ""}</span>` +
                `<button class="btn ghost small" data-test-mcp="${escHtml(m.name)}">Testar</button></div>`
            )
            .join("")
        : "<p>Nenhum MCP externo configurado. O navegador nativo funciona sem MCP.</p>";
      els.modalBody.innerHTML = `${errorsHtml}<p>Navegador nativo embutido — o agente controla pelas tools browser_* (sem MCP externo).</p>${rows}`;
    } else if (kind === "hooks") {
      const hooks = await api("/api/hooks");
      els.modalTitle.textContent = `Hooks (${hooks.length})`;
      els.modalBody.innerHTML = hooks.length
        ? hooks
            .map(
              (h) =>
                `<div class="custom-row"><span><strong>${escHtml(h.name)}</strong> (${escHtml(h.event)})${h.enabled ? "" : " [desativado]"}<br><small>${escHtml(h.command)}</small><pre data-hook-out="${escHtml(h.name)}"></pre></span>` +
                `<button class="btn ghost small" data-run-hook="${escHtml(h.name)}">Rodar agora</button></div>`
            )
            .join("")
        : "<p>Nenhum hook configurado em config.toml.</p>";
    } else if (kind === "tools") {
      const res = await api("/api/tools");
      const tools = Array.isArray(res) ? res : (res?.data ?? []);
      els.modalTitle.textContent = `Ferramentas Nativas Rust (${tools.length})`;
      els.modalBody.innerHTML = `<pre>${escHtml(tools.map((t) => `${t.name} — ${t.description}`).join("\n"))}</pre>`;
    }
    wireCustomizationActions(kind);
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

  // --- Navegador nativo completo: abas (child WebViews Tauri), perfil
  // persistente, downloads, busca, zoom, histórico + status MCP do agente ---
  const tauriInvoke = () => {
    const fn = window.__ONETHY_TAURI_INVOKE__
      || window.__TAURI__?.core?.invoke
      || window.__TAURI_INTERNALS__?.invoke;
    return typeof fn === "function" ? fn : null;
  };
  let browserTabs = []; // { id, url, title, zoom, open }
  let activeTabId = null;
  let nextTabId = 0;
  const activeTab = () => browserTabs.find((t) => t.id === activeTabId) ?? null;
  // Compatibilidade com a ponte do agente: aba ativa.
  const nativeBrowserOpen = () => !!activeTab()?.open;
  const nativeBrowserUrl = () => activeTab()?.url ?? "";

  function normalizeBrowserUrl(raw) {
    const value = String(raw ?? "").trim();
    if (!value) return "";
    if (value === "about:blank" || /^https?:\/\//i.test(value)) return value;
    if (/\s/.test(value) || !value.includes(".")) {
      return `https://www.google.com/search?q=${encodeURIComponent(value)}`;
    }
    return `https://${value}`;
  }

  function browserStageBounds() {
    const r = els.browserStage.getBoundingClientRect();
    return { x: r.left, y: r.top, width: r.width, height: r.height };
  }

  // Estado compartilhado drawer <-> painel da sidebar (mesma origem
  // 127.0.0.1, localStorage comum): sessão de abas, favoritos e
  // permissões liberadas por origem.
  const SESSION_KEY = "onethy-browser-session";
  const BOOKMARKS_KEY = "onethy-browser-bookmarks";
  const PERMISSIONS_KEY = "onethy-browser-permissions";
  let browserSessionRestored = false;

  function saveBrowserSession() {
    try {
      localStorage.setItem(SESSION_KEY, JSON.stringify({
        tabs: browserTabs.map((t) => ({
          id: t.id, url: t.url, title: t.title, favicon: t.favicon || "", zoom: t.zoom,
          owner: t.owner || "user", group: t.group || (t.owner === "agent" ? "Agentes" : "Você"),
        })),
        activeId: activeTabId,
        nextId: nextTabId,
      }));
    } catch { /* ok */ }
  }

  function restoreBrowserSession() {
    if (browserSessionRestored) return;
    browserSessionRestored = true;
    try {
      const saved = JSON.parse(localStorage.getItem(SESSION_KEY) || "null");
      if (!saved?.tabs?.length) return;
      browserTabs = saved.tabs.map((t) => ({
        id: t.id, url: t.url || "", title: t.title || "",
        favicon: t.favicon || "", zoom: t.zoom || 1, open: false,
        owner: t.owner || "user", group: t.group || (t.owner === "agent" ? "Agentes" : "Você"),
      }));
      activeTabId = browserTabs.some((t) => t.id === saved.activeId)
        ? saved.activeId : browserTabs[0].id;
      nextTabId = Math.max(saved.nextId || 0,
        ...browserTabs.map((t) => t.id + 1));
    } catch { /* sessão corrompida: começa limpo */ }
  }

  function loadBookmarks() {
    try { return JSON.parse(localStorage.getItem(BOOKMARKS_KEY) || "[]"); }
    catch { return []; }
  }
  function saveBookmarks(list) {
    try { localStorage.setItem(BOOKMARKS_KEY, JSON.stringify(list.slice(0, 200))); } catch { /* ok */ }
    renderBookmarks();
    updateStar();
  }
  function isBookmarked(url) { return loadBookmarks().some((b) => b.url === url); }
  function updateStar() {
    const url = activeTab()?.url || "";
    if (els.browserStar) els.browserStar.textContent = url && isBookmarked(url) ? "★" : "☆";
  }
  function renderBookmarks() {
    if (!els.browserBookmarks) return;
    const list = loadBookmarks();
    els.browserBookmarks.innerHTML = "";
    if (!list.length) {
      els.browserBookmarks.textContent = "Nenhum favorito ainda — use a ☆ na barra de endereço.";
      return;
    }
    for (const bm of list) {
      const wrap = document.createElement("span");
      wrap.className = "bm";
      const btn = document.createElement("button");
      btn.className = "btn ghost small";
      btn.title = bm.url;
      if (bm.favicon) {
        const img = document.createElement("img");
        img.src = bm.favicon; img.alt = "";
        btn.appendChild(img);
      }
      btn.appendChild(document.createTextNode(bm.title || bm.url));
      btn.onclick = () => void navigateNativeBrowser(bm.url);
      const del = document.createElement("span");
      del.className = "bm-del";
      del.textContent = "✕";
      del.title = "Remover favorito";
      del.onclick = () => saveBookmarks(loadBookmarks().filter((b) => b.url !== bm.url));
      wrap.append(btn, del);
      els.browserBookmarks.appendChild(wrap);
    }
  }

  function loadAllowedPermissions() {
    try { return JSON.parse(localStorage.getItem(PERMISSIONS_KEY) || "{}"); }
    catch { return {}; }
  }
  async function syncPermissionsToRust() {
    const invoke = tauriInvoke();
    if (!invoke) return;
    try {
      await invoke("browser_native_set_permissions", { allowed: loadAllowedPermissions() });
    } catch { /* comando ausente em build antigo */ }
  }
  function showPermissionBanner(p) {
    if (!els.browserPermission) return;
    const labels = { camera: "câmera", microphone: "microfone",
      geolocation: "localização", notifications: "notificações" };
    els.browserPermission.innerHTML = "";
    const text = document.createElement("span");
    text.textContent =
      `${p.origin} pediu ${labels[p.kind] || p.kind} — negado por padrão.`;
    const allow = document.createElement("button");
    allow.className = "btn small";
    allow.textContent = "Permitir neste site";
    allow.onclick = async () => {
      const allowed = loadAllowedPermissions();
      allowed[p.origin] = [...new Set([...(allowed[p.origin] || []), p.kind])];
      try { localStorage.setItem(PERMISSIONS_KEY, JSON.stringify(allowed)); } catch { /* ok */ }
      await syncPermissionsToRust();
      els.browserPermission.classList.add("hidden");
      els.browserOutput.textContent =
        `Permissão liberada para ${p.origin} — tente de novo na página.`;
    };
    const dismiss = document.createElement("button");
    dismiss.className = "btn ghost small";
    dismiss.textContent = "Manter negado";
    dismiss.onclick = () => els.browserPermission.classList.add("hidden");
    els.browserPermission.append(text, allow, dismiss);
    els.browserPermission.classList.remove("hidden");
  }

  // Título/favicon reais: script na página reporta pro server (meta),
  // heartbeat devolve e a tab strip atualiza.
  function reportPageMeta(tab) {
    const invoke = tauriInvoke();
    if (!invoke || !tab?.open) return;
    const script = `(() => { const link = document.querySelector('link[rel~="icon"]');
      const favicon = link ? new URL(link.getAttribute("href"), location.href).href
        : new URL("/favicon.ico", location.href).href;
      fetch(${JSON.stringify(apiBase)} + "/api/browser-native/meta", {
        method: "POST", headers: { "content-type": "application/json" },
        body: JSON.stringify({ tab: ${tab.id}, title: document.title,
          favicon, url: location.href }),
      }).catch(() => {}); })();`;
    void invoke("browser_native_eval", { tab: tab.id, script }).catch(() => {});
  }

  function tabTitle(tab) {
    if (tab.title) return tab.title;
    try { return new URL(tab.url).hostname || "Nova aba"; } catch { return "Nova aba"; }
  }

  let browserGroupCollapsed = false;
  let browserAgentStatus = null;
  function renderBrowserTabs() {
    els.browserTabs.innerHTML = "";
    if (els.browserGroupCount) {
      els.browserGroupCount.textContent =
        String(browserTabs.filter((t) => t.owner === "agent").length);
    }
    for (const tab of browserTabs) {
      if (browserGroupCollapsed && tab.owner === "agent" && tab.id !== activeTabId) continue;
      const el = document.createElement("button");
      el.className = "browser-tab" + (tab.id === activeTabId ? " active" : "");
      el.setAttribute("role", "tab");
      if (tab.favicon) {
        const img = document.createElement("img");
        img.className = "tab-favicon";
        img.src = tab.favicon;
        img.alt = "";
        img.onerror = () => img.remove();
        el.appendChild(img);
      }
      const owner = document.createElement("span");
      owner.className = "tab-owner";
      owner.textContent = tab.owner === "agent" ? "AGENTE" : "VOCÊ";
      el.appendChild(owner);
      const title = document.createElement("span");
      title.className = "tab-title";
      title.textContent = tabTitle(tab);
      title.title = tab.url || "";
      const close = document.createElement("span");
      close.className = "tab-close";
      close.textContent = "✕";
      close.title = "Fechar aba";
      close.onclick = (e) => { e.stopPropagation(); void closeBrowserTab(tab.id); };
      el.append(title, close);
      el.onclick = () => void activateBrowserTab(tab.id);
      els.browserTabs.appendChild(el);
    }
    const plus = document.createElement("button");
    plus.className = "btn ghost small browser-tab-new";
    plus.textContent = "+";
    plus.title = "Nova aba";
    plus.onclick = () => { newBrowserTab(); els.browserUrl.focus(); };
    els.browserTabs.appendChild(plus);
    const tab = activeTab();
    els.browserZoomLabel.textContent = `${Math.round((tab?.zoom ?? 1) * 100)}%`;
    updateStar();
    if (browserSessionRestored) saveBrowserSession();
  }

  function newBrowserTab(url = "", owner = "user", group = null) {
    const tab = { id: nextTabId++, url, title: "", favicon: "", zoom: 1, open: false,
      owner, group: group || (owner === "agent" ? "Agentes" : "Você") };
    browserTabs.push(tab);
    activeTabId = tab.id;
    renderBrowserTabs();
    return tab;
  }

  async function syncNativeBrowserBounds() {
    const tab = activeTab();
    if (!tab?.open || els.browserDrawer.classList.contains("hidden")) return;
    const invoke = tauriInvoke();
    if (!invoke) return;
    try { await invoke("browser_native_bounds", { tab: tab.id, ...browserStageBounds() }); } catch { /* webview fechado */ }
  }

  async function showOnlyActiveTab() {
    const invoke = tauriInvoke();
    if (!invoke) return;
    for (const tab of browserTabs) {
      if (!tab.open) continue;
      try { await invoke("browser_native_show", { tab: tab.id, visible: tab.id === activeTabId }); } catch { /* ok */ }
    }
    await syncNativeBrowserBounds();
  }

  async function activateBrowserTab(id) {
    activeTabId = id;
    const tab = activeTab();
    renderBrowserTabs();
    els.browserUrl.value = tab?.url ?? "";
    els.browserEmpty.classList.toggle("hidden", !!tab?.open);
    if (tab?.url && !tab.open) await navigateNativeBrowser(tab.url);
    else await showOnlyActiveTab();
  }

  async function closeBrowserTab(id) {
    const invoke = tauriInvoke();
    const idx = browserTabs.findIndex((t) => t.id === id);
    if (idx < 0) return;
    if (invoke && browserTabs[idx].open) {
      try { await invoke("browser_native_close", { tab: id }); } catch { /* ja fechado */ }
    }
    browserTabs.splice(idx, 1);
    if (activeTabId === id) {
      const next = browserTabs[Math.min(idx, browserTabs.length - 1)];
      if (next) { await activateBrowserTab(next.id); return; }
      activeTabId = null;
      newBrowserTab();
      els.browserUrl.value = "";
      els.browserEmpty.classList.remove("hidden");
    }
    renderBrowserTabs();
  }

  // Histórico simples local (localStorage da UI).
  function loadBrowserHistory() {
    try { return JSON.parse(localStorage.getItem("onethy-browser-history") || "[]"); }
    catch { return []; }
  }
  function pushBrowserHistory(url) {
    if (!url || url === "about:blank") return;
    const list = [url, ...loadBrowserHistory().filter((u) => u !== url)].slice(0, 50);
    try { localStorage.setItem("onethy-browser-history", JSON.stringify(list)); } catch { /* ok */ }
  }
  function renderBrowserHistory(filter = "") {
    const list = loadBrowserHistory()
      .filter((u) => !filter || u.toLowerCase().includes(filter.toLowerCase())).slice(0, 8);
    els.browserHistory.innerHTML = "";
    els.browserHistory.classList.toggle("hidden", list.length === 0);
    for (const url of list) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.textContent = url;
      btn.onmousedown = (e) => { e.preventDefault(); hideBrowserHistory(); void navigateNativeBrowser(url); };
      els.browserHistory.appendChild(btn);
    }
  }
  function hideBrowserHistory() { els.browserHistory.classList.add("hidden"); }

  async function navigateNativeBrowser(rawUrl, opts = {}) {
    const url = normalizeBrowserUrl(rawUrl);
    if (!url) return;
    const invoke = tauriInvoke();
    if (!invoke) {
      els.browserOutput.textContent =
        "Navegador nativo só funciona dentro do app desktop (Tauri). Abra o app desktop para navegar e para o agente usar as tools browser_*.";
      return;
    }
    if (!activeTab()) newBrowserTab();
    const tab = activeTab();
    try {
      if (tab.open) {
        const ok = await invoke("browser_native_navigate", { tab: tab.id, url });
        if (!ok) throw new Error("webview nao encontrado");
      } else {
        await invoke("browser_native_open", { tab: tab.id, url, ...browserStageBounds() });
        tab.open = true;
      }
    } catch {
      // Webview pode ter sido destruido: recria do zero uma vez.
      try {
        await invoke("browser_native_open", { tab: tab.id, url, ...browserStageBounds() });
        tab.open = true;
      } catch (err2) {
        els.browserOutput.textContent = `Erro no navegador nativo: ${err2.message || err2}`;
        return;
      }
    }
    tab.url = url;
    if (opts.owner) { tab.owner = opts.owner; tab.group = opts.group || (opts.owner === "agent" ? "Agentes" : "Você"); }
    tab.title = "";
    tab.favicon = "";
    pushBrowserHistory(url);
    els.browserUrl.value = url;
    els.browserEmpty.classList.add("hidden");
    els.browserBadge.textContent = "ON";
    renderBrowserTabs();
    await showOnlyActiveTab();
    setTimeout(() => reportPageMeta(tab), 1200);
  }

  async function nativeBrowserEval(script) {
    const invoke = tauriInvoke();
    const tab = activeTab();
    if (!invoke || !tab?.open) return;
    try { await invoke("browser_native_eval", { tab: tab.id, script }); } catch { /* pagina sem historico */ }
  }

  async function setBrowserZoom(delta) {
    const tab = activeTab();
    if (!tab) return;
    tab.zoom = Math.min(3, Math.max(0.25, Math.round(((tab.zoom ?? 1) + delta) * 100) / 100));
    renderBrowserTabs();
    const invoke = tauriInvoke();
    if (invoke && tab.open) {
      try { await invoke("browser_native_zoom", { tab: tab.id, scale: tab.zoom }); } catch { /* ok */ }
    }
  }

  function findInPage(backwards = false) {
    const q = els.browserFindInput.value;
    if (!q) return;
    void nativeBrowserEval(
      `window.find(${JSON.stringify(q)}, false, ${backwards ? "true" : "false"}, true)`);
  }
  function openFindBar() {
    els.browserFind.classList.remove("hidden");
    els.browserFindInput.focus();
    els.browserFindInput.select();
  }
  function closeFindBar() { els.browserFind.classList.add("hidden"); }

  // Eventos do Rust: navegação (sincroniza barra/aba/histórico) e downloads.
  let browserEventsStarted = false;
  function startBrowserEvents() {
    const listen = window.__TAURI__?.event?.listen;
    if (browserEventsStarted || !listen) return;
    browserEventsStarted = true;
    void listen("browser-native-event", (event) => {
      const p = event.payload || {};
      const tab = browserTabs.find((t) => t.id === p.tab);
      if (p.type === "navigation" || p.type === "page_load") {
        if (tab && p.url && p.url !== "about:blank") {
          tab.url = p.url;
          pushBrowserHistory(p.url);
          if (tab.id === activeTabId && document.activeElement !== els.browserUrl) {
            els.browserUrl.value = p.url;
          }
          renderBrowserTabs();
          if (p.type === "page_load") setTimeout(() => reportPageMeta(tab), 600);
        }
      } else if (p.type === "title") {
        if (tab && p.title) { tab.title = p.title; renderBrowserTabs(); }
      } else if (p.type === "new_window") {
        // Pop-up vira aba nova aqui no drawer.
        if (p.url) {
          newBrowserTab("", "agent", "Agentes");
          void openBrowserDrawer().then(() => navigateNativeBrowser(p.url, { owner: "agent" }));
        }
      } else if (p.type === "permission_request") {
        showPermissionBanner(p);
      } else if (p.type === "download_started") {
        els.browserOutput.textContent = `⬇ Baixando para ${p.path}…`;
      } else if (p.type === "download_finished") {
        els.browserOutput.textContent = p.success
          ? `✅ Download concluído: ${p.path}`
          : `⚠️ Download falhou: ${p.url}`;
      }
    }).catch(() => {});
  }

  async function openBrowserDrawer() {
    els.browserDrawer.classList.remove("hidden");
    startBrowserEvents();
    restoreBrowserSession();
    void syncPermissionsToRust();
    if (!browserTabs.length) newBrowserTab();
    renderBrowserTabs();
    await refreshBrowserStatus();
    if (!tauriInvoke()) {
      els.browserOutput.textContent =
        "Você está no navegador comum: o navegador nativo abre só no app desktop, onde o agente o controla pelas tools browser_*.";
      return;
    }
    const tab = activeTab();
    if (tab?.url) {
      requestAnimationFrame(() => void navigateNativeBrowser(tab.url));
    } else {
      els.browserUrl.focus();
    }
  }

  async function closeBrowserDrawer() {
    // Fecha o drawer mas mantém as abas vivas (perfil/estado persistem);
    // só esconde os WebViews.
    els.browserDrawer.classList.add("hidden");
    hideBrowserHistory();
    closeFindBar();
    const invoke = tauriInvoke();
    if (invoke) {
      for (const tab of browserTabs) {
        if (tab.open) {
          try { await invoke("browser_native_show", { tab: tab.id, visible: false }); } catch { /* ok */ }
        }
      }
    }
  }

  function renderBrowserAgentStatus(status) {
    if (!status || !els.agentBadge) return;
    browserAgentStatus = status;
    const label = status.badge || "OFF";
    els.agentBadge.textContent = label;
    els.agentBadge.className = "agent-badge" +
      (label === "RUN" ? " run" : label === "WAIT" ? " wait" : label === "ON" ? " on" : "");
    els.browserBadge.textContent = label;
    const action = status.active_action ? ` · ${status.active_action}` : "";
    els.browserAgentState.textContent =
      status.agent_state === "running" ? `Agente controlando esta aba${action}` :
      status.agent_state === "waiting" ? "Agente pausado — esperando você" :
      status.agent_state === "paused" ? "Agente pausado por você" :
      status.browser_open ? "Aba disponível para o agente" : "Agente ocioso";
    els.browserAgentStop.classList.toggle("hidden",
      !(status.agent_state === "running" || status.agent_state === "waiting"));
    const ind = [];
    if (status.recording?.active) ind.push(`<span class="rec">● REC ${status.recording.frames || 0}</span>`);
    if (status.network?.enabled) ind.push(`<span>⇅ rede ${status.network.entries || 0}</span>`);
    if (status.console?.enabled) ind.push(`<span>⌘ console ${status.console.entries || 0}</span>`);
    if (status.demonstrate?.enabled) ind.push(`<span>◉ demonstrando ${status.demonstrate.steps || 0}</span>`);
    els.browserIndicators.innerHTML = ind.join("");
    const handoff = status.handoff;
    els.browserHandoff.classList.toggle("hidden", !handoff);
    if (handoff) {
      browserGroupCollapsed = false;
      els.browserHandoffMessage.textContent =
        handoff.message || "Conclua a ação na página e clique em Continue.";
      let origin = "";
      try { origin = new URL(handoff.url || nativeBrowserUrl()).origin; }
      catch { origin = handoff.url || ""; }
      const elapsed = handoff.started_ms
        ? Math.max(0, Math.round((Date.now() - handoff.started_ms) / 1000)) : 0;
      els.browserHandoffOrigin.textContent =
        `${origin}${elapsed ? ` · esperando há ${elapsed}s` : ""}`;
      if (els.browserDrawer.classList.contains("hidden")) void openBrowserDrawer();
    }
    renderBrowserTabs();
    void syncNativeBrowserBounds();
  }
  async function cancelBrowserAgent(reason) {
    try {
      const data = await api("/api/browser-native/cancel", {
        method: "POST", body: JSON.stringify({ reason }),
      });
      renderBrowserAgentStatus(data.status);
      els.browserOutput.textContent = "Você retomou a aba. O agente foi pausado.";
    } catch { els.browserOutput.textContent = "Não consegui pausar o agente."; }
  }

  async function refreshBrowserStatus() {
    try { renderBrowserAgentStatus(await api("/api/browser-native/status")); } catch { /* ok */ }
    els.browserOutput.textContent =
      "Agente: controla este navegador nativo pelas tools browser_* — sem instalar nada externo.";
  }


  // --- Ponte do agente: executa comandos browser_* no WebView nativo ---
  function browserPageScript(id, action, args) {
    const payload = JSON.stringify({ id, action, args, base: apiBase });
    return `(async () => {
      const P = ${payload};
      const post = (ok, output, error) => fetch(P.base + "/api/browser-native/result", {
        method: "POST", headers: { "content-type": "application/json" },
        body: JSON.stringify({ id: P.id, ok, output: output ?? null, error: error ?? null }),
      }).catch(() => {});
      const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
      const visible = (el) => { const r = el.getBoundingClientRect(); const st = getComputedStyle(el);
        return r.width > 0 && r.height > 0 && st.visibility !== "hidden" && st.display !== "none"; };
      const label = (el) => (el.getAttribute("aria-label") || el.innerText || el.value ||
        el.placeholder || el.name || el.title || "").trim().replace(/\s+/g, " ").slice(0, 120);
      const findEl = (a) => {
        if (a.ref != null) return document.querySelector('[data-onethy-ref="' + String(a.ref).replace(/^e/, "") + '"]');
        if (a.x != null && a.y != null) return document.elementFromPoint(a.x, a.y);
        if (a.selector) return document.querySelector(a.selector);
        if (a.text) { const t = a.text.toLowerCase();
          return [...document.querySelectorAll("a,button,[role=button],input,select,textarea")]
            .find((el) => visible(el) && label(el).toLowerCase().includes(t)) || null; }
        return null;
      };
      const need = (a) => { const el = findEl(a);
        if (!el) throw new Error("elemento não encontrado (ref/seletor/texto); rode browser_snapshot de novo");
        return el; };
      const fire = (el, type) => el.dispatchEvent(new Event(type, { bubbles: true }));
      const ghost = (el) => {
        try {
          if (localStorage.getItem("onethy-browser-settings")?.includes('"agent_cursor":false')) return;
          const r = el.getBoundingClientRect();
          let cur = document.getElementById("__onethy_cursor");
          if (!cur) { cur = document.createElement("div"); cur.id = "__onethy_cursor";
            cur.style.cssText = "position:fixed;z-index:2147483647;width:18px;height:18px;border:2px solid #38bdf8;border-radius:50%;pointer-events:none;transition:all .25s ease;box-shadow:0 0 0 4px rgba(56,189,248,.25)";
            document.documentElement.appendChild(cur); }
          cur.style.left = (r.left + r.width / 2 - 9) + "px";
          cur.style.top = (r.top + r.height / 2 - 9) + "px";
          el.style.outline = "2px solid rgba(56,189,248,.8)";
          setTimeout(() => { el.style.outline = ""; }, 700);
        } catch (e) {}
      };
      const coveredBy = (el) => {
        const r = el.getBoundingClientRect();
        const top = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
        if (!top || top === el || el.contains(top) || top.contains(el)) return null;
        return label(top) || top.tagName.toLowerCase();
      };
      const guardCovered = (el, a) => {
        if (a.force) return;
        const cover = coveredBy(el);
        if (cover) throw new Error("elemento coberto por: " + cover + " (use force=true para tentar mesmo assim)");
      };
      try {
        const a = P.args || {};
        let out;
        if (P.action === "snapshot") {
          const root = a.within ? document.querySelector(a.within) : document;
          if (!root) throw new Error("within não encontrado: " + a.within);
          const limit = Math.min(a.limit ?? 200, 500);
          const all = [...root.querySelectorAll(
            "a[href],button,input,select,textarea,[role=button],[onclick],[contenteditable=true]")].filter(visible);
          const els = all.slice(0, limit);
          const elements = els.map((el, i) => { el.setAttribute("data-onethy-ref", String(i));
            const sensitive = /password|one-time-code|otp/i.test((el.type || "") + " " + (el.autocomplete || ""));
            return { ref: "e" + i, tag: el.tagName.toLowerCase(),
              type: el.getAttribute("type") || undefined, label: label(el),
              href: el.href || undefined,
              checked: (el.type === "checkbox" || el.type === "radio") ? !!el.checked : undefined,
              value: sensitive ? "[redacted]" : undefined }; });
          out = { url: location.href, title: document.title,
            text: ((root.innerText || document.body?.innerText) || "").slice(0, 8000),
            elements, omitted: Math.max(0, all.length - els.length) };
        } else if (P.action === "click") {
          const el = need(a); el.scrollIntoView({ block: "center" }); guardCovered(el, a); ghost(el); el.focus?.(); el.click();
          await sleep(600); out = { clicked: label(el), url: location.href, title: document.title };
        } else if (P.action === "fill" || P.action === "type") {
          const el = need(a); el.scrollIntoView({ block: "center" }); guardCovered(el, a); ghost(el); el.focus();
          if (P.action === "fill" || a.mode === "fill") {
            const proto = el.tagName === "TEXTAREA" ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
            const setter = Object.getOwnPropertyDescriptor(proto, "value")?.set;
            if (setter && "value" in el) setter.call(el, a.text); else el.value = a.text;
            fire(el, "input"); fire(el, "change");
          } else {
            document.execCommand("selectAll", false, null);
            for (const ch of a.text) { document.execCommand("insertText", false, ch); await sleep(8); }
            fire(el, "input"); fire(el, "change");
          }
          if (a.submit) { el.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
            el.form?.requestSubmit?.(); await sleep(800); }
          out = { filled: label(el), url: location.href };
        } else if (P.action === "press") {
          const el = (a.ref != null || a.selector) ? need(a) : document.activeElement;
          el?.focus?.();
          for (const type of ["keydown", "keyup"])
            el?.dispatchEvent(new KeyboardEvent(type, { key: a.key, bubbles: true }));
          if (a.key === "Enter") el?.form?.requestSubmit?.();
          await sleep(400); out = { pressed: a.key, url: location.href };
        } else if (P.action === "select") {
          const el = need(a); const opts = [...el.options];
          const opt = opts.find((o) => o.value === a.value) ||
            opts.find((o) => o.text.trim().toLowerCase() === String(a.value).toLowerCase());
          if (!opt) throw new Error("opção não encontrada: " + a.value);
          el.value = opt.value; fire(el, "input"); fire(el, "change");
          out = { selected: opt.text.trim(), value: opt.value };
        } else if (P.action === "hover") {
          const el = need(a); el.scrollIntoView({ block: "center" });
          for (const type of ["mouseover", "mouseenter", "mousemove"])
            el.dispatchEvent(new MouseEvent(type, { bubbles: true }));
          await sleep(300); out = { hovered: label(el) };
        } else if (P.action === "drag") {
          const from = need({ ref: a.from_ref, selector: a.from_selector });
          const to = need({ ref: a.to_ref, selector: a.to_selector });
          const dt = new DataTransfer();
          from.dispatchEvent(new DragEvent("dragstart", { bubbles: true, dataTransfer: dt }));
          to.dispatchEvent(new DragEvent("dragenter", { bubbles: true, dataTransfer: dt }));
          to.dispatchEvent(new DragEvent("dragover", { bubbles: true, dataTransfer: dt }));
          to.dispatchEvent(new DragEvent("drop", { bubbles: true, dataTransfer: dt }));
          from.dispatchEvent(new DragEvent("dragend", { bubbles: true, dataTransfer: dt }));
          await sleep(400); out = { dragged: label(from), to: label(to), url: location.href };
        } else if (P.action === "scroll") {
          if (a.ref != null) need(a).scrollIntoView({ block: "center" });
          else { const amt = a.amount ?? Math.round(innerHeight * 0.8);
            if (a.direction === "top") scrollTo(0, 0);
            else if (a.direction === "bottom") scrollTo(0, document.body.scrollHeight);
            else scrollBy(0, a.direction === "up" ? -amt : amt); }
          await sleep(300); out = { scrollY: Math.round(scrollY), url: location.href };
        } else if (P.action === "wait_for") {
          const deadline = Date.now() + Math.min(a.timeout_ms ?? 10000, 20000);
          let found = false;
          while (Date.now() < deadline) {
            if (a.selector && document.querySelector(a.selector)) { found = true; break; }
            if (a.text && document.body?.innerText.includes(a.text)) { found = true; break; }
            if (!a.selector && !a.text) { await sleep(Math.min(a.timeout_ms ?? 1000, 20000)); found = true; break; }
            await sleep(250);
          }
          out = { found, url: location.href, title: document.title };
          if (!found) throw new Error("wait_for: condição não apareceu no prazo");
        } else if (P.action === "dialog") {
          const mode = a.mode || "status";
          if (mode === "accept" || mode === "auto_accept") localStorage.setItem("onethy-dialog-mode", "accept");
          if (mode === "dismiss" || mode === "auto_dismiss") localStorage.setItem("onethy-dialog-mode", "dismiss");
          if (a.prompt_value != null) localStorage.setItem("onethy-dialog-prompt-value", String(a.prompt_value));
          out = { mode: localStorage.getItem("onethy-dialog-mode") || "accept",
            auto: mode.startsWith("auto_"),
            note: "hook instalado no início da página; vale para alert/confirm/prompt desta origem" };
        } else if (P.action === "upload") {
          let el = need(a);
          if (el.tagName !== "INPUT" || el.type !== "file") {
            el = el.querySelector?.('input[type="file"]') ||
              (el.id && document.querySelector('input[type="file"][id="' + CSS.escape(el.id) + '"]')) ||
              el.closest("form")?.querySelector('input[type="file"]') ||
              document.querySelector('input[type="file"]');
          }
          if (!el) throw new Error("input[type=file] não encontrado para upload");
          const dt = new DataTransfer();
          const files = a.files?.length ? a.files : [{ filename: a.filename, content_b64: a.content_b64 }];
          let total = 0;
          for (const f of files) {
            const bin = atob(f.content_b64); const bytes = new Uint8Array(bin.length);
            for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
            total += bytes.length;
            dt.items.add(new File([bytes], f.filename || "upload.bin"));
          }
          el.files = dt.files;
          fire(el, "input"); fire(el, "change");
          out = { uploaded: files.map((f) => f.filename), count: files.length, size: total, multiple: !!el.multiple };
        } else if (P.action === "capture") {
          localStorage.setItem("onethy-capture-" + a.kind, a.enabled ? "1" : "0");
          out = { kind: a.kind, enabled: !!a.enabled, origin: location.origin };
        } else if (P.action === "emulate") {
          const applied = {};
          if (a.color_scheme) {
            document.documentElement.style.colorScheme = a.color_scheme;
            applied.color_scheme = a.color_scheme;
          }
          if (a.viewport_width) {
            let meta = document.querySelector('meta[name="viewport"]');
            if (!meta) { meta = document.createElement("meta"); meta.name = "viewport"; document.head.appendChild(meta); }
            meta.content = "width=" + a.viewport_width + ", initial-scale=1";
            applied.viewport_width = a.viewport_width;
          }
          if (a.geolocation && navigator.geolocation) {
            const pos = { coords: { latitude: a.geolocation.latitude, longitude: a.geolocation.longitude,
              accuracy: 10, altitude: null, altitudeAccuracy: null, heading: null, speed: null },
              timestamp: Date.now() };
            navigator.geolocation.getCurrentPosition = (ok) => ok && ok(pos);
            navigator.geolocation.watchPosition = (ok) => { ok && ok(pos); return 0; };
            applied.geolocation = a.geolocation;
          }
          out = { applied, user_agent: navigator.userAgent,
            note: "emulação parcial na página; user agent nativo não muda no WebView" };
        } else if (P.action === "webmcp") {
          const mc = navigator.modelContext || document.modelContext || window.modelContext;
          if (!mc) throw new Error("esta página não oferece WebMCP");
          if ((a.action || "list") === "list") {
            const tools = mc.listTools ? await mc.listTools() : (mc.tools || []);
            out = { tools: JSON.parse(JSON.stringify(tools || [])) };
          } else {
            const result = mc.callTool ? await mc.callTool(a.name, a.args || {})
              : await mc.invoke?.(a.name, a.args || {});
            out = { result: result === undefined ? null : JSON.parse(JSON.stringify(result)) };
          }
        } else if (P.action === "settings") {
          const key = "onethy-browser-settings";
          let current = {};
          try { current = JSON.parse(localStorage.getItem(key) || "{}"); } catch (e) {}
          if (a.settings) { current = { ...current, ...a.settings };
            localStorage.setItem(key, JSON.stringify(current)); }
          out = { settings: { group: "Agentes", agent_cursor: true, collapse_group: false, ...current } };
        } else if (P.action === "eval" || P.action === "execute") {
          const value = await (0, eval)(a.script);
          out = { result: value === undefined ? null :
            (typeof value === "object" ? JSON.parse(JSON.stringify(value)) : value),
            url: location.href };
        } else if (P.action === "back") { history.back(); await sleep(700);
          out = { url: location.href, title: document.title };
        } else if (P.action === "forward") { history.forward(); await sleep(700);
          out = { url: location.href, title: document.title };
        } else if (P.action === "reload") { out = { reloading: location.href };
          await post(true, out); location.reload(); return;
        } else { throw new Error("ação desconhecida: " + P.action); }
        await post(true, out);
      } catch (err) { await post(false, null, String(err?.message || err)); }
    })();`;
  }

  async function completeBrowserCommand(id, ok, output, error) {
    try {
      await api("/api/browser-native/result", {
        method: "POST",
        body: JSON.stringify({ id, ok, output: output ?? null, error: error ?? null }),
      });
    } catch { /* server fora: tool dá timeout claro */ }
  }

  async function runBrowserCommand(cmd) {
    const invoke = tauriInvoke();
    if (!invoke) {
      await completeBrowserCommand(cmd.id, false, null,
        "navegador nativo só existe no app desktop (Tauri)");
      return;
    }
    try {
      if (cmd.action === "navigate") {
        await openBrowserDrawer();
        if (cmd.args?.new_tab) newBrowserTab("", "agent", cmd.args?.group || "Agentes");
        else if (cmd.args?.tab != null && browserTabs.some((t) => t.id === cmd.args.tab)) {
          await activateBrowserTab(cmd.args.tab);
        }
        await navigateNativeBrowser(cmd.args?.url || "about:blank",
          { owner: "agent", group: cmd.args?.group || "Agentes" });
        await new Promise((r) => setTimeout(r, 900));
        await completeBrowserCommand(cmd.id, true,
          { url: nativeBrowserUrl(), open: nativeBrowserOpen(), tab: activeTabId });
        return;
      }
      if (cmd.action === "tabs") {
        await openBrowserDrawer();
        const act = cmd.args?.action || "list";
        if (act === "new") {
          newBrowserTab("", "agent", cmd.args?.group || "Agentes");
          await navigateNativeBrowser(cmd.args?.url || "about:blank", { owner: "agent" });
          await new Promise((r) => setTimeout(r, 900));
        } else if (act === "close") {
          const id = cmd.args?.tab ?? activeTabId;
          if (id != null) await closeBrowserTab(id);
        } else if (act === "activate" || act === "switch") {
          const id = cmd.args?.tab;
          if (id != null && browserTabs.some((t) => t.id === id)) {
            await activateBrowserTab(id);
          }
        }
        await completeBrowserCommand(cmd.id, true, {
          tabs: browserTabs.map((t) => ({
            id: t.id, url: t.url, title: tabTitle(t), active: t.id === activeTabId,
            owner: t.owner || "user", group: t.group || "Você",
          })),
          handoff: browserAgentStatus?.handoff || null,
          active: activeTabId,
        });
        return;
      }
      if (cmd.action === "screenshot") {
        if (!nativeBrowserOpen()) {
          await completeBrowserCommand(cmd.id, false, null,
            "navegador nativo fechado: use browser_navigate primeiro");
          return;
        }
        try { await invoke("browser_native_eval", { tab: activeTabId,
          script: "document.getElementById('__onethy_cursor')?.remove()" }); } catch { /* ok */ }
        const path = await invoke("browser_native_screenshot",
          { tab: activeTabId, path: cmd.args?.path || "screenshot.png" });
        await completeBrowserCommand(cmd.id, true, { path, url: nativeBrowserUrl() });
        return;
      }
      if (cmd.action === "pdf") {
        if (!nativeBrowserOpen()) {
          await completeBrowserCommand(cmd.id, false, null,
            "navegador nativo fechado: use browser_navigate primeiro");
          return;
        }
        const path = await invoke("browser_native_pdf",
          { tab: activeTabId, path: cmd.args?.path || "page.pdf" });
        await completeBrowserCommand(cmd.id, true, { path, url: nativeBrowserUrl() });
        return;
      }
      if (cmd.action === "handoff") {
        await openBrowserDrawer();
        browserGroupCollapsed = false;
        renderBrowserAgentStatus({ ...(browserAgentStatus || {}),
          agent_state: "waiting", badge: "WAIT", browser_open: nativeBrowserOpen(),
          handoff: { id: cmd.id, message: cmd.args?.message,
            url: nativeBrowserUrl(), started_ms: Date.now() } });
        els.browserOutput.textContent = "✋ Sua vez: conclua na página e clique em Continue.";
        return; // só Continue/Cancelar libera o agente
      }
      if (cmd.action === "settings" && !nativeBrowserOpen()) {
        let current = { group: "Agentes", agent_cursor: true, collapse_group: false };
        try { current = { ...current,
          ...JSON.parse(localStorage.getItem("onethy-browser-settings") || "{}") }; } catch { /* ok */ }
        if (cmd.args?.settings) {
          current = { ...current, ...cmd.args.settings };
          try { localStorage.setItem("onethy-browser-settings", JSON.stringify(current)); } catch { /* ok */ }
        }
        await completeBrowserCommand(cmd.id, true, { settings: current });
        return;
      }
      if (!nativeBrowserOpen()) {
        await completeBrowserCommand(cmd.id, false, null,
          "navegador nativo fechado: use browser_navigate primeiro (abre o drawer)");
        return;
      }
      // Demais ações: script estruturado na página posta o resultado sozinho.
      await invoke("browser_native_eval", {
        tab: activeTabId,
        script: browserPageScript(cmd.id, cmd.action, cmd.args || {}),
      });
    } catch (err) {
      await completeBrowserCommand(cmd.id, false, null, String(err?.message || err));
    }
  }

  let browserBridgeStarted = false;
  async function startBrowserBridge() {
    if (browserBridgeStarted || !tauriInvoke()) return;
    // Executor oficial é o processo desktop Rust: se ele está vivo,
    // o drawer não disputa claim da fila nem sobrescreve heartbeat.
    try {
      const status = await api("/api/browser-native/status");
      if (status?.executor === "desktop-rust" && status?.desktop_connected) {
        renderBrowserAgentStatus(status);
        setInterval(() => void api("/api/browser-native/status")
          .then(renderBrowserAgentStatus).catch(() => {}), 1000);
        return;
      }
    } catch { /* sem status: segue o caminho legado */ }
    browserBridgeStarted = true;
    const heartbeat = () => void api("/api/browser-native/heartbeat", {
      method: "POST",
      body: JSON.stringify({ open: nativeBrowserOpen(), url: nativeBrowserUrl() }),
    }).then((data) => {
      renderBrowserAgentStatus(data);
      let changed = false;
      for (const [id, meta] of Object.entries(data?.meta || {})) {
        const tab = browserTabs.find((t) => t.id === Number(id));
        if (!tab) continue;
        if (meta.title && tab.title !== meta.title) { tab.title = meta.title; changed = true; }
        if (meta.favicon && tab.favicon !== meta.favicon) { tab.favicon = meta.favicon; changed = true; }
      }
      if (changed) renderBrowserTabs();
    }).catch(() => {});
    heartbeat();
    setInterval(heartbeat, 3000);
    setInterval(() => void api("/api/browser-native/status")
      .then(renderBrowserAgentStatus).catch(() => {}), 1000);
    if (els.browserGroupChip) els.browserGroupChip.onclick = () => {
      browserGroupCollapsed = !browserGroupCollapsed; renderBrowserTabs();
    };
    if (els.agentBadge) els.agentBadge.onclick = () => {
      if (browserAgentStatus?.agent_state === "running" ||
          browserAgentStatus?.agent_state === "waiting") {
        void cancelBrowserAgent("usuário clicou no badge e retomou a aba");
      }
    };
    if (els.browserAgentStop) els.browserAgentStop.onclick =
      () => void cancelBrowserAgent("usuário clicou em Parar");
    if (els.handoffContinue) els.handoffContinue.onclick = async () => {
      const id = browserAgentStatus?.handoff?.id;
      if (!id) return;
      await completeBrowserCommand(id, true, {
        continued: true, outcome: "continued", url: nativeBrowserUrl(),
        open: nativeBrowserOpen(), tab: activeTabId,
        note: "usuário clicou Continue; releia a página com browser_snapshot antes de agir",
      });
      els.browserOutput.textContent = "Continue recebido — agente retomando.";
    };
    if (els.browserHandoffCancel) els.browserHandoffCancel.onclick =
      () => void cancelBrowserAgent("usuário cancelou o handoff");
    for (;;) {
      try {
        const data = await api("/api/browser-native/pending");
        for (const cmd of data?.commands ?? []) await runBrowserCommand(cmd);
      } catch { await new Promise((r) => setTimeout(r, 2000)); }
    }
  }

  async function doSearch() {
    const q = prompt("Buscar:");
    if (!q) return;
    const data = await api("/api/experimental/semantic/search", {
      method: "POST",
      body: JSON.stringify({ query: q, limit: 20 }),
    });
    els.modalTitle.textContent = "Search Results";
    els.modalBody.innerHTML = "";
    const pre = document.createElement("pre");
    pre.textContent = JSON.stringify(data, null, 2);
    els.modalBody.appendChild(pre);
    els.modal.showModal();
  }

  async function createVoiceSession() {
    if (!currentSessionId) return;
    const data = await startRealtimeVoice();
    els.modalTitle.textContent = "Voice Session";
    els.modalBody.innerHTML = "";
    const hint = document.createElement("p");
    hint.textContent = "Conectado ao WebRTC realtime. Fale para enviar áudio; respostas de áudio serão reproduzidas.";
    const close = document.createElement("button");
    close.className = "btn danger";
    close.textContent = "Encerrar voz";
    close.onclick = () => stopRealtimeVoice();
    els.modalBody.append(hint, close);
    els.modal.showModal();
    return data;
  }

  function stopRealtimeVoice() {
    if (voiceDataChannel) {
      voiceDataChannel.close();
      voiceDataChannel = null;
    }
    if (voicePeer) {
      voicePeer.close();
      voicePeer = null;
    }
    const audio = document.getElementById("realtime-voice-audio");
    if (audio) {
      audio.pause();
      audio.srcObject = null;
      audio.remove();
    }
    if (voiceStream) {
      for (const track of voiceStream.getTracks()) track.stop();
      voiceStream = null;
    }
    if (els.voiceToggle) els.voiceToggle.textContent = "Voice";
  }

  async function startRealtimeVoice() {
    stopRealtimeVoice();
    try {
      if (!navigator.mediaDevices?.getUserMedia || !window.RTCPeerConnection) throw new Error("WebRTC voice is not supported in this environment");
      voicePeer = new RTCPeerConnection();
      voiceDataChannel = voicePeer.createDataChannel("oai-events");
    voiceDataChannel.onmessage = (event) => {
      try {
        const message = JSON.parse(event.data);
        if (message.type === "response.text.delta" || message.type === "conversation.item.input_audio_transcription.completed") {
          const text = message.delta || message.transcript || "";
          if (text) els.promptInput.value += text;
        }
        if (message.type === "error") console.error("Realtime voice error", message.error || message);
      } catch (_) {}
    };
    voicePeer.ontrack = (event) => {
      let audio = document.getElementById("realtime-voice-audio");
      if (!audio) {
        audio = document.createElement("audio");
        audio.id = "realtime-voice-audio";
        audio.autoplay = true;
        audio.style.display = "none";
        document.body.appendChild(audio);
      }
      audio.srcObject = event.streams[0];
      void audio.play().catch((error) => console.warn("Voice playback needs interaction", error));
    };
    voiceStream = await navigator.mediaDevices.getUserMedia({ audio: true });
    for (const track of voiceStream.getAudioTracks()) voicePeer.addTrack(track, voiceStream);
    if (!window.OnethyVoiceSignaling?.negotiateRealtimeVoice) throw new Error("Voice signaling module did not load");
    await window.OnethyVoiceSignaling.negotiateRealtimeVoice({ peer: voicePeer, api });
    voicePeer.onconnectionstatechange = () => {
      if (voicePeer?.connectionState === "connected" && els.voiceToggle) els.voiceToggle.textContent = "Voice: On";
      if (["failed", "closed", "disconnected"].includes(voicePeer?.connectionState) && els.voiceToggle) els.voiceToggle.textContent = "Voice";
    };
    return { ok: true, transport: "webrtc" };
    } catch (error) {
      stopRealtimeVoice();
      throw error;
    }
  }

  async function toggleVoiceDictation() {
    if (!currentSessionId) return;
    if (voiceRecorder && voiceRecorder.state === "recording") {
      voiceRecorder.stop();
      return;
    }
    if (!navigator.mediaDevices?.getUserMedia || !window.MediaRecorder) {
      alert("Gravação de áudio não suportada neste ambiente.");
      return;
    }
    const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
    voiceChunks = [];
    voiceRecorder = new MediaRecorder(stream);
    els.voiceRecToggle.textContent = "Stop Dictate";
    voiceRecorder.ondataavailable = (ev) => { if (ev.data && ev.data.size > 0) voiceChunks.push(ev.data); };
    voiceRecorder.onstop = async () => {
      els.voiceRecToggle.textContent = "Dictate";
      for (const t of stream.getTracks()) t.stop();
      const blob = new Blob(voiceChunks, { type: voiceRecorder.mimeType || "audio/webm" });
      const dataUrl = await new Promise((resolve, reject) => {
        const r = new FileReader();
        r.onload = () => resolve(String(r.result || ""));
        r.onerror = () => reject(r.error || new Error("read failed"));
        r.readAsDataURL(blob);
      });
      const base64 = String(dataUrl).split(",")[1] || "";
      const mime = (voiceRecorder.mimeType || "audio/webm").split(";")[0];
      const result = await api("/api/experimental/voice/transcribe", {
        method: "POST",
        body: JSON.stringify({ audioBase64: base64, mime, language: "pt" }),
      });
      const text = result?.data?.text || result?.text || "";
      if (text) {
        els.promptInput.value = (els.promptInput.value ? els.promptInput.value + " " : "") + text;
        els.promptInput.focus();
      } else {
        alert("Nenhum texto transcrito.");
      }
    };
    voiceRecorder.start();
  }

  async function doCompact() {
    if (!currentSessionId) return;
    await api(`/api/session/${currentSessionId}/compact`, { method: "POST" });
    await loadMessages();
  }
  async function doUndo() {
    if (!currentSessionId) return;
    await api(`/api/session/${currentSessionId}/revert/stage`, {
      method: "POST",
      body: JSON.stringify({ messageID: null, files: true }),
    }).catch(() => {});
    await api(`/api/session/${currentSessionId}/revert/commit`, { method: "POST" }).catch(() => {});
    await loadMessages();
  }
  async function doRename() {
    if (!currentSessionId) return;
    const title = prompt("New title:");
    if (!title) return;
    await api(`/api/session/${currentSessionId}`, {
      method: "PATCH",
      body: JSON.stringify({ title }),
    });
    await loadSessions();
  }
  async function doImport(file) {
    if (!file) return;
    const payload = JSON.parse(await file.text());
    const result = await window.OnethyDesktopActions.importSession(fetch, apiBase, payload);
    const imported = result?.data || result;
    await loadSessions();
    if (imported?.id) await openSession(imported.id);
    return imported;
  }

  async function openSession(id) {
    currentSessionId = id;
    await loadMessages();
  }

  async function doExport() {
    if (!currentSessionId) return;
    const markdown = await window.OnethyDesktopActions.exportSessionMarkdown(fetch, apiBase, currentSessionId);
    const blob = new Blob([markdown], { type: "text/markdown;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const link = document.createElement("a");
    link.href = url;
    link.download = `${currentSessionId}.md`;
    document.body.appendChild(link);
    link.click();
    link.remove();
    URL.revokeObjectURL(url);
    return markdown;
  }

  async function loadSavedPermissions() {
    const data = await api("/api/permission/saved");
    els.modalTitle.textContent = "Saved Permissions";
    els.modalBody.innerHTML = "";
    const list = Array.isArray(data?.data) ? data.data : (Array.isArray(data) ? data : []);
    if (!list.length) {
      const p = document.createElement("p");
      p.textContent = "No saved permission rules.";
      els.modalBody.appendChild(p);
    } else {
      for (const item of list) {
        const row = document.createElement("div");
        row.style.display = "flex";
        row.style.gap = "8px";
        row.style.marginBottom = "8px";
        const txt = document.createElement("span");
        txt.textContent = `${item.effect} ${item.action} ${item.resource || "*"}`;
        const del = document.createElement("button");
        del.className = "btn ghost";
        del.textContent = "Delete";
        del.onclick = async () => {
          await api(`/api/permission/saved/${item.id}`, { method: "DELETE" });
          await loadSavedPermissions();
        };
        row.append(txt, del);
        els.modalBody.appendChild(row);
      }
    }
    els.modal.showModal();
  }

  async function loadDiffs() {
    if (!currentSessionId) return;
    const diffs = await api(`/api/session/${currentSessionId}/diff`);
    els.modalTitle.textContent = "Diffs";
    els.modalBody.innerHTML = "";
    const pre = document.createElement("pre");
    pre.textContent = JSON.stringify(diffs, null, 2);
    els.modalBody.appendChild(pre);
    els.modal.showModal();
  }

  async function readFilesAsAttachments(fileList) {
    const files = [];
    for (const file of Array.from(fileList || [])) {
      const data = await new Promise((resolve, reject) => {
        const reader = new FileReader();
        reader.onload = () => resolve(String(reader.result || ""));
        reader.onerror = () => reject(reader.error || new Error("read failed"));
        reader.readAsDataURL(file);
      });
      files.push({ name: file.name, mime: file.type || "application/octet-stream", data });
    }
    return files;
  }

  async function sendPrompt() {
    const text = els.promptInput.value.trim();
    if ((!text && !(els.fileInput?.files?.length) && !pendingAttachments.length) || !currentSessionId) return;
    const attachments = await readFilesAsAttachments(els.fileInput?.files || []);
    els.promptInput.value = "";
    if (els.fileInput) els.fileInput.value = "";
    if (els.pendingFiles) els.pendingFiles.textContent = "";
    streamingText = "";
    if (text.startsWith("/")) {
      const parts = text.slice(1).split(/\\s+/);
      const name = parts[0].toLowerCase();
      if (name === "edit") {
        const replacement = parts.slice(1).join(" ");
        if (!replacement) return;
        const msgs = await api(`/api/session/${currentSessionId}/message`);
        const list = Array.isArray(msgs?.data) ? msgs.data : (Array.isArray(msgs) ? msgs : []);
        let lastUser = null;
        for (let i = list.length - 1; i >= 0; i--) {
          if (list[i].type === "user" || list[i].role === "user") { lastUser = list[i]; break; }
        }
        if (lastUser) {
          await api(`/api/session/${currentSessionId}/revert/stage`, {
            method: "POST",
            body: JSON.stringify({ messageID: lastUser.id, files: true }),
          });
          await api(`/api/session/${currentSessionId}/revert/commit`, { method: "POST" });
          await api(`/api/session/${currentSessionId}/prompt`, {
            method: "POST",
            body: JSON.stringify({ text: replacement, files: attachments.length ? attachments : undefined }),
          });
        }
        await loadMessages();
        return;
      }
      if (name === "regenerate" || name === "regen") {
        const msgs = await api(`/api/session/${currentSessionId}/message`);
        const list = Array.isArray(msgs?.data) ? msgs.data : (Array.isArray(msgs) ? msgs : []);
        let lastUser = null;
        for (let i = list.length - 1; i >= 0; i--) {
          if (list[i].type === "user" || list[i].role === "user") { lastUser = list[i]; break; }
        }
        if (lastUser) {
          await api(`/api/session/${currentSessionId}/revert/stage`, {
            method: "POST",
            body: JSON.stringify({ messageID: lastUser.id, files: true }),
          });
          await api(`/api/session/${currentSessionId}/revert/commit`, { method: "POST" });
          await api(`/api/session/${currentSessionId}/prompt`, {
            method: "POST",
            body: JSON.stringify({ text: lastUser.text || lastUser.content || "", files: lastUser.files || undefined }),
          });
        }
        await loadMessages();
        return;
      }
      const args = parts.slice(1).join(" ");
      await api(`/api/session/${currentSessionId}/command`, {
        method: "POST",
        body: JSON.stringify({ command: name, arguments: args }),
      });
      await loadMessages();
      return;
    }
    // Prefer V2 prompt endpoint when attachments present; fallback to legacy endpoint.
    if (attachments.length) {
      await api(`/api/session/${currentSessionId}/prompt`, {
        method: "POST",
        body: JSON.stringify({ text, files: [...pendingAttachments, ...attachments] }),
      });
      pendingAttachments = [];
    } else if (pendingAttachments.length) {
      await api(`/api/session/${currentSessionId}/prompt`, {
        method: "POST",
        body: JSON.stringify({ text, files: pendingAttachments }),
      });
      pendingAttachments = [];
    } else {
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
    void startBrowserBridge();
  }

  els.sendBtn.onclick = () => void sendPrompt();
  function updatePendingFilesLabel() {
    const n = (els.fileInput?.files?.length || 0) + pendingAttachments.length;
    if (els.pendingFiles) els.pendingFiles.textContent = n ? `${n} anexo(s)` : "";
  }

  els.promptInput.addEventListener("paste", async (ev) => {
    const items = Array.from(ev.clipboardData?.items || []);
    const imageItems = items.filter((it) => it.type && it.type.startsWith("image/"));
    if (!imageItems.length) return;
    for (const item of imageItems) {
      const file = item.getAsFile();
      if (!file) continue;
      const data = await new Promise((resolve, reject) => {
        const reader = new FileReader();
        reader.onload = () => resolve(String(reader.result || ""));
        reader.onerror = () => reject(reader.error || new Error("read failed"));
        reader.readAsDataURL(file);
      });
      pendingAttachments.push({ name: file.name || `pasted-${Date.now()}.png`, mime: file.type || "image/png", data });
    }
    updatePendingFilesLabel();
  });

  if (els.fileInput) {
    els.fileInput.addEventListener("change", () => updatePendingFilesLabel());
  }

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
  if (els.permNever) els.permNever.onclick = () => void resolvePerm("reject_always");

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

  const toggleBrowserDrawer = async () => {
    if (els.browserDrawer.classList.contains("hidden")) await openBrowserDrawer();
    else await closeBrowserDrawer();
  };
  els.browserToggle.onclick = toggleBrowserDrawer;
  els.browserGo.onclick = () => void navigateNativeBrowser(els.browserUrl.value);
  if (els.browserStar) els.browserStar.onclick = () => {
    const tab = activeTab();
    if (!tab?.url) return;
    const list = loadBookmarks();
    if (isBookmarked(tab.url)) {
      saveBookmarks(list.filter((b) => b.url !== tab.url));
    } else {
      saveBookmarks([{ url: tab.url, title: tabTitle(tab), favicon: tab.favicon || "" }, ...list]);
    }
  };
  if (els.browserBookmarksBtn) els.browserBookmarksBtn.onclick = () => {
    renderBookmarks();
    els.browserBookmarks.classList.toggle("hidden");
  };
  els.browserUrl.addEventListener("keydown", (e) => {
    if (e.key === "Enter") { e.preventDefault(); void navigateNativeBrowser(els.browserUrl.value); }
  });
  document.getElementById("browser-find-btn").onclick = () => openFindBar();
  document.getElementById("browser-find-next").onclick = () => findInPage(false);
  document.getElementById("browser-find-prev").onclick = () => findInPage(true);
  document.getElementById("browser-find-close").onclick = () => closeFindBar();
  els.browserFindInput.addEventListener("keydown", (e) => {
    if (e.key === "Enter") { e.preventDefault(); findInPage(e.shiftKey); }
    if (e.key === "Escape") closeFindBar();
  });
  document.getElementById("browser-zoom-in").onclick = () => void setBrowserZoom(0.1);
  document.getElementById("browser-zoom-out").onclick = () => void setBrowserZoom(-0.1);
  els.browserUrl.addEventListener("focus", () => renderBrowserHistory(els.browserUrl.value));
  els.browserUrl.addEventListener("input", () => renderBrowserHistory(els.browserUrl.value));
  els.browserUrl.addEventListener("blur", () => setTimeout(hideBrowserHistory, 150));
  document.addEventListener("keydown", (e) => {
    if (els.browserDrawer.classList.contains("hidden")) return;
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "f") {
      e.preventDefault(); openFindBar();
    } else if ((e.ctrlKey || e.metaKey) && (e.key === "+" || e.key === "=")) {
      e.preventDefault(); void setBrowserZoom(0.1);
    } else if ((e.ctrlKey || e.metaKey) && e.key === "-") {
      e.preventDefault(); void setBrowserZoom(-0.1);
    } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "t") {
      e.preventDefault(); newBrowserTab(); els.browserUrl.focus();
    }
  });
  els.browserStage.addEventListener("wheel", (e) => {
    if (e.ctrlKey) { e.preventDefault(); void setBrowserZoom(e.deltaY < 0 ? 0.1 : -0.1); }
  }, { passive: false });
  els.browserBack.onclick = () => void nativeBrowserEval("history.back()");
  els.browserForward.onclick = () => void nativeBrowserEval("history.forward()");
  els.browserReload.onclick = () => void nativeBrowserEval("location.reload()");
  for (const btn of document.querySelectorAll("[data-browser-url]")) {
    btn.onclick = () => void navigateNativeBrowser(btn.dataset.browserUrl);
  }
  new ResizeObserver(() => void syncNativeBrowserBounds()).observe(els.browserStage);
  window.addEventListener("resize", () => void syncNativeBrowserBounds());
  // WebView nativo fica sempre por cima: esconde enquanto o modal esta aberto.
  els.modal.addEventListener("toggle", () => {
    if (!nativeBrowserOpen()) return;
    if (els.modal.open) {
      void tauriInvoke()?.("browser_native_show", { tab: activeTabId, visible: false }).catch(() => {});
    } else {
      void showOnlyActiveTab();
    }
  });
  if (els.diffsToggle) els.diffsToggle.onclick = async () => { await loadDiffs(); };
  if (els.voiceToggle) els.voiceToggle.onclick = async () => { await createVoiceSession(); };
  if (els.voiceRecToggle) els.voiceRecToggle.onclick = async () => { await toggleVoiceDictation(); };
  if (els.searchToggle) els.searchToggle.onclick = async () => { await doSearch(); };
  if (els.compactToggle) els.compactToggle.onclick = async () => { await doCompact(); };
  if (els.undoToggle) els.undoToggle.onclick = async () => { await doUndo(); };
  if (els.renameToggle) els.renameToggle.onclick = async () => { await doRename(); };
  if (els.exportToggle) els.exportToggle.onclick = async () => { await doExport(); };
  if (els.importToggle && els.importFile) {
    els.importToggle.onclick = () => els.importFile.click();
    els.importFile.onchange = async () => {
      const file = els.importFile.files?.[0];
      els.importFile.value = "";
      if (!file) return;
      try { await doImport(file); } catch (error) { alert(error.message || String(error)); }
    };
  }
  if (els.permsToggle) els.permsToggle.onclick = async () => { await loadSavedPermissions(); };
  els.browserClose.onclick = () => void closeBrowserDrawer();
  els.modalClose.onclick = () => els.modal.close();

  void boot();
})();
