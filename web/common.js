// Shared helpers for siTrade pages. API_BASE is filled in by config.js.
window.SI = (() => {
  const API = () => window.SITRADE_API;
  const KEY = "sitrade.key", USER = "sitrade.user";
  const store = {
    get(k) { try { return localStorage.getItem(k); } catch { return null; } },
    set(k, v) { try { v == null ? localStorage.removeItem(k) : localStorage.setItem(k, v); } catch {} },
  };
  async function api(path, { method = "GET", body, auth = true } = {}) {
    const headers = { "Content-Type": "application/json" };
    const key = store.get(KEY);
    if (auth && key) headers.Authorization = "Bearer " + key;
    const res = await fetch(API() + path, { method, headers, body: body ? JSON.stringify(body) : undefined });
    let data = null;
    try { data = await res.json(); } catch {}
    if (!res.ok) {
      const e = new Error(data?.error?.message || `Request failed (${res.status})`);
      e.code = data?.error?.code; e.status = res.status; throw e;
    }
    return data;
  }
  const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
  const usd = (n, dp) => n == null || isNaN(n) ? "—" : Number(n).toLocaleString("en-US", { style: "currency", currency: "USD",
    minimumFractionDigits: dp ?? (Math.abs(n) < 1 && n !== 0 ? 4 : 2), maximumFractionDigits: dp ?? (Math.abs(n) < 1 && n !== 0 ? 6 : 2) });
  const pct = (n) => n == null || isNaN(n) ? "—" : (n > 0 ? "+" : "") + Number(n).toFixed(2) + "%";
  const qty = (n) => n == null ? "—" : Number(n).toLocaleString("en-US", { maximumFractionDigits: 8 });
  const cls = (n) => n > 0 ? "up" : n < 0 ? "down" : "";
  function toast(msg, err) {
    const t = document.createElement("div");
    t.className = "toast" + (err ? " err" : ""); t.textContent = msg; t.setAttribute("role", "status");
    document.body.appendChild(t); setTimeout(() => t.remove(), err ? 6000 : 3500);
  }

  // Live prices: crypto over Coinbase's public WebSocket, stocks polled from the siTrade API.
  function live(symbols, onQuote, { stockEveryMs = 3000 } = {}) {
    let ws, timer, closed = false, subs = new Set(symbols.map((s) => s.toUpperCase()));
    const crypto = () => [...subs].filter((s) => s.endsWith("-USD"));
    const stocks = () => [...subs].filter((s) => !s.endsWith("-USD"));
    async function snapshot(list) {
      if (!list.length) return;
      try {
        const { quotes } = await api("/v1/quotes?symbols=" + encodeURIComponent(list.join(",")), { auth: false });
        quotes.forEach((q) => !q.error && onQuote(q));
      } catch {}
    }
    function connect() {
      if (closed || !crypto().length) return;
      ws = new WebSocket("wss://ws-feed.exchange.coinbase.com");
      ws.onopen = () => ws.send(JSON.stringify({ type: "subscribe", product_ids: crypto(), channels: ["ticker"] }));
      ws.onmessage = (ev) => {
        const m = JSON.parse(ev.data);
        if (m.type !== "ticker") return;
        const price = +m.price, open = +m.open_24h;
        onQuote({ symbol: m.product_id, asset_class: "crypto", price, bid: +m.best_bid, ask: +m.best_ask,
          change_pct: open ? ((price - open) / open) * 100 : null, time: m.time, market_open: true, live: true });
      };
      ws.onclose = () => { if (!closed) setTimeout(connect, 2000); };
    }
    snapshot([...subs]);
    connect();
    timer = setInterval(() => snapshot(stocks()), stockEveryMs);
    return {
      add(s) {
        s = s.toUpperCase(); if (subs.has(s)) return; subs.add(s); snapshot([s]);
        if (s.endsWith("-USD")) { if (ws && ws.readyState === 1) ws.send(JSON.stringify({ type: "subscribe", product_ids: [s], channels: ["ticker"] })); else if (!ws) connect(); }
      },
      remove(s) { s = s.toUpperCase(); subs.delete(s); if (s.endsWith("-USD") && ws?.readyState === 1) ws.send(JSON.stringify({ type: "unsubscribe", product_ids: [s], channels: ["ticker"] })); },
      close() { closed = true; clearInterval(timer); ws?.close(); },
    };
  }

  // Line chart drawn at real pixel size into an <svg> inside .fig
  function lineChart(svg, points, { color } = {}) {
    const draw = () => {
      const W = svg.clientWidth, H = svg.clientHeight;
      if (!W || !H || points.length < 2) { svg.innerHTML = ""; return; }
      const xs = points.map((p) => p.t), ys = points.map((p) => p.c);
      const x0 = Math.min(...xs), x1 = Math.max(...xs), y0 = Math.min(...ys), y1 = Math.max(...ys);
      const pad = 8, yr = y1 - y0 || 1, xr = x1 - x0 || 1;
      const X = (t) => pad + ((t - x0) / xr) * (W - pad * 2), Y = (v) => pad + (1 - (v - y0) / yr) * (H - pad * 2 - 18);
      const d = points.map((p, i) => (i ? "L" : "M") + X(p.t).toFixed(1) + "," + Y(p.c).toFixed(1)).join("");
      const up = ys[ys.length - 1] >= ys[0];
      const col = color || (up ? "var(--up)" : "var(--down)");
      const last = points[points.length - 1];
      svg.innerHTML = `<defs><linearGradient id="g${svg.id}" x1="0" x2="0" y1="0" y2="1"><stop offset="0" stop-color="currentColor" stop-opacity=".22"/><stop offset="1" stop-color="currentColor" stop-opacity="0"/></linearGradient></defs>
        <g style="color:${col}"><path d="${d}L${X(last.t)},${H - 18}L${X(points[0].t)},${H - 18}Z" fill="url(#g${svg.id})"/>
        <path d="${d}" fill="none" stroke="currentColor" stroke-width="2.25" stroke-linejoin="round"/>
        <circle cx="${X(last.t)}" cy="${Y(last.c)}" r="4" fill="currentColor"/></g>
        <text x="${pad}" y="${H - 3}" font-size="12" fill="var(--mute)">${W > 520 ? "Low " : ""}${esc(usd(y0))}</text>
        <text x="${W - pad}" y="${H - 3}" font-size="12" fill="var(--mute)" text-anchor="end">${W > 520 ? "High " : ""}${esc(usd(y1))}</text>`;
    };
    draw();
    if (!svg._ro) { svg._ro = new ResizeObserver(() => svg._draw && svg._draw()); svg._ro.observe(svg); }
    svg._draw = draw;
  }

  return { api, esc, usd, pct, qty, cls, toast, live, lineChart, store, KEY, USER };
})();
