// Loaded into every page the browser tab shows, before the page's own
// scripts. It reports to the app with window.ipc.postMessage(JSON), and the
// app calls back through window.__chat.
(() => {
  if (window.top !== window || window.__chat) return;
  const post = (message) => {
    try {
      window.ipc.postMessage(JSON.stringify(message));
    } catch (_) {}
  };
  const show = (value) => {
    if (typeof value === "string") return value;
    if (value instanceof Error) return value.stack || String(value);
    try {
      return JSON.stringify(value);
    } catch (_) {
      return String(value);
    }
  };

  // ── Console output and uncaught errors, for the agent to read ─────────────
  for (const level of ["log", "info", "warn", "error", "debug"]) {
    const original = console[level].bind(console);
    console[level] = (...args) => {
      post({ kind: "console", level, text: args.map(show).join(" ").slice(0, 4000) });
      original(...args);
    };
  }
  window.addEventListener("error", (e) => {
    post({ kind: "console", level: "error", text: `${e.message} (${e.filename}:${e.lineno}:${e.colno})` });
  });
  window.addEventListener("unhandledrejection", (e) => {
    post({ kind: "console", level: "error", text: `Unhandled rejection: ${show(e.reason)}` });
  });

  // ── Moves within the page: a router's, or a hash's ────────────────────────
  // No page load comes of these, so the app is told to read the address again.
  const moved = () => post({ kind: "moved" });
  for (const method of ["pushState", "replaceState"]) {
    const original = history[method];
    history[method] = function (...args) {
      const result = original.apply(this, args);
      moved();
      return result;
    };
  }
  window.addEventListener("popstate", moved);
  window.addEventListener("hashchange", moved);

  // ── Annotating: pick an element, say what should change ───────────────────
  // Everything drawn lives in a closed shadow root, so the page's styles
  // can't reach it and its scripts can't see it.
  const STYLES = ["display", "position", "width", "height", "margin", "padding", "color", "background-color",
    "font-family", "font-size", "font-weight", "line-height", "border", "border-radius", "gap", "opacity"];
  let host = null, ui = null, on = false, hovered = null, picked = null, next = 1;
  const pins = [];

  const mount = () => {
    if (host) return;
    host = document.createElement("chat-annotate");
    host.style.cssText = "all:initial;position:fixed;inset:0;pointer-events:none;z-index:2147483647";
    const root = host.attachShadow({ mode: "closed" });
    root.innerHTML = `<style>
      * { box-sizing: border-box; font: 13px/1.4 -apple-system, system-ui, sans-serif; }
      .box { position: fixed; border: 2px solid #3b82f6; background: rgba(59,130,246,.12); border-radius: 3px; display: none; }
      .tag { position: fixed; background: #1e40af; color: #fff; padding: 1px 6px; border-radius: 4px; font: 11px/18px ui-monospace, monospace; display: none; white-space: nowrap; }
      .card { position: fixed; width: 300px; background: #fff; color: #111; border: 1px solid #d4d4d8; border-radius: 10px;
        box-shadow: 0 10px 30px rgba(0,0,0,.18); padding: 10px; display: none; pointer-events: auto; }
      .card textarea { width: 100%; min-height: 64px; resize: vertical; border: 1px solid #d4d4d8; border-radius: 6px; padding: 6px 8px; outline: none; }
      .card textarea:focus { border-color: #3b82f6; }
      .row { display: flex; gap: 6px; justify-content: flex-end; align-items: center; margin-top: 8px; }
      button { border: 0; border-radius: 6px; padding: 4px 10px; cursor: pointer; background: #f4f4f5; color: #111; }
      button.add { background: #2563eb; color: #fff; }
      .pin { position: fixed; width: 20px; height: 20px; margin: -10px 0 0 -10px; border-radius: 10px; background: #2563eb; color: #fff;
        font: 600 11px/20px -apple-system, sans-serif; text-align: center; box-shadow: 0 1px 4px rgba(0,0,0,.3); }
      .banner { position: fixed; top: 8px; left: 50%; transform: translateX(-50%); background: #18181b; color: #fff; padding: 4px 12px;
        border-radius: 14px; font-size: 12px; display: none; }
    </style>
    <div class="box"></div><div class="tag"></div><div class="pins"></div>
    <div class="banner">Click an element to comment on it</div>
    <div class="card"><textarea placeholder="What should change here?"></textarea>
      <div class="row"><button class="add">Add to chat</button></div></div>`;
    ui = {
      box: root.querySelector(".box"), tag: root.querySelector(".tag"), card: root.querySelector(".card"),
      text: root.querySelector("textarea"), pins: root.querySelector(".pins"), banner: root.querySelector(".banner"),
    };
    root.querySelector(".add").addEventListener("click", () => submit());
    ui.text.addEventListener("keydown", (e) => {
      e.stopPropagation();
      if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); submit(); }
      if (e.key === "Escape") { e.preventDefault(); closeCard(); }
    });
    document.documentElement.appendChild(host);
  };

  const ours = (e) => host && e.composedPath().includes(host);
  const describe = (el) => {
    let s = el.localName;
    if (el.id) s += "#" + el.id;
    const cls = [...el.classList].slice(0, 2);
    if (cls.length) s += "." + cls.join(".");
    return s;
  };
  const place = (el) => {
    if (!el) { ui.box.style.display = ui.tag.style.display = "none"; return; }
    const r = el.getBoundingClientRect();
    Object.assign(ui.box.style, { display: "block", left: r.left + "px", top: r.top + "px", width: r.width + "px", height: r.height + "px" });
    ui.tag.textContent = `${describe(el)}  ${Math.round(r.width)}×${Math.round(r.height)}`;
    Object.assign(ui.tag.style, { display: "block", left: Math.max(0, r.left) + "px", top: (r.top > 22 ? r.top - 22 : r.bottom + 4) + "px" });
  };

  // A selector that finds this element alone in its own document (a canvas
  // screen's, as well as this page's), as short as it can be.
  const selector = (el) => {
    const doc = el.ownerDocument;
    const unique = (s) => { try { return doc.querySelectorAll(s).length === 1; } catch (_) { return false; } };
    if (el.id && unique("#" + CSS.escape(el.id))) return "#" + CSS.escape(el.id);
    const parts = [];
    for (let node = el; node && node.nodeType === 1 && node !== doc.documentElement; node = node.parentElement) {
      if (node !== el && node.id && unique("#" + CSS.escape(node.id))) { parts.unshift("#" + CSS.escape(node.id)); break; }
      let part = node.localName;
      const cls = [...node.classList].filter((c) => c.length < 40 && !/[:\[\]\/]/.test(c)).slice(0, 2);
      if (cls.length) part += "." + cls.map((c) => CSS.escape(c)).join(".");
      const parent = node.parentElement;
      if (parent) {
        const same = [...parent.children].filter((c) => c.localName === node.localName);
        if (same.length > 1) part += `:nth-of-type(${same.indexOf(node) + 1})`;
      }
      parts.unshift(part);
      if (unique(parts.join(" > "))) break;
    }
    return parts.join(" > ");
  };
  // The element's markup, cut short: its own tag in full, its insides summarized.
  const markup = (el) => {
    const html = el.outerHTML;
    if (html.length <= 1500) return html;
    const open = html.slice(0, html.indexOf(">") + 1);
    const text = (el.innerText || "").trim().replace(/\s+/g, " ").slice(0, 300);
    return `${open}\n  <!-- ${el.children.length} children; text: ${JSON.stringify(text)} -->\n</${el.localName}>`;
  };
  // Where a dev build says the element was written, if it says.
  const source = (el) => {
    for (let node = el; node; node = node.parentElement) {
      const fiberKey = Object.keys(node).find((k) => k.startsWith("__reactFiber$"));
      for (let f = fiberKey && node[fiberKey]; f; f = f.return) {
        const s = f._debugSource;
        if (s && s.fileName) return `${s.fileName}:${s.lineNumber}`;
      }
      const vue = node.__vueParentComponent;
      if (vue && vue.type && vue.type.__file) return vue.type.__file;
      const svelte = node.__svelte_meta;
      if (svelte && svelte.loc) return `${svelte.loc.file}:${svelte.loc.line + 1}`;
      const data = node.getAttribute && (node.getAttribute("data-source") || node.getAttribute("data-inspector-relative-path"));
      if (data) return data;
    }
    return null;
  };

  // The comment card beside its element: below it if there's room, else above.
  const placeCard = (el) => {
    const r = el.getBoundingClientRect();
    const left = Math.min(Math.max(8, r.left), innerWidth - 308);
    const below = r.bottom + 140 < innerHeight;
    Object.assign(ui.card.style, { left: left + "px", top: (below ? r.bottom + 8 : Math.max(8, r.top - 140)) + "px" });
  };
  const openCard = (el) => {
    picked = el;
    place(el);
    placeCard(el);
    ui.card.style.display = "block";
    ui.text.value = "";
    ui.text.focus();
  };
  const closeCard = () => {
    picked = null;
    ui.card.style.display = "none";
    place(hovered);
  };
  // What the agent is told about an element, wherever it is.
  const details = (el) => {
    const computed = el.ownerDocument.defaultView.getComputedStyle(el);
    const styles = {};
    for (const name of STYLES) styles[name] = computed.getPropertyValue(name);
    return { selector: selector(el), html: markup(el), text: (el.innerText || "").trim().slice(0, 300), styles, source: source(el) };
  };
  const submit = () => {
    const el = picked, comment = ui.text.value.trim();
    if (!el || !comment) { ui.text.focus(); return; }
    const r = el.getBoundingClientRect();
    const id = next++;
    // Out of the way before the app takes its picture.
    ui.card.style.display = ui.box.style.display = ui.tag.style.display = ui.banner.style.display = "none";
    picked = null;
    pins.push({ id, el });
    requestAnimationFrame(() => requestAnimationFrame(() => post({
      kind: "annotation", id, comment, ...details(el),
      rect: { x: r.left, y: r.top, width: r.width, height: r.height },
      viewport: { width: innerWidth, height: innerHeight }, url: location.href, title: document.title,
    })));
  };
  const drawPins = () => {
    if (!ui) return;
    ui.pins.innerHTML = "";
    for (const pin of pins) {
      if (!pin.n || !pin.el.isConnected) continue;
      const r = pin.el.getBoundingClientRect();
      const dot = document.createElement("div");
      dot.className = "pin";
      dot.textContent = pin.n;
      Object.assign(dot.style, { left: r.left + "px", top: r.top + "px" });
      ui.pins.appendChild(dot);
    }
  };
  // Boxes are drawn where the element is on screen: redrawn as anything scrolls.
  addEventListener("scroll", () => {
    drawPins();
    if (!on || !ui) return;
    place(picked || hovered);
    if (picked) placeCard(picked);
  }, true);
  addEventListener("resize", drawPins);

  // While annotating, the page's own clicks and presses stop here.
  const swallow = (e) => {
    if (!on || ours(e)) return;
    e.preventDefault();
    e.stopImmediatePropagation();
  };
  for (const type of ["mousedown", "mouseup", "pointerdown", "pointerup", "dblclick", "contextmenu", "submit"]) {
    addEventListener(type, swallow, true);
  }
  addEventListener("click", (e) => {
    if (!on || ours(e)) return;
    swallow(e);
    // A click away from the open card only closes it.
    if (picked) closeCard();
    else if (e.target instanceof Element) openCard(e.target);
  }, true);
  addEventListener("mousemove", (e) => {
    if (!on || picked || ours(e)) return;
    hovered = e.target instanceof Element ? e.target : null;
    place(hovered);
  }, true);
  addEventListener("keydown", (e) => {
    if (on && e.key === "Escape" && !ours(e)) {
      e.preventDefault();
      if (picked) closeCard(); else { annotate(false); post({ kind: "annotate_off" }); }
    }
  }, true);

  const annotate = (enable) => {
    // A canvas annotates inside its screens, drawn by the board itself.
    if (window.__canvas) return window.__canvas.annotate(!!enable);
    if (enable) mount();
    on = !!enable;
    if (!ui) return;
    ui.banner.style.display = on && !picked ? "block" : "none";
    if (!on) { picked = null; hovered = null; ui.card.style.display = "none"; place(null); }
    document.documentElement.style.cursor = on ? "crosshair" : "";
  };

  window.__chat = {
    post,
    annotate,
    // The app has the annotation: number its pin as the chat does.
    details,
    pinned: (id, n) => {
      if (window.__canvas) return window.__canvas.pinned(id, n);
      const pin = pins.find((p) => p.id === id);
      if (pin) pin.n = n;
      if (on && ui) ui.banner.style.display = "block";
      drawPins();
    },
    // The app couldn't take it: forget its pin.
    dropped: (id) => {
      if (window.__canvas) return window.__canvas.dropped(id);
      const at = pins.findIndex((p) => p.id === id);
      if (at >= 0) pins.splice(at, 1);
      if (on && ui) ui.banner.style.display = "block";
      drawPins();
    },
    clearPins: () => {
      if (window.__canvas) return window.__canvas.clearPins();
      pins.length = 0;
      drawPins();
    },
    // An agent's script: what it returns, or what it throws, as JSON.
    // A script that doesn't parse would never answer: say so instead. Silent
    // where the page's security policy forbids compiling text; the run's own
    // timeout covers that.
    check: (id, source) => {
      try {
        new (Object.getPrototypeOf(async function () {}).constructor)(source);
      } catch (e) {
        if (e instanceof SyntaxError) post({ kind: "result", id, ok: false, value: `SyntaxError: ${e.message}` });
      }
    },
    run: async (id, fn) => {
      let ok = true, value;
      try {
        value = await fn();
      } catch (e) {
        ok = false;
        // WebKit's stack leaves out the message: both, then.
        value = e instanceof Error ? `${e.name}: ${e.message}${e.stack ? "\n" + e.stack : ""}` : e;
      }
      let text;
      try {
        text = value === undefined ? "undefined" : typeof value === "string" ? value : JSON.stringify(value, null, 2);
      } catch (_) {
        text = String(value);
      }
      post({ kind: "result", id, ok, value: String(text).slice(0, 20000) });
    },
  };
})();
