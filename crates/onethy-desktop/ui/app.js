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
    els.permSummary.textContent = `AprovaÃ§Ã£o solicitada: ${perm.tool} ${JSON.stringify(perm.args)}`;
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
    els.modalTitle.textContent = `MemÃ³ria: ${name}`;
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
      return `<div class="custom-errors"><strong>âš  ${errors.length} customizaÃ§Ã£o(Ãµes) com erro:</strong><pre>${escHtml(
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
          `<div class="custom-row"><span><strong>${escHtml(t.name)}</strong> (${t.kind === "agent" ? "agente" : "skill"}) â€” ${escHtml(t.description)}</span>` +
          `<button class="btn ghost small" data-install-template="${escHtml(t.id)}">${t.installed ? "Reinstalar" : "Instalar"}</button></div>`
      )
      .join("");
    return `<div class="custom-gallery"><strong>Galeria de templates</strong>${rows}
      <div class="custom-row"><span>Levar customizaÃ§Ãµes pra outra mÃ¡quina (sem segredos)</span>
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
          say(`Importado: ${report.agents} agentes, ${report.skills} skills, ${report.instructions} instruÃ§Ãµes, ${report.hooks} hooks. Pulados: ${report.skipped.length}. Erros: ${report.errors.join("; ") || "nenhum"}`);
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
        btn.textContent = "Testandoâ€¦";
        try {
          const r = await api(`/api/mcp/${encodeURIComponent(btn.dataset.testMcp)}/test`, { method: "POST", body: "{}" });
          btn.textContent = r.status === "connected" ? `âœ“ ${r.tool_count} tools` : `âœ— ${r.error || r.status}`;
        } catch (e) {
          btn.textContent = `âœ— ${e.message}`;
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
          ? items.map((a) => `${a.name} [${a.id}] (${a.source || "builtin"}) â€” effort: ${a.effort}\n  ${a.description}`).join("\n\n")
          : items.length
            ? items.map((s) => `${s.name} (${s.source})${s.keywords?.length ? ` [gatilhos: ${s.keywords.join(", ")}]` : ""}\n  ${s.description}\n  ${s.path}`).join("\n\n")
            : "Nenhuma SKILL.md encontrada. Instale um template abaixo ou crie em .onethy/skills/<nome>/SKILL.md.";
      els.modalBody.innerHTML = `${errorsHtml}<pre>${escHtml(list)}</pre>${galleryHtml(templates.filter((t) => t.kind === (kind === "agents" ? "agent" : "skill")))}`;
    } else if (kind === "instructions") {
      const docs = await api("/api/instructions");
      els.modalTitle.textContent = `InstruÃ§Ãµes (${docs.length})`;
      els.modalBody.innerHTML = `${errorsHtml}<pre>${escHtml(
        docs.length
          ? docs.map((d) => `[${d.scope}] ${d.name} (${d.path})\n${d.content}`).join("\n---\n")
          : "Nenhuma instruÃ§Ã£o encontrada."
      )}</pre>`;
    } else if (kind === "mcp") {
      const mcps = await api("/api/mcp");
      els.modalTitle.textContent = "Servidores MCP";
      const rows = mcps.length
        ? mcps
            .map(
              (m) =>
                `<div class="custom-row"><span><strong>${escHtml(m.name)}</strong> [${escHtml(m.status)}] â€” ${m.tool_count} ferramentas${m.error ? `<br><small>${escHtml(m.error)}</small>` : ""}</span>` +
                `<button class="btn ghost small" data-test-mcp="${escHtml(m.name)}">Testar</button></div>`
            )
            .join("")
        : "<p>Nenhum MCP externo configurado. O navegador nativo funciona sem MCP.</p>";
      els.modalBody.innerHTML = `${errorsHtml}<p>Navegador nativo embutido â€” o agente controla pelas tools browser_* (sem MCP externo).</p>${rows}`;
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
      els.modalBody.innerHTML = `<pre>${escHtml(tools.map((t) => `${t.name} â€” ${t.description}`).join("\n"))}</pre>`;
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

  // --- Navegador nativo OnethyCode (CEF via Browser Gateway /api/browser/ui) ---
  async function openBrowserDrawer() {
    if (!els.browserDrawer) return;
    els.browserDrawer.classList.remove("hidden");
    if (els.browserStage && !els.browserStage.querySelector("iframe[data-onethy-browser]")) {
      els.browserStage.innerHTML = "";
      const f = document.createElement("iframe");
      f.dataset.onethyBrowser = "1";
      f.src = `${apiBase}/api/browser/ui?session=`;
      f.style.cssText = "width:100%;height:100%;border:0;display:block;";
      els.browserStage.appendChild(f);
    }
  }
  async function closeBrowserDrawer() {
    if (els.browserDrawer) els.browserDrawer.classList.add("hidden");
  }
  async function refreshBrowserStatus() { /* managed lazily by Browser Gateway */ }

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
    hint.textContent = "Conectado ao WebRTC realtime. Fale para enviar Ã¡udio; respostas de Ã¡udio serÃ£o reproduzidas.";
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
      alert("GravaÃ§Ã£o de Ã¡udio nÃ£o suportada neste ambiente.");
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
    if (!els.browserDrawer) return;
    if (els.browserDrawer.classList.contains("hidden")) await openBrowserDrawer();
    else await closeBrowserDrawer();
  };
  if (els.browserToggle) els.browserToggle.onclick = toggleBrowserDrawer;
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
