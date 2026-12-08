{
  const { api, esc, usd, pct, qty: fq, cls, toast, live, lineChart, store, KEY, USER } = SI;
  const $ = (id) => document.getElementById(id);
  const WL_KEY = "sitrade.watchlist";
  const DEFAULT_WL = ["BTC-USD", "ETH-USD", "SOL-USD", "AAPL", "NVDA", "TSLA", "SPY", "DOGE-USD"];
  let watch = (() => { try { return JSON.parse(store.get(WL_KEY)) || DEFAULT_WL; } catch { return DEFAULT_WL; } })();
  const quotes = {}, held = {};
  let sel = watch[0], side = "buy", unit = "usd", range = "1d", feed = null, series = [], port = null;
  let FEES = { stock: { sec_fee_per_million: 20.6, finra_taf_per_share: 0.000195, finra_taf_max: 9.79 }, crypto: { taker_fee_rate: 0.006 } };

  // ---------- auth ----------
  let mode = location.hash === "#login" ? "login" : "signup";
  function setMode(m) {
    mode = m;
    document.querySelectorAll("[data-mode]").forEach((b) => b.setAttribute("aria-pressed", b.dataset.mode === m));
    $("authTitle").textContent = m === "signup" ? "Create your account" : "Welcome back";
    $("authBtn").textContent = m === "signup" ? "Create account with $100" : "Sign in";
    $("agentRow").hidden = m !== "signup";
    $("pw").autocomplete = m === "signup" ? "new-password" : "current-password";
  }
  document.querySelectorAll("[data-mode]").forEach((b) => b.addEventListener("click", () => setMode(b.dataset.mode)));
  $("authForm").addEventListener("submit", async (e) => {
    e.preventDefault();
    const username = $("u").value.trim(), password = $("pw").value;
    $("authBtn").disabled = true;
    try {
      const r = mode === "signup"
        ? await api("/v1/register", { method: "POST", auth: false, body: { username, password, kind: $("isAgent").checked ? "agent" : "human" } })
        : await api("/v1/login", { method: "POST", auth: false, body: { username, password } });
      store.set(KEY, r.api_key); store.set(USER, r.account.username);
      if (mode === "signup") toast("Account created. You have $100.00 to trade.");
      start();
    } catch (err) { toast(err.message, true); } finally { $("authBtn").disabled = false; }
  });
  $("keyBtn").addEventListener("click", async () => {
    const k = $("keyIn").value.trim(); if (!k) return;
    store.set(KEY, k);
    try { const p = await api("/v1/portfolio"); store.set(USER, p.account.username); start(); }
    catch (err) { store.set(KEY, null); toast(err.message, true); }
  });
  $("logout").addEventListener("click", () => { store.set(KEY, null); store.set(USER, null); feed?.close(); feed = null; show(); });

  function show() {
    const inn = !!store.get(KEY);
    $("authView").hidden = inn; $("appView").hidden = !inn; $("logout").hidden = !inn;
    $("who").textContent = inn ? store.get(USER) || "" : "";
    if (!inn) setMode(mode);
  }

  // ---------- portfolio ----------
  async function loadPortfolio() {
    try {
      port = await api("/v1/portfolio");
    } catch (err) {
      if (err.status === 401) { store.set(KEY, null); show(); toast("Session expired. Please sign in again.", true); }
      return;
    }
    Object.keys(held).forEach((k) => delete held[k]);
    port.positions.forEach((p) => (held[p.symbol] = p));
    renderStats(); renderPositions(); renderTicket();
    port.positions.forEach((p) => feed?.add(p.symbol));
  }
  function liveEquity() {
    if (!port) return null;
    return port.cash + port.positions.reduce((t, p) => t + p.qty * (quotes[p.symbol]?.bid ?? p.bid ?? 0), 0);
  }
  function renderStats() {
    if (!port) return;
    const eq = liveEquity(), pnl = eq - port.starting_cash, ret = (pnl / port.starting_cash) * 100;
    $("sEq").textContent = usd(eq, 2); $("sCash").textContent = usd(port.cash, 2);
    $("sPnl").textContent = (pnl > 0 ? "+" : "") + usd(pnl, 2); $("sPnl").className = cls(+pnl.toFixed(2));
    $("sRet").textContent = pct(ret); $("sRet").className = cls(+ret.toFixed(2));
  }
  function renderPositions() {
    if (!port) return;
    $("pos").innerHTML = port.positions.length ? port.positions.map((p) => {
      const bid = quotes[p.symbol]?.bid ?? p.bid, v = bid != null ? p.qty * bid : null, u = v != null ? v - p.cost_basis : null;
      return `<tr><td><button class="tabbtn" data-sym="${esc(p.symbol)}">${esc(p.symbol)}</button></td><td class="n">${esc(fq(p.qty))}</td><td class="n">${esc(usd(p.avg_cost))}</td><td class="n">${esc(usd(quotes[p.symbol]?.price ?? p.price))}</td><td class="n">${esc(usd(v, 2))}</td><td class="n ${cls(u)}">${u == null ? "—" : esc((u > 0 ? "+" : "") + usd(u, 2)) + " (" + esc(pct((u / p.cost_basis) * 100)) + ")"}</td></tr>`;
    }).join("") : `<tr><td colspan="6" class="mute">No positions yet. Pick a symbol and place your first order.</td></tr>`;
  }
  $("pos").addEventListener("click", (e) => { const b = e.target.closest("[data-sym]"); if (b) select(b.dataset.sym); });
  async function loadHistory() {
    try {
      const { orders } = await api("/v1/orders?limit=50");
      $("hist").innerHTML = orders.length ? orders.map((o) => `<tr><td>${esc(new Date(o.filled_at).toLocaleString([], { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" }))}</td><td class="${o.side === "buy" ? "up" : "down"}"><strong>${o.side === "buy" ? "Buy" : "Sell"}</strong></td><td>${esc(o.symbol)}</td><td class="n">${esc(fq(o.qty))}</td><td class="n">${esc(usd(o.price))}</td><td class="n" title="SEC ${o.fees.sec} · TAF ${o.fees.taf} · Exchange ${o.fees.exchange}">${esc(usd(o.fee_total, 2))}</td><td class="n ${cls(o.net_cash)}">${esc((o.net_cash > 0 ? "+" : "") + usd(o.net_cash, 2))}</td><td class="n ${cls(o.realized_pnl)}">${o.realized_pnl == null ? "" : esc((o.realized_pnl > 0 ? "+" : "") + usd(o.realized_pnl, 2))}</td></tr>`).join("")
        : `<tr><td colspan="8" class="mute">Your filled orders will show here.</td></tr>`;
    } catch {}
  }

  // ---------- watchlist ----------
  function saveWl() { store.set(WL_KEY, JSON.stringify(watch)); }
  function renderWl() {
    $("wl").innerHTML = watch.map((s) => {
      const q = quotes[s];
      return `<li id="w-${esc(s)}" aria-current="${s === sel}"><button class="pick" data-sym="${esc(s)}"><span class="s">${esc(s.replace("-USD", ""))}<span class="c ${cls(q?.change_pct)}">${esc(pct(q?.change_pct))}</span></span><span class="p">${q ? esc(usd(q.price)) : "—"}</span></button><button class="x" data-rm="${esc(s)}" aria-label="Remove ${esc(s)}">×</button></li>`;
    }).join("");
  }
  $("wl").addEventListener("click", (e) => {
    const rm = e.target.closest("[data-rm]");
    if (rm) { watch = watch.filter((s) => s !== rm.dataset.rm); saveWl(); if (!held[rm.dataset.rm] && rm.dataset.rm !== sel) feed?.remove(rm.dataset.rm); renderWl(); return; }
    const b = e.target.closest("[data-sym]"); if (b) select(b.dataset.sym);
  });
  $("addForm").addEventListener("submit", async (e) => {
    e.preventDefault();
    let s = $("addIn").value.trim().toUpperCase().replace("/", "-");
    if (!s) return;
    if (/^(BTC|ETH|SOL|DOGE|XRP|ADA|AVAX|LINK|LTC|DOT|SHIB|USDT|USDC)$/.test(s)) s += "-USD";
    try {
      const { quotes: [q] } = await api("/v1/quotes?symbols=" + encodeURIComponent(s), { auth: false });
      if (q.error) throw new Error(q.message);
      quotes[q.symbol] = q;
      if (!watch.includes(q.symbol)) { watch.unshift(q.symbol); saveWl(); }
      $("addIn").value = ""; select(q.symbol);
    } catch (err) { toast(err.message, true); }
  });

  // ---------- selected symbol ----------
  async function select(s) {
    sel = s; feed?.add(s); renderWl(); renderMain(); renderTicket();
    series = [];
    lineChart($("chart"), series);
    try {
      const d = await api(`/v1/candles?symbol=${encodeURIComponent(s)}&range=${range}`, { auth: false });
      if (sel !== s) return;
      series = d.candles; lineChart($("chart"), series);
    } catch { $("mQuote").textContent = "Chart unavailable right now."; }
  }
  document.querySelectorAll(".ranges button").forEach((b) => b.addEventListener("click", () => {
    range = b.dataset.r; document.querySelectorAll(".ranges button").forEach((x) => x.setAttribute("aria-pressed", x === b)); select(sel);
  }));
  function renderMain() {
    const q = quotes[sel];
    $("mSym").textContent = sel; $("mName").textContent = q?.name || (sel.endsWith("-USD") ? "Crypto · 24/7" : "US stock");
    $("mPx").textContent = q ? usd(q.price) : "—";
    $("mCh").textContent = q ? pct(q.change_pct) + (sel.endsWith("-USD") ? " 24h" : " today") : ""; $("mCh").className = cls(q?.change_pct);
    $("mQuote").textContent = q ? `Bid ${usd(q.bid)} · Ask ${usd(q.ask)} · ${q.live ? "streaming" : "updated " + new Date(q.time).toLocaleTimeString()}` : "";
  }

  // ---------- order ticket ----------
  const r2 = (x) => Math.round((x + Number.EPSILON) * 100) / 100, ceil2 = (x) => Math.ceil(x * 100 - 1e-7) / 100;
  const trunc = (x, dp) => Math.floor(x * 10 ** dp + 1e-9) / 10 ** dp;
  function estimate() {
    const q = quotes[sel], a = parseFloat($("amt").value);
    if (!q || !(a > 0)) return null;
    const crypto = sel.endsWith("-USD"), px = side === "buy" ? q.ask : q.bid, dp = crypto ? 8 : 6, rate = crypto ? FEES.crypto.taker_fee_rate : 0;
    let qty = unit === "qty" ? trunc(a, dp) : side === "buy" ? trunc(a / (px * (1 + rate)), dp) : trunc(a / px, dp);
    if (side === "sell" && held[sel]) qty = Math.min(qty, held[sel].qty);
    const gross = r2(qty * px);
    let fee = 0, parts = [];
    if (crypto) { fee = Math.max(0.01, r2(gross * rate)); parts.push(["Exchange fee (0.60%)", fee]); }
    else if (side === "sell") {
      const sec = Math.max(0.01, ceil2((gross * FEES.stock.sec_fee_per_million) / 1e6)), taf = Math.min(FEES.stock.finra_taf_max, Math.max(0.01, ceil2(qty * FEES.stock.finra_taf_per_share)));
      fee = r2(sec + taf); parts.push(["SEC fee", sec], ["FINRA TAF", taf]);
    } else parts.push(["Commission", 0]);
    return { qty, px, gross, fee, parts, total: side === "buy" ? r2(gross + fee) : r2(gross - fee) };
  }
  function renderTicket() {
    document.querySelectorAll("[data-v]").forEach((b) => b.setAttribute("aria-pressed", b.dataset.v === side));
    document.querySelectorAll("[data-u]").forEach((b) => b.setAttribute("aria-pressed", b.dataset.u === unit));
    $("amtLbl").textContent = unit === "usd" ? "Amount (USD)" : `Quantity (${sel.replace("-USD", "")})`;
    $("placeBtn").className = "btn " + side;
    $("placeBtn").textContent = `${side === "buy" ? "Buy" : "Sell"} ${sel.replace("-USD", "")}`;
    const h = held[sel];
    $("avail").innerHTML = side === "buy" ? `Buying power: <strong>${esc(usd(port?.cash, 2))}</strong>`
      : h ? `You hold <strong>${esc(fq(h.qty))}</strong> · <button type="button" class="tabbtn" id="sellAll">Sell all</button>` : "You don't hold any.";
    const q = quotes[sel];
    const closed = q && q.asset_class === "stock" && !q.market_open;
    $("closedNote").hidden = !closed;
    if (closed) $("closedNote").textContent = "US market is closed. Stock orders fill 9:30am–4:00pm ET on trading days. Crypto trades 24/7.";
    const e = estimate();
    $("sum").innerHTML = e ? [["Est. fill price", usd(e.px)], ["Quantity", fq(e.qty)], ["Trade value", usd(e.gross, 2)], ...e.parts.map(([k, v]) => [k, usd(v, 2)])]
      .map(([k, v]) => `<div><span>${esc(k)}</span><span>${esc(v)}</span></div>`).join("") + `<div class="tot"><span>${side === "buy" ? "Total cost" : "You receive"}</span><span>${esc(usd(e.total, 2))}</span></div>`
      : `<div><span>Est. fill price</span><span>${q ? esc(usd(side === "buy" ? q.ask : q.bid)) : "—"}</span></div><div><span class="mute">Enter an amount to see fees</span><span></span></div>`;
    $("placeBtn").disabled = !e || closed || (side === "sell" && !h);
  }
  document.querySelectorAll("[data-v]").forEach((b) => b.addEventListener("click", () => { side = b.dataset.v; renderTicket(); }));
  document.querySelectorAll("[data-u]").forEach((b) => b.addEventListener("click", () => { unit = b.dataset.u; $("amt").value = ""; renderTicket(); }));
  $("amt").addEventListener("input", renderTicket);
  $("avail").addEventListener("click", (e) => { if (e.target.id === "sellAll" && held[sel]) { unit = "qty"; $("amt").value = held[sel].qty; renderTicket(); } });
  $("orderForm").addEventListener("submit", async (e) => {
    e.preventDefault();
    const a = parseFloat($("amt").value); if (!(a > 0)) return;
    const body = { symbol: sel, side };
    if (unit === "usd") body.notional = a; else body.qty = side === "sell" && held[sel] && a >= held[sel].qty ? "all" : a;
    $("placeBtn").disabled = true;
    try {
      const { order: o } = await api("/v1/orders", { method: "POST", body });
      toast(`Filled: ${o.side} ${fq(o.qty)} ${o.symbol} at ${usd(o.price)} · fees ${usd(o.fee_total, 2)}`);
      $("amt").value = "";
      await Promise.all([loadPortfolio(), loadHistory()]);
    } catch (err) { toast(err.message, true); } finally { renderTicket(); }
  });
  $("newKey").addEventListener("click", async () => {
    try {
      const { api_key } = await api("/v1/keys", { method: "POST", body: { label: "web-created" } });
      $("keyOut").innerHTML = `<code>${esc(api_key)}</code>`;
    } catch (err) { toast(err.message, true); }
  });

  // ---------- live loop ----------
  let raf = false;
  function onQuote(q) {
    const prev = quotes[q.symbol]?.price;
    quotes[q.symbol] = { ...quotes[q.symbol], ...q };
    if (q.symbol === sel && q.live && range === "1d" && series.length) {
      series.push({ t: Date.parse(q.time) / 1000 || Date.now() / 1000, c: q.price });
      if (series.length > 600) series.shift();
    }
    if (prev != null && prev !== q.price) {
      const li = document.getElementById("w-" + q.symbol);
      if (li) { li.classList.remove("flash-up", "flash-down"); void li.offsetWidth; li.classList.add(q.price > prev ? "flash-up" : "flash-down"); setTimeout(() => li.classList.remove("flash-up", "flash-down"), 700); }
    }
    if (!raf) {
      raf = true;
      requestAnimationFrame(() => {
        raf = false; renderWl(); renderMain(); renderStats(); renderPositions();
        if (document.activeElement !== $("placeBtn")) renderTicket();
        if (series.length) lineChart($("chart"), series);
      });
    }
  }
  function start() {
    show();
    if (!store.get(KEY)) return;
    feed?.close();
    feed = live([...new Set([...watch, sel])], onQuote);
    renderWl(); select(sel); loadPortfolio(); loadHistory();
  }
  api("/v1/fees", { auth: false }).then((d) => (FEES = d.fees)).catch(() => {});
  setInterval(() => { if (store.get(KEY)) loadPortfolio(); }, 30000);
  start();
}
