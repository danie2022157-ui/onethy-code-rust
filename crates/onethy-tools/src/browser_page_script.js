// Script estruturado executado na página pelo executor Rust do desktop
// (webview.eval). Posta o resultado em {base}/api/browser-native/result.
// Fonte única: crates/onethy-tools/src/browser_bridge.rs::page_script.
function browserPageScript(id, action, args, base) {
    const payload = JSON.stringify({ id, action, args, base });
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
