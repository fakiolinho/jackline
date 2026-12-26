
(() => {
  function devtoolsSrc(el) {
    const src = el.getAttribute("src");
    if (src) return src;
    const port = el.getAttribute("port") || "8011";
    return "http://127.0.0.1:" + port + "/";
  }

  class JacklineDevtools extends HTMLElement {
    connectedCallback() {
      const iframe = document.createElement("iframe");
      iframe.src = devtoolsSrc(this);
      iframe.title = this.getAttribute("title") || "Jackline DevTools";
      iframe.style.cssText = "width:100%;height:100%;border:0;border-radius:8px;background:#0b1220";
      iframe.setAttribute("allow", "clipboard-write");
      this.style.display = "block";
      this.replaceChildren(iframe);
    }
  }

  const DRAWER_CSS = `
    :host { font-family: ui-sans-serif, system-ui, -apple-system, Segoe UI, sans-serif; }
    .jl-toggle { position:fixed; bottom:16px; right:16px; z-index:2147483001; border:1px solid #334155;
      background:#1d4ed8; color:#fff; border-radius:999px; padding:8px 14px; font:600 13px/1 ui-sans-serif,system-ui,sans-serif;
      cursor:pointer; box-shadow:0 8px 24px rgba(0,0,0,.35); }
    .jl-toggle:hover { background:#2563eb; }
    .jl-toggle:focus-visible, .jl-close:focus-visible { outline:2px solid #93c5fd; outline-offset:2px; }
    .jl-panel { position:fixed; top:0; bottom:0; right:0; width:520px; max-width:94vw; z-index:2147483000;
      display:flex; flex-direction:column; background:#0b1220; color:#e5e7eb;
      box-shadow:0 0 0 1px #1f2937, -8px 0 30px rgba(0,0,0,.35); }
    .jl-panel[hidden] { display:none; }
    .jl-head { display:flex; align-items:center; justify-content:space-between; gap:10px; padding:8px 12px;
      border-bottom:1px solid #1f2937; background:#111827; font-size:13px; }
    .jl-title { font-weight:650; }
    .jl-close { border:0; background:#1f2937; color:#e5e7eb; border-radius:6px; padding:4px 9px; cursor:pointer; font-size:14px; }
    .jl-body { flex:1; min-height:0; }
    .jl-body iframe { width:100%; height:100%; border:0; background:#0b1220; }
  `;

  class JacklineDevtoolsDrawer extends HTMLElement {
    static get observedAttributes() { return ["open", "side", "port", "src", "title", "label", "width"]; }
    constructor() {
      super();
      this.attachShadow({ mode: "open" });
      this._open = false;
      this._frame = null;
      this._onKey = (event) => { if (event.key === "Escape" && this._open) this.close(); };
    }
    connectedCallback() {
      this._render();
      window.addEventListener("keydown", this._onKey);
      if (this.hasAttribute("open")) this.open();
      else this._update();
    }
    disconnectedCallback() {
      window.removeEventListener("keydown", this._onKey);
      this._open = false;
      this._renderFrame();
    }
    attributeChangedCallback(name, oldValue, newValue) {
      if (oldValue === newValue || !this._panel) return;
      if (name === "open") {
        if (newValue !== null) this.open();
        else this.close();
        return;
      }
      if (name === "port" || name === "src") {
        if (this._frame) this._frame.src = devtoolsSrc(this);
      }
      this._update();
    }
    get open() { return this._open; }
    set open(value) { if (value) this.open(); else this.close(); }
    open() {
      if (this._open) return;
      this._open = true;
      if (this.getAttribute("open") === null) this.setAttribute("open", "");
      this._renderFrame();
      this._update();
      this.dispatchEvent(new CustomEvent("jackline-open", { bubbles: true, composed: true }));
    }
    close() {
      if (!this._open) return;
      this._open = false;
      if (this.getAttribute("open") !== null) this.removeAttribute("open");
      this._renderFrame();
      this._update();
      this.dispatchEvent(new CustomEvent("jackline-close", { bubbles: true, composed: true }));
    }
    toggle() { if (this._open) this.close(); else this.open(); }
    _render() {
      const style = document.createElement("style");
      style.textContent = DRAWER_CSS;
      const toggle = document.createElement("button");
      toggle.type = "button";
      toggle.className = "jl-toggle";
      toggle.setAttribute("part", "toggle");
      toggle.addEventListener("click", () => this.toggle());
      const panel = document.createElement("aside");
      panel.className = "jl-panel";
      panel.setAttribute("part", "panel");
      panel.setAttribute("role", "dialog");
      panel.setAttribute("aria-modal", "false");
      const head = document.createElement("div");
      head.className = "jl-head";
      const title = document.createElement("strong");
      title.className = "jl-title";
      const close = document.createElement("button");
      close.type = "button";
      close.className = "jl-close";
      close.setAttribute("aria-label", "Close Jackline DevTools");
      close.setAttribute("part", "close");
      close.textContent = "×";
      close.addEventListener("click", () => this.close());
      head.append(title, close);
      const body = document.createElement("div");
      body.className = "jl-body";
      panel.append(head, body);
      this.shadowRoot.replaceChildren(style, toggle, panel);
      this._toggle = toggle;
      this._panel = panel;
      this._title = title;
      this._body = body;
      this._renderFrame();
      this._update();
    }
    _renderFrame() {
      if (!this._body) return;
      if (this._open) {
        if (!this._frame) {
          const iframe = document.createElement("iframe");
          iframe.src = devtoolsSrc(this);
          iframe.title = this.getAttribute("title") || "Jackline DevTools";
          iframe.setAttribute("allow", "clipboard-write");
          this._body.replaceChildren(iframe);
          this._frame = iframe;
        }
      } else {
        this._body.replaceChildren();
        this._frame = null;
      }
    }
    _update() {
      if (!this._panel) return;
      const side = this.getAttribute("side") === "left" ? "left" : "right";
      const width = this.getAttribute("width") || "520px";
      const label = this.getAttribute("label") || "Jackline";
      const title = this.getAttribute("title") || "Jackline DevTools";
      this._panel.style.width = width;
      this._panel.style.left = side === "left" ? "0" : "auto";
      this._panel.style.right = side === "right" ? "0" : "auto";
      this._panel.hidden = !this._open;
      this._panel.setAttribute("aria-label", title);
      this._title.textContent = title;
      this._toggle.textContent = label;
      this._toggle.style.left = side === "left" ? "16px" : "auto";
      this._toggle.style.right = side === "right" ? "16px" : "auto";
      this._toggle.setAttribute("aria-expanded", String(this._open));
      this._toggle.setAttribute("aria-label", (this._open ? "Close " : "Open ") + title);
      if (this._frame) this._frame.title = title;
    }
  }

  if (!customElements.get("jackline-devtools")) {
    customElements.define("jackline-devtools", JacklineDevtools);
  }
  if (!customElements.get("jackline-devtools-drawer")) {
    customElements.define("jackline-devtools-drawer", JacklineDevtoolsDrawer);
  }
  function findDrawer(target) {
    if (target && typeof target === "object" && typeof target.open === "function") return target;
    if (typeof target === "string") return document.querySelector(target);
    return document.querySelector("jackline-devtools-drawer");
  }
  const api = window.JacklineDevtools || {};
  api.open = (target) => { const el = findDrawer(target); if (el) el.open(); return el; };
  api.close = (target) => { const el = findDrawer(target); if (el) el.close(); return el; };
  api.toggle = (target) => { const el = findDrawer(target); if (el) el.toggle(); return el; };
  api.mount = (options) => {
    const opts = options || {};
    const el = document.createElement("jackline-devtools-drawer");
    for (const key of ["port", "src", "side", "width", "title", "label"]) {
      if (opts[key] !== undefined && opts[key] !== null) el.setAttribute(key, String(opts[key]));
    }
    document.body.appendChild(el);
    if (opts.open === true) el.open();
    return el;
  };
  window.JacklineDevtools = api;
})();
