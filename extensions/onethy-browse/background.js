const DEFAULT_WS = "ws://127.0.0.1:4097/api/browser/extension/ws";
let ws = null;
let reconnectTimer = null;
let agentGroupId = null;

async function getWsUrl() {
  const res = await chrome.storage.local.get({ wsUrl: DEFAULT_WS });
  return res.wsUrl || DEFAULT_WS;
}

function send(msg) {
  if (ws && ws.readyState === WebSocket.OPEN) {
    ws.send(JSON.stringify(msg));
  }
}

async function publishTabs() {
  const tabs = await chrome.tabs.query({});
  send({
    type: "tabs",
    tabs: tabs.map((t) => ({
      id: String(t.id),
      title: t.title || "",
      url: t.url || "",
      active: Boolean(t.active),
      windowId: t.windowId,
    })),
  });
}

async function ensureAgentGroup(tabId) {
  try {
    if (agentGroupId !== null) {
      await chrome.tabs.group({ groupId: agentGroupId, tabIds: [tabId] });
      return;
    }
    const gid = await chrome.tabs.group({ tabIds: [tabId] });
    agentGroupId = gid;
    await chrome.tabGroups.update(gid, {
      title: "OnethyCode",
      color: "blue",
      collapsed: true,
    });
  } catch (_) {
    agentGroupId = null;
  }
}

async function runCommand(action, params = {}) {
  if (action === "tabs.list") {
    const tabs = await chrome.tabs.query({});
    return tabs.map((t) => ({ id: String(t.id), title: t.title || "", url: t.url || "", active: Boolean(t.active) }));
  }
  if (action === "tabs.open") {
    const tab = await chrome.tabs.create({ url: params.url || "about:blank", active: Boolean(params.focus) });
    if (tab.id !== undefined) await ensureAgentGroup(tab.id);
    await publishTabs();
    return { id: String(tab.id), url: tab.url || params.url || "about:blank", title: tab.title || "" };
  }
  if (action === "navigate") {
    const tabId = Number(params.tabId || params.tabID);
    const tab = await chrome.tabs.update(tabId, { url: params.url });
    await publishTabs();
    return { id: String(tab.id), url: tab.url || params.url, title: tab.title || "" };
  }
  if (action === "evaluate") {
    const tabId = Number(params.tabId || params.tabID);
    const [res] = await chrome.scripting.executeScript({
      target: { tabId },
      func: (code) => {
        try { return { ok: true, value: eval(code) }; } catch (e) { return { ok: false, error: String(e) }; }
      },
      args: [String(params.expression || params.script || "document.title")],
    });
    return res?.result ?? null;
  }
  if (action === "snapshot") {
    const tabId = Number(params.tabId || params.tabID);
    const [res] = await chrome.scripting.executeScript({
      target: { tabId },
      func: () => {
        const items = [];
        let i = 1;
        for (const el of document.querySelectorAll("a,button,input,select,textarea,[role='button'],h1,h2")) {
          if (i > 120) break;
          const r = el.getBoundingClientRect();
          if (r.width === 0 && r.height === 0) continue;
          const ref = "e" + i++;
          el.setAttribute("data-onethy-ref", ref);
          items.push({ ref, tag: el.tagName.toLowerCase(), text: (el.innerText || el.value || el.getAttribute("aria-label") || "").trim().slice(0, 80) });
        }
        return { title: document.title, url: location.href, refs: items };
      },
    });
    return res?.result ?? null;
  }
  if (action === "click") {
    const tabId = Number(params.tabId || params.tabID);
    const sel = String(params.selector || params.ref || "");
    const [res] = await chrome.scripting.executeScript({
      target: { tabId },
      func: (target) => {
        const q = /^@?e\d+$/.test(target) ? `[data-onethy-ref="${target.replace(/^@/, "")}"]` : target;
        const el = document.querySelector(q);
        if (!el) return "not_found";
        el.click();
        return "clicked";
      },
      args: [sel],
    });
    return res?.result ?? "not_found";
  }
  throw new Error("Ação não suportada: " + action);
}

async function connect() {
  if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) return;
  const url = await getWsUrl();
  try {
    ws = new WebSocket(url);
  } catch (_) {
    scheduleReconnect();
    return;
  }
  ws.onopen = async () => {
    const ua = navigator.userAgent;
    const browser = ua.includes("Edg/") ? "Microsoft Edge" : ua.includes("Brave") ? "Brave" : "Chromium";
    send({ type: "hello", browser });
    await publishTabs();
    chrome.storage.local.set({ connected: true });
  };
  ws.onmessage = async (event) => {
    let msg;
    try { msg = JSON.parse(event.data); } catch (_) { return; }
    if (msg.type === "command" && msg.id) {
      try {
        const result = await runCommand(msg.action, msg.params || {});
        send({ type: "result", id: msg.id, result });
      } catch (err) {
        send({ type: "result", id: msg.id, result: { error: String(err) } });
      }
    }
  };
  ws.onclose = () => {
    chrome.storage.local.set({ connected: false });
    ws = null;
    scheduleReconnect();
  };
  ws.onerror = () => {
    try { ws.close(); } catch (_) {}
  };
}

function scheduleReconnect() {
  clearTimeout(reconnectTimer);
  reconnectTimer = setTimeout(connect, 4000);
}

chrome.tabs.onUpdated.addListener(() => publishTabs());
chrome.tabs.onRemoved.addListener(() => publishTabs());
chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
  if (msg.type === "reconnect") {
    if (ws) try { ws.close(); } catch (_) {}
    connect().then(() => sendResponse({ ok: true }));
    return true;
  }
  if (msg.type === "lend-current") {
    chrome.tabs.query({ active: true, currentWindow: true }, async (tabs) => {
      const t = tabs[0];
      if (t && t.id !== undefined) {
        await ensureAgentGroup(t.id);
        await publishTabs();
        sendResponse({ ok: true, tabId: t.id, title: t.title || "" });
      } else {
        sendResponse({ ok: false });
      }
    });
    return true;
  }
  return false;
});

connect();
