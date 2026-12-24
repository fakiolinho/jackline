"""Local Jackline trace/devtools server.

Serves a loopback-only web UI and a small read-only JSON API over local trace
files (``JACKLINE_TRACE_FILE`` / ``jl.telemetry``) and a Jackline journal.
Applications can embed the UI in a side drawer with an iframe or the supplied
``<jackline-devtools>`` custom element.
"""

from __future__ import annotations

import json
import os
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any
from urllib.parse import parse_qs, urlparse

from . import journal as _journal

__all__ = ["create_server", "serve"]


def _load_spans(path: str | Path | None) -> list[dict[str, Any]]:
    if path is None:
        value = os.environ.get("JACKLINE_TRACE_FILE")
        if not value:
            return []
        path = value
    file = Path(path)
    if not file.is_file():
        return []
    spans: list[dict[str, Any]] = []
    for line in file.read_text(encoding="utf-8", errors="replace").splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            item = json.loads(line)
        except json.JSONDecodeError:
            continue
        if isinstance(item, dict) and item.get("span_id"):
            spans.append(item)
    return spans


def _trace_summaries(spans: list[dict[str, Any]]) -> list[dict[str, Any]]:
    groups: dict[str, list[dict[str, Any]]] = {}
    for span in spans:
        groups.setdefault(str(span.get("trace_id", "unknown")), []).append(span)
    out = []
    for trace_id, items in groups.items():
        items.sort(key=lambda s: (s.get("start_ms") or 0, s.get("end_ms") or 0))
        roots = [s for s in items if not s.get("parent_span_id")]
        root = roots[0] if roots else items[0]
        start = min((s.get("start_ms") or 0) for s in items)
        end = max((s.get("end_ms") or 0) for s in items)
        out.append(
            {
                "trace_id": trace_id,
                "name": root.get("name") or trace_id,
                "run_id": root.get("run_id"),
                "start_ms": start,
                "end_ms": end,
                "duration_ms": max(0, end - start),
                "span_count": len(items),
                "has_error": any(s.get("status") == "ERROR" for s in items),
                "kinds": sorted({str(s.get("kind") or "CHAIN") for s in items}),
            }
        )
    out.sort(key=lambda t: t["start_ms"], reverse=True)
    return out


def _journal_runs(journal_path: str | Path | None) -> list[dict[str, Any]]:
    if journal_path is None:
        return []
    path = Path(journal_path)
    if not path.is_file():
        return []
    try:
        run_ids = _journal.runs(journal=path)
    except Exception:
        return []
    out = []
    for run_id in run_ids:
        try:
            entries = _journal.entries(run_id, journal=path)
        except Exception as exc:
            out.append({"run_id": run_id, "status": "tampered", "error": str(exc), "effects": 0})
            continue
        ended = [e for e in entries if e.get("kind") == "run_ended"]
        intent = [e for e in entries if e.get("kind") == "intent"]
        out.append(
            {
                "run_id": run_id,
                "status": ended[-1].get("status") if ended else "running",
                "effects": len(intent),
                "started_ms": entries[0].get("started_at_ms") if entries else None,
            }
        )
    out.sort(key=lambda r: r.get("started_ms") or 0, reverse=True)
    return out


def _journal_entries(journal_path: str | Path | None, run_id: str) -> list[dict[str, Any]]:
    if journal_path is None:
        return []
    return _journal.entries(run_id, journal=journal_path)


def _handler(journal_path: str | Path | None, traces_path: str | Path | None):
    class Handler(BaseHTTPRequestHandler):
        server_version = "JacklineDevtools/1"

        def log_message(self, format: str, *args: Any) -> None:
            return

        def _send(self, status: int, body: bytes, content_type: str) -> None:
            self.send_response(status)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            self.send_header("X-Content-Type-Options", "nosniff")
            self.end_headers()
            self.wfile.write(body)

        def _json(self, value: Any, status: int = 200) -> None:
            self._send(status, json.dumps(value, ensure_ascii=False).encode("utf-8"), "application/json; charset=utf-8")

        def do_GET(self) -> None:
            parsed = urlparse(self.path)
            path = parsed.path
            if path in ("/", "/index.html"):
                self._send(200, UI_HTML.encode("utf-8"), "text/html; charset=utf-8")
                return
            if path == "/embed.js":
                self._send(200, EMBED_JS.encode("utf-8"), "application/javascript; charset=utf-8")
                return
            if path == "/api/health":
                self._json({"ok": True})
                return
            if path == "/api/traces":
                spans = _load_spans(traces_path)
                summaries = _trace_summaries(spans)
                trace_id = parse_qs(parsed.query).get("trace_id", [None])[0]
                if trace_id:
                    items = [s for s in spans if s.get("trace_id") == trace_id]
                    items.sort(key=lambda s: (s.get("start_ms") or 0, s.get("end_ms") or 0))
                    self._json({"trace_id": trace_id, "spans": items})
                else:
                    self._json({"traces": summaries, "spans": spans})
                return
            if path.startswith("/api/traces/"):
                trace_id = path.removeprefix("/api/traces/").strip("/")
                items = [s for s in _load_spans(traces_path) if s.get("trace_id") == trace_id]
                items.sort(key=lambda s: (s.get("start_ms") or 0, s.get("end_ms") or 0))
                self._json({"trace_id": trace_id, "spans": items})
                return
            if path == "/api/journal/runs":
                self._json({"runs": _journal_runs(journal_path)})
                return
            if path.startswith("/api/journal/runs/"):
                run_id = path.removeprefix("/api/journal/runs/").strip("/")
                try:
                    self._json({"run_id": run_id, "entries": _journal_entries(journal_path, run_id)})
                except Exception as exc:
                    self._json({"error": str(exc)}, 404)
                return
            self._json({"error": "not found"}, 404)

    return Handler


class _Server(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def create_server(
    journal: str | Path | None = None,
    traces: str | Path | None = None,
    host: str = "127.0.0.1",
    port: int = 8011,
) -> ThreadingHTTPServer:
    """Bind a local devtools server (use port=0 to pick an ephemeral port)."""
    if host not in ("127.0.0.1", "localhost", "::1"):
        raise ValueError("the Jackline devtools server only binds to loopback")
    return _Server((host, port), _handler(journal, traces))


def serve(
    journal: str | Path | None = None,
    traces: str | Path | None = None,
    host: str = "127.0.0.1",
    port: int = 8011,
) -> None:
    server = create_server(journal=journal, traces=traces, host=host, port=port)
    address = server.server_address
    print(f"Jackline devtools: http://{address[0]}:{address[1]}/")
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()


EMBED_JS = r"""
class JacklineDevtools extends HTMLElement {
  connectedCallback() {
    const port = this.getAttribute("port") || "8011";
    const src = this.getAttribute("src") || `http://127.0.0.1:${port}/`;
    const iframe = document.createElement("iframe");
    iframe.src = src;
    iframe.title = "Jackline DevTools";
    iframe.style.cssText = "width:100%;height:100%;border:0;border-radius:8px;background:#0b1220";
    iframe.setAttribute("allow", "clipboard-write");
    this.style.display = "block";
    this.appendChild(iframe);
  }
}
if (!customElements.get("jackline-devtools")) customElements.define("jackline-devtools", JacklineDevtools);
"""

UI_HTML = r"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Jackline DevTools</title>
<style>
:root { color-scheme: dark; --bg:#0b1220; --panel:#111827; --line:#1f2937; --text:#e5e7eb; --muted:#94a3b8; --accent:#60a5fa; --ok:#34d399; --bad:#f87171; --warn:#fbbf24; }
* { box-sizing:border-box; }
body { margin:0; background:var(--bg); color:var(--text); font:13px/1.45 ui-sans-serif,system-ui,-apple-system,Segoe UI,sans-serif; }
header { display:flex; align-items:center; gap:12px; padding:10px 14px; border-bottom:1px solid var(--line); background:var(--panel); }
header h1 { font-size:14px; margin:0; font-weight:650; }
header .badge { font-size:11px; color:var(--muted); border:1px solid var(--line); border-radius:999px; padding:2px 8px; }
button { background:#1d4ed8; color:#fff; border:0; border-radius:6px; padding:5px 10px; cursor:pointer; }
button.secondary { background:#1f2937; color:var(--text); }
main { display:grid; grid-template-columns:minmax(240px, 320px) 1fr; min-height:calc(100vh - 45px); }
#sidebar { border-right:1px solid var(--line); overflow:auto; max-height:calc(100vh - 45px); }
.item { padding:8px 12px; border-bottom:1px solid var(--line); cursor:pointer; }
.item:hover, .item.active { background:#172033; }
.item .title { font-weight:600; white-space:nowrap; overflow:hidden; text-overflow:ellipsis; }
.item .meta { color:var(--muted); font-size:11px; display:flex; gap:8px; margin-top:2px; }
.badge-ok { color:var(--ok); } .badge-bad { color:var(--bad); } .badge-warn { color:var(--warn); }
#content { padding:12px; overflow:auto; max-height:calc(100vh - 45px); }
.toolbar { display:flex; gap:8px; align-items:center; margin-bottom:10px; flex-wrap:wrap; }
.card { background:var(--panel); border:1px solid var(--line); border-radius:8px; margin-bottom:10px; }
.card-head { padding:7px 10px; border-bottom:1px solid var(--line); font-weight:600; display:flex; justify-content:space-between; gap:10px; }
.spans { padding:8px 10px; }
.span-row { display:grid; grid-template-columns: 1fr 90px 110px; gap:8px; align-items:center; padding:5px 4px; border-radius:5px; cursor:pointer; border:1px solid transparent; }
.span-row:hover { background:#172033; }
.span-row.active { background:#172033; border-color:#2563eb; }
.span-name { white-space:nowrap; overflow:hidden; text-overflow:ellipsis; }
.kind { display:inline-block; min-width:58px; font-size:10px; color:#cbd5f5; background:#1d2b46; border-radius:4px; padding:1px 5px; margin-right:6px; text-align:center; }
.waterfall { height:10px; background:#0f172a; position:relative; border-radius:3px; overflow:hidden; }
.waterfall > i { position:absolute; top:0; bottom:0; background:var(--accent); border-radius:3px; opacity:.8; }
pre { margin:0; padding:10px; background:#0a0f1a; border-radius:6px; overflow:auto; max-height:230px; font-size:11px; }
.detail-grid { display:grid; grid-template-columns:1fr 1fr; gap:10px; }
.kv { color:var(--muted); font-size:11px; margin-bottom:2px; }
.pill { border:1px solid var(--line); border-radius:999px; padding:1px 7px; font-size:10px; }
.error-text { color:var(--bad); }
.empty { color:var(--muted); padding:20px; text-align:center; }
@media (max-width:720px) { main { grid-template-columns:1fr; } #sidebar { max-height:32vh; border-right:0; border-bottom:1px solid var(--line); } #content { max-height:none; } .detail-grid { grid-template-columns:1fr; } }
</style>
</head>
<body>
<header>
  <h1>Jackline DevTools</h1>
  <span class="badge" id="mode">traces</span>
  <button class="secondary" id="tabTraces">Traces</button>
  <button class="secondary" id="tabRuns">Journal runs</button>
  <span style="flex:1"></span>
  <button id="refresh">Refresh</button>
</header>
<main>
  <aside id="sidebar"></aside>
  <section id="content"><div class="empty">Select a trace or run.</div></section>
</main>
<script>
const $ = (id) => document.getElementById(id);
let tab = "traces";
let traces = [];
let selectedTrace = null;
let selectedSpan = null;
let runs = [];

async function getJSON(url) {
  const r = await fetch(url, {cache:"no-store"});
  if (!r.ok) throw new Error(await r.text());
  return r.json();
}
function esc(v) {
  return String(v ?? "").replace(/[&<>"']/g, (c) => ({"&":"&amp;","<":"&lt;",">":"&gt;",'"':"&quot;","'":"&#39;"}[c]));
}
function fmtMs(ms) { return ms == null ? "—" : `${Math.round(ms)} ms`; }
function fmtTime(ms) { return ms ? new Date(ms).toLocaleTimeString() : "—"; }
function kindColor(kind) { return kind === "LLM" ? "#818cf8" : kind === "TOOL" ? "#34d399" : kind === "RETRIEVER" ? "#fbbf24" : "#60a5fa"; }

async function refresh() {
  if (tab === "traces") {
    const data = await getJSON("/api/traces");
    traces = data.traces || [];
    $("mode").textContent = `${traces.length} trace${traces.length === 1 ? "" : "s"}`;
    renderSidebar();
    if (selectedTrace && !traces.find(t => t.trace_id === selectedTrace)) selectedTrace = null;
    if (!selectedTrace && traces.length) selectedTrace = traces[0].trace_id;
    if (selectedTrace) await loadTrace(selectedTrace); else $("content").innerHTML = `<div class="empty">No traces recorded yet. Enable jl.telemetry.configure(...) or set JACKLINE_TRACE_FILE.</div>`;
  } else {
    const data = await getJSON("/api/journal/runs");
    runs = data.runs || [];
    $("mode").textContent = `${runs.length} run${runs.length === 1 ? "" : "s"}`;
    renderSidebar();
    if (!selectedTrace && runs.length) selectedTrace = runs[0].run_id;
    if (selectedTrace) await loadRun(selectedTrace);
  }
}

function renderSidebar() {
  const el = $("sidebar");
  if (tab === "traces") {
    if (!traces.length) { el.innerHTML = `<div class="empty">No traces</div>`; return; }
    el.innerHTML = traces.map(t => `<div class="item ${t.trace_id===selectedTrace?"active":""}" data-id="${esc(t.trace_id)}">
      <div class="title">${esc(t.name)}</div>
      <div class="meta"><span class="${t.has_error?"badge-bad":"badge-ok"}">${t.has_error?"error":"ok"}</span><span>${t.span_count} spans</span><span>${fmtMs(t.duration_ms)}</span><span>${esc(t.run_id||"")}</span></div>
    </div>`).join("");
    el.querySelectorAll(".item").forEach(node => node.onclick = () => { selectedTrace = node.dataset.id; selectedSpan = null; renderSidebar(); loadTrace(selectedTrace); });
  } else {
    if (!runs.length) { el.innerHTML = `<div class="empty">No journal runs</div>`; return; }
    el.innerHTML = runs.map(r => `<div class="item ${r.run_id===selectedTrace?"active":""}" data-id="${esc(r.run_id)}">
      <div class="title">${esc(r.run_id)}</div>
      <div class="meta"><span>${esc(r.status)}</span><span>${r.effects ?? 0} effects</span><span>${fmtTime(r.started_ms)}</span></div>
    </div>`).join("");
    el.querySelectorAll(".item").forEach(node => node.onclick = () => { selectedTrace = node.dataset.id; renderSidebar(); loadRun(selectedTrace); });
  }
}

async function loadTrace(traceId) {
  const data = await getJSON(`/api/traces/${encodeURIComponent(traceId)}`);
  const spans = data.spans || [];
  if (!spans.length) { $("content").innerHTML = `<div class="empty">Trace not found</div>`; return; }
  const start = Math.min(...spans.map(s => s.start_ms || 0));
  const end = Math.max(...spans.map(s => s.end_ms || start + 1));
  const total = Math.max(1, end - start);
  const byParent = new Map();
  spans.forEach(s => { const p = s.parent_span_id || ""; if (!byParent.has(p)) byParent.set(p, []); byParent.get(p).push(s); });
  const ordered = [];
  function walk(parent, depth) {
    (byParent.get(parent) || []).forEach(s => { ordered.push({s, depth}); walk(s.span_id, depth + 1); });
  }
  walk("", 0);
  spans.filter(s => !ordered.find(o => o.s===s)).forEach(s => ordered.push({s, depth:0}));
  const root = spans.find(s => !s.parent_span_id) || spans[0];
  $("content").innerHTML = `
    <div class="card"><div class="card-head"><span>${esc(root.name)}</span><span class="pill">${esc(root.run_id || traceId)}</span></div>
    <div class="spans">${ordered.map(({s,depth}) => {
      const left = ((s.start_ms - start) / total) * 100;
      const width = Math.max(1, ((s.end_ms - s.start_ms) / total) * 100);
      const active = selectedSpan === s.span_id ? "active" : "";
      return `<div class="span-row ${active}" data-id="${esc(s.span_id)}">
        <div class="span-name" style="padding-left:${depth*14}px"><span class="kind" style="border-left:3px solid ${kindColor(s.kind)}">${esc(s.kind)}</span>${esc(s.name)} ${s.error?`<span class="error-text">• ${esc(s.error)}</span>`:""}</div>
        <div>${fmtMs(s.duration_ms)}</div>
        <div class="waterfall"><i style="left:${left}%;width:${width}%;background:${s.status==="ERROR"?"var(--bad)":kindColor(s.kind)}"></i></div>
      </div>`;
    }).join("")}</div></div>
    <div id="spanDetail"></div>`;
  document.querySelectorAll(".span-row").forEach(node => node.onclick = () => {
    selectedSpan = node.dataset.id;
    document.querySelectorAll(".span-row").forEach(n => n.classList.toggle("active", n.dataset.id === selectedSpan));
    renderSpanDetail(spans.find(s => s.span_id === selectedSpan));
  });
  if (ordered.length) { selectedSpan = ordered.find(o => o.depth === 1)?.s.span_id || root.span_id; renderSpanDetail(spans.find(s => s.span_id === selectedSpan)); document.querySelectorAll(".span-row").forEach(n => n.classList.toggle("active", n.dataset.id === selectedSpan)); }
}

function renderSpanDetail(s) {
  if (!s) { $("spanDetail").innerHTML = ""; return; }
  $("spanDetail").innerHTML = `<div class="card"><div class="card-head"><span>${esc(s.name)}</span><span class="pill">${esc(s.kind)} · ${fmtMs(s.duration_ms)}</span></div>
    <div class="spans detail-grid">
      <div><div class="kv">Input</div><pre>${esc(JSON.stringify(s.input, null, 2))}</pre></div>
      <div><div class="kv">Output</div><pre>${esc(JSON.stringify(s.output, null, 2))}</pre></div>
      <div><div class="kv">Attributes</div><pre>${esc(JSON.stringify(s.attributes, null, 2))}</pre></div>
      <div><div class="kv">Timing</div><pre>${esc(JSON.stringify({start_ms:s.start_ms,end_ms:s.end_ms,status:s.status,error:s.error,span_id:s.span_id,parent_span_id:s.parent_span_id,trace_id:s.trace_id}, null, 2))}</pre></div>
    </div></div>`;
}

async function loadRun(runId) {
  const data = await getJSON(`/api/journal/runs/${encodeURIComponent(runId)}`);
  const entries = data.entries || [];
  $("content").innerHTML = `<div class="card"><div class="card-head"><span>Journal run ${esc(runId)}</span><span class="pill">${entries.length} entries</span></div>
    <div class="spans">${entries.map(e => `<div class="span-row" style="grid-template-columns:1fr 120px 80px"><div class="span-name"><span class="kind">${esc(e.kind)}</span>${esc((e.identity && (e.identity.task_path+"#"+e.identity.seq)) || e.target || "")}</div><div>${esc(e.effect_kind || "")}</div><div>${esc(e.status || "")}</div></div>`).join("")}</div></div>`;
}

$("tabTraces").onclick = () => { tab = "traces"; selectedTrace = null; selectedSpan = null; refresh(); };
$("tabRuns").onclick = () => { tab = "runs"; selectedTrace = null; refresh(); };
$("refresh").onclick = () => refresh();
refresh();
</script>
</body>
</html>
"""
