//! siTrade engine. All API behaviour lives here: routing, validation, auth (API keys and
//! PBKDF2 passwords), live-quote parsing, fees, order pricing and portfolio math.
//!
//! The engine never does I/O itself. The host (a ~100-line Supabase Edge Function) passes in
//! a request; the engine answers either with a final response or with a list of I/O jobs
//! (HTTP fetches of market data, Postgres RPC calls). The host runs them and resumes the
//! engine with the results. Zero dependencies.

pub mod crypto;
pub mod json;
pub mod market;

use crypto::{b64url, ct_eq, from_b64url, hex, pbkdf2, sha256};
use json::{n, obj, opt, parse, s, Value};
use market::*;
use std::cell::RefCell;

const DOCS: &str = include_str!("docs.md");
const PBKDF2_ITERS: u32 = 100_000;

// ======================= ABI =======================
thread_local! {
    static ENGINE: RefCell<Engine> = RefCell::new(Engine::default());
    static OUT: RefCell<Vec<u8>> = RefCell::new(Vec::new());
}

#[no_mangle]
pub extern "C" fn alloc(len: u32) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(len as usize);
    let p = v.as_mut_ptr();
    core::mem::forget(v);
    p
}
#[no_mangle]
pub unsafe extern "C" fn dealloc(ptr: *mut u8, len: u32) {
    drop(Vec::from_raw_parts(ptr, 0, len as usize));
}
#[no_mangle]
pub extern "C" fn out_len() -> u32 {
    OUT.with(|o| o.borrow().len() as u32)
}
fn input(ptr: *mut u8, len: u32) -> String {
    let bytes = unsafe { Vec::from_raw_parts(ptr, len as usize, len as usize) };
    String::from_utf8(bytes).unwrap_or_default()
}
fn output(s: String) -> *const u8 {
    OUT.with(|o| {
        let mut o = o.borrow_mut();
        *o = s.into_bytes();
        o.as_ptr()
    })
}

/// Start handling a request. Input: JSON {method, path, query, auth, ip, body, now, rand, base}.
#[no_mangle]
pub extern "C" fn handle(ptr: *mut u8, len: u32) -> *const u8 {
    let req = input(ptr, len);
    output(ENGINE.with(|e| e.borrow_mut().start(&req)))
}
/// Resume request `id` with a JSON array of I/O results [{status, body}].
#[no_mangle]
pub extern "C" fn resume(id: u32, ptr: *mut u8, len: u32) -> *const u8 {
    let res = input(ptr, len);
    output(ENGINE.with(|e| e.borrow_mut().resume(id, &res)))
}

// ======================= Engine =======================
#[derive(Default)]
pub struct Engine {
    next_id: u32,
    ctxs: Vec<(u32, Ctx)>,
    cache: Vec<(f64, Quote)>, // (fetched_at seconds, quote)
}

enum Step {
    Io(Vec<Value>),
    Done(u16, Value),
    Text(String),
}

struct Want {
    sym: String,
    class: Class,
    at: usize, // index of first io for this symbol
}

#[derive(Default)]
struct Ctx {
    method: String,
    path: String,
    query: Value,
    auth: String,
    ip: String,
    body: String,
    now: f64, // seconds
    rand: Vec<u8>,
    base: String,
    stage: u32,
    acc: Value,
    data: Value,
    wants: Vec<Want>,
    quotes: Vec<Quote>,
    qerrs: Vec<(String, &'static str, String)>,
    extra_at: usize,
    order: Option<OrderReq>,
}

#[derive(Clone)]
struct OrderReq {
    sym: String,
    class: Class,
    buy: bool,
    qty: Option<f64>,
    notional: Option<f64>,
    sell_all: bool,
    preview: bool,
}

type R = Result<Step, (u16, &'static str, String)>;
fn err<T>(status: u16, code: &'static str, msg: &str) -> Result<T, (u16, &'static str, String)> {
    Err((status, code, msg.to_string()))
}
fn fetch(url: String) -> Value { obj(vec![("fetch", Value::Str(url))]) }
fn rpc(name: &str, args: Value) -> Value { obj(vec![("rpc", s(name)), ("args", args)]) }
fn cat(parts: &[&str]) -> String { parts.concat() }

impl Engine {
    pub fn start(&mut self, raw: &str) -> String {
        let r = parse(raw).unwrap_or(Value::Null);
        let path = r.get("path").as_str().unwrap_or("/");
        let path = match path.find("/sitrade") { Some(i) => &path[i + 8..], None => path };
        let path = path.trim_end_matches('/');
        let ctx = Ctx {
            method: r.get("method").as_str().unwrap_or("GET").to_string(),
            path: if path.is_empty() { "/".into() } else { path.to_string() },
            query: r.get("query").clone(),
            auth: r.get("auth").as_str().unwrap_or("").to_string(),
            ip: r.get("ip").as_str().unwrap_or("unknown").to_string(),
            body: r.get("body").as_str().unwrap_or("").to_string(),
            now: r.get("now").as_f64().unwrap_or(0.0) / 1000.0,
            rand: crypto::from_hex(r.get("rand").as_str().unwrap_or("")).unwrap_or_default(),
            base: r.get("base").as_str().unwrap_or("").to_string(),
            data: Value::Null,
            ..Default::default()
        };
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        self.run(id, ctx, Vec::new())
    }

    pub fn resume(&mut self, id: u32, raw: &str) -> String {
        let pos = self.ctxs.iter().position(|(i, _)| *i == id);
        let Some(pos) = pos else { return done(500, &error_body("internal", "Unknown request.")); };
        let (_, ctx) = self.ctxs.swap_remove(pos);
        let res = parse(raw).map(|v| v.arr().to_vec()).unwrap_or_default();
        self.run(id, ctx, res)
    }

    fn run(&mut self, id: u32, mut ctx: Ctx, res: Vec<Value>) -> String {
        let out = self.step(&mut ctx, &res);
        // Keep the context list from growing if a host ever drops a request.
        if self.ctxs.len() > 512 { self.ctxs.drain(..256); }
        match out {
            Ok(Step::Io(ios)) => {
                ctx.stage += 1;
                self.ctxs.push((id, ctx));
                let mut o = String::from("{\"id\":");
                json::push_u64(id as u64, &mut o);
                o.push_str(",\"io\":");
                o.push_str(&Value::Arr(ios).to_json());
                o.push('}');
                o
            }
            Ok(Step::Done(st, v)) => done(st, &v.to_json()),
            Ok(Step::Text(t)) => {
                obj(vec![("status", n(200.0)), ("type", s("text/plain; charset=utf-8")), ("body", Value::Str(t))]).to_json()
            }
            Err((st, code, msg)) => done(st, &error_body(code, &msg)),
        }
    }

    // ---------- quotes with a shared cache ----------
    fn plan_quotes(&mut self, ctx: &mut Ctx, syms: &[(String, Class)], max_age: f64, ios: &mut Vec<Value>) {
        for (sym, class) in syms {
            if ctx.quotes.iter().any(|q| &q.symbol == sym) || ctx.wants.iter().any(|w| &w.sym == sym) { continue; }
            if let Some((_, q)) = self.cache.iter().find(|(t, q)| &q.symbol == sym && ctx.now - t < max_age) {
                ctx.quotes.push(q.clone());
                continue;
            }
            ctx.wants.push(Want { sym: sym.clone(), class: *class, at: ios.len() });
            match class {
                Class::Crypto => { ios.push(fetch(coinbase_ticker_url(sym))); ios.push(fetch(coinbase_stats_url(sym))); }
                Class::Stock => ios.push(fetch(yahoo_url(sym, "1d", "1d"))),
            }
        }
    }
    fn collect_quotes(&mut self, ctx: &mut Ctx, res: &[Value]) {
        let wants = core::mem::take(&mut ctx.wants);
        for w in wants {
            let r0 = res.get(w.at).unwrap_or(&json::NULL);
            let st = r0.get("status").f() as u16;
            let b0 = parse(r0.get("body").as_str().unwrap_or("")).unwrap_or(Value::Null);
            let q = match w.class {
                Class::Crypto => {
                    let r1 = res.get(w.at + 1).unwrap_or(&json::NULL);
                    let b1 = parse(r1.get("body").as_str().unwrap_or("")).unwrap_or(Value::Null);
                    parse_crypto(&w.sym, st, &b0, &b1)
                }
                Class::Stock => parse_stock(&w.sym, st, &b0, ctx.now),
            };
            match q {
                Ok(q) => {
                    self.cache.retain(|(_, c)| c.symbol != q.symbol);
                    if self.cache.len() > 300 { self.cache.remove(0); }
                    self.cache.push((ctx.now, q.clone()));
                    ctx.quotes.push(q);
                }
                Err(QErr::NotFound(sy)) => ctx.qerrs.push((w.sym, "unknown_symbol", cat(&[&sy, " was not found."]))),
                Err(QErr::Unsupported(m)) => ctx.qerrs.push((w.sym, "unsupported_instrument", cat(&[&m, ". Only US stocks/ETFs and Coinbase USD crypto pairs trade here."]))),
                Err(QErr::Feed(_)) => ctx.qerrs.push((w.sym, "quote_unavailable", "The quote feed did not answer. Try again in a moment.".into())),
            }
        }
    }

    // ---------- the router / state machine ----------
    fn step(&mut self, c: &mut Ctx, res: &[Value]) -> R {
        let m = c.method.as_str();
        let p = c.path.clone();
        let p = p.as_str();
        match (m, p) {
            ("GET", "/") | ("GET", "/v1") => Ok(Step::Done(200, obj(vec![
                ("name", s("siTrade API")),
                ("description", s("Virtual (paper) trading of US stocks and crypto at live prices. Every account starts with $100. Virtual money only.")),
                ("docs", Value::Str(cat(&[&c.base, "/docs"]))),
                ("self_register", s("POST /v1/register {\"username\":\"my-agent\",\"kind\":\"agent\"}")),
                ("engine", s("Rust compiled to WebAssembly, zero dependencies")),
            ]))),
            ("GET", "/docs") | ("GET", "/llms.txt") | ("GET", "/v1/docs") => Ok(Step::Text(DOCS.replace("{BASE}", &c.base))),
            ("GET", "/v1/fees") => Ok(Step::Done(200, obj(vec![("fees", fee_schedule()), ("notes", Value::Arr(FEE_NOTES.iter().map(|x| s(x)).collect()))]))),
            ("GET", "/v1/markets") => Ok(Step::Done(200, markets())),
            ("POST", "/v1/register") => self.register(c, res),
            ("POST", "/v1/login") => self.login(c, res),
            ("GET", "/v1/quotes") => self.quotes(c, res),
            ("GET", "/v1/candles") => self.candles(c, res),
            ("GET", "/v1/leaderboard") => self.leaderboard(c, res),
            _ => self.authed(c, res),
        }
    }

    fn register(&mut self, c: &mut Ctx, res: &[Value]) -> R {
        if c.stage == 0 {
            let b = body_json(c)?;
            let username = b.get("username").as_str().unwrap_or("").trim().to_string();
            let kind = if b.get("kind").as_str() == Some("human") { "human" } else { "agent" };
            let pw = b.get("password").as_str();
            if !valid_username(&username) { return err(400, "bad_username", "Username: 3-32 letters, digits, _ or -."); }
            if kind == "human" && pw.map_or(true, |x| x.chars().count() < 8) { return err(400, "weak_password", "Humans need a password of 8+ characters."); }
            if pw.map_or(false, |x| x.chars().count() < 8) { return err(400, "weak_password", "Password must be 8+ characters."); }
            if pw.map_or(false, |x| x.len() > 200) { return err(400, "weak_password", "Password is too long."); }
            let desc: String = b.get("description").as_str().unwrap_or("").chars().take(280).collect();
            let pw_hash = match pw { Some(p) => Value::Str(hash_password(p, rand(c, 0, 16))), None => Value::Null };
            let key = new_key(rand(c, 16, 40));
            c.data = Value::Str(key.clone());
            return Ok(Step::Io(vec![rpc("sitrade_register", obj(vec![
                ("p_username", s(&username)), ("p_kind", s(kind)), ("p_password_hash", pw_hash),
                ("p_description", if desc.is_empty() { Value::Null } else { Value::Str(desc) }),
                ("p_ip", Value::Str(hex(&sha256(c.ip.as_bytes())))),
                ("p_key_hash", Value::Str(key_hash(&key))), ("p_prefix", Value::Str(key[..12].to_string())),
            ]))]));
        }
        let r = rpc_result(&res[0])?;
        let mut acc = r.clone();
        acc.set("cash", n(r.get("cash").f()));
        Ok(Step::Done(201, obj(vec![
            ("account", acc), ("api_key", c.data.clone()),
            ("note", s("Store this API key now; it is shown only once. Send it as `Authorization: Bearer <key>`.")),
        ])))
    }

    fn login(&mut self, c: &mut Ctx, res: &[Value]) -> R {
        match c.stage {
            0 => {
                let b = body_json(c)?;
                c.data = b.clone();
                Ok(Step::Io(vec![rpc("sitrade_login_lookup", obj(vec![("p_username", s(b.get("username").as_str().unwrap_or("")))]))]))
            }
            1 => {
                let a = rpc_result(&res[0])?;
                let pw = c.data.get("password").as_str().unwrap_or("");
                if a.is_null() || !verify_password(pw, a.get("password_hash").as_str().unwrap_or("")) {
                    return err(401, "bad_credentials", "Wrong username or password.");
                }
                let key = new_key(rand(c, 16, 40));
                c.acc = obj(vec![("id", a.get("id").clone()), ("username", a.get("username").clone()), ("kind", a.get("kind").clone())]);
                c.data = Value::Str(key.clone());
                Ok(Step::Io(vec![rpc("sitrade_add_key", obj(vec![
                    ("p_account", a.get("id").clone()), ("p_key_hash", Value::Str(key_hash(&key))),
                    ("p_prefix", Value::Str(key[..12].to_string())), ("p_label", s("web")),
                ]))]))
            }
            _ => {
                rpc_result(&res[0])?;
                Ok(Step::Done(200, obj(vec![("account", c.acc.clone()), ("api_key", c.data.clone())])))
            }
        }
    }

    fn quotes(&mut self, c: &mut Ctx, res: &[Value]) -> R {
        if c.stage == 0 {
            let raw = c.query.get("symbols").as_str().unwrap_or("").to_string();
            let mut syms = Vec::new();
            for part in raw.split(',').map(|x| x.trim()).filter(|x| !x.is_empty()).take(25) {
                match normalize(part) {
                    Some(x) => syms.push(x),
                    None => c.qerrs.push((part.to_ascii_uppercase(), "bad_symbol", cat(&["Unrecognized symbol \"", part, "\". Stocks: AAPL. Crypto: BTC-USD."]))),
                }
            }
            if syms.is_empty() && c.qerrs.is_empty() { return err(400, "missing_symbols", "Pass ?symbols=AAPL,BTC-USD"); }
            c.data = Value::Arr(syms.iter().map(|(x, _)| s(x)).collect());
            let mut ios = Vec::new();
            self.plan_quotes(c, &syms, 1.5, &mut ios);
            if !ios.is_empty() { return Ok(Step::Io(ios)); }
        } else {
            self.collect_quotes(c, res);
        }
        let mut out = Vec::new();
        for sym in c.data.arr() {
            let sym = sym.as_str().unwrap_or("");
            if let Some(q) = c.quotes.iter().find(|q| q.symbol == sym) { out.push(q.to_value()); }
        }
        for (sym, code, msg) in &c.qerrs {
            out.push(obj(vec![("symbol", s(sym)), ("error", s(code)), ("message", s(msg))]));
        }
        Ok(Step::Done(200, obj(vec![("quotes", Value::Arr(out))])))
    }

    fn candles(&mut self, c: &mut Ctx, res: &[Value]) -> R {
        let raw = c.query.get("symbol").as_str().unwrap_or("").to_string();
        let Some((sym, class)) = normalize(&raw) else { return err(400, "bad_symbol", "Unrecognized symbol. Stocks: AAPL. Crypto: BTC-USD."); };
        let range = match c.query.get("range").as_str().unwrap_or("1d") { "5d" => "5d", "1mo" => "1mo", "1y" => "1y", _ => "1d" };
        if c.stage == 0 {
            let url = match class {
                Class::Crypto => {
                    let g = match range { "5d" => "3600", "1mo" => "21600", "1y" => "86400", _ => "300" };
                    cat(&["https://api.exchange.coinbase.com/products/", &sym, "/candles?granularity=", g])
                }
                Class::Stock => yahoo_url(&sym, match range { "5d" => "30m", "1mo" | "1y" => "1d", _ => "5m" }, range),
            };
            return Ok(Step::Io(vec![fetch(url)]));
        }
        let st = res[0].get("status").f() as u16;
        if st != 200 { return err(502, "candles_unavailable", "The chart feed did not answer."); }
        let b = parse(res[0].get("body").as_str().unwrap_or("")).unwrap_or(Value::Null);
        Ok(Step::Done(200, obj(vec![("symbol", s(&sym)), ("range", s(range)), ("candles", parse_candles(class, &b))])))
    }

    fn leaderboard(&mut self, c: &mut Ctx, res: &[Value]) -> R {
        if c.stage == 0 { return Ok(Step::Io(vec![rpc("sitrade_leaderboard", obj(vec![]))])); }
        if c.stage == 1 {
            c.data = rpc_result(&res[0])?;
            let mut syms = Vec::new();
            for row in c.data.arr() {
                for p in row.get("pos").arr() {
                    if let Some(x) = normalize(p.get("symbol").as_str().unwrap_or("")) { syms.push(x); }
                }
            }
            let mut ios = Vec::new();
            self.plan_quotes(c, &syms, 15.0, &mut ios);
            if !ios.is_empty() { return Ok(Step::Io(ios)); }
        } else {
            self.collect_quotes(c, res);
        }
        let mut rows: Vec<(f64, Value)> = c.data.arr().iter().map(|r| {
            let mv: f64 = r.get("pos").arr().iter().map(|p| {
                let sym = p.get("symbol").as_str().unwrap_or("");
                p.get("qty").f() * c.quotes.iter().find(|q| q.symbol == sym).map_or(0.0, |q| q.bid)
            }).sum();
            let eq = r2(r.get("cash").f() + mv);
            let start = r.get("starting_cash").f();
            (eq, obj(vec![
                ("username", r.get("username").clone()), ("kind", r.get("kind").clone()),
                ("equity", n(eq)), ("return_pct", n(r2((eq - start) / start * 100.0))), ("trades", r.get("trades").clone()),
            ]))
        }).collect();
        rows.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(core::cmp::Ordering::Equal));
        let board: Vec<Value> = rows.into_iter().take(50).enumerate().map(|(i, (_, mut v))| {
            if let Value::Obj(o) = &mut v { o.insert(0, ("rank".into(), n((i + 1) as f64))); }
            v
        }).collect();
        Ok(Step::Done(200, obj(vec![("leaderboard", Value::Arr(board))])))
    }

    // ---------- authenticated routes ----------
    fn authed(&mut self, c: &mut Ctx, res: &[Value]) -> R {
        if c.stage == 0 {
            let key = c.auth.trim();
            let key = key.strip_prefix("Bearer ").or(key.strip_prefix("bearer ")).unwrap_or(key).trim();
            if !key.starts_with("sit_") || key.len() > 100 {
                if !is_known_route(&c.method, &c.path) { return not_found(c); }
                return err(401, "unauthorized", "Send your API key as `Authorization: Bearer sit_...`.");
            }
            return Ok(Step::Io(vec![rpc("sitrade_auth", obj(vec![("p_key_hash", Value::Str(key_hash(key)))]))]));
        }
        if c.stage == 1 {
            let a = rpc_result(&res[0])?;
            if a.is_null() { return err(401, "unauthorized", "Invalid or revoked API key."); }
            c.acc = a;
        }
        let id = c.acc.get("id").clone();
        let m = c.method.clone();
        let p = c.path.clone();
        match (m.as_str(), p.as_str()) {
            ("GET", "/v1/portfolio") | ("GET", "/v1/me") | ("GET", "/v1/account") | ("GET", "/v1/positions") => self.portfolio(c, res),
            ("GET", "/v1/orders") | ("GET", "/v1/trades") => {
                if c.stage == 1 {
                    let lim = c.query.get("limit").as_f64().unwrap_or(50.0).clamp(1.0, 200.0);
                    return Ok(Step::Io(vec![rpc("sitrade_orders", obj(vec![("p_account", id), ("p_limit", n(floor(lim)))]))]));
                }
                let rows = rpc_result(&res[0])?;
                Ok(Step::Done(200, obj(vec![("orders", Value::Arr(rows.arr().iter().map(fmt_trade).collect()))])))
            }
            ("POST", "/v1/orders") | ("POST", "/v1/orders/preview") => self.order(c, res),
            ("GET", "/v1/keys") => {
                if c.stage == 1 { return Ok(Step::Io(vec![rpc("sitrade_keys", obj(vec![("p_account", id)]))])); }
                Ok(Step::Done(200, obj(vec![("keys", rpc_result(&res[0])?)])))
            }
            ("POST", "/v1/keys") => {
                if c.stage == 1 {
                    let label: String = parse(&c.body).unwrap_or(Value::Null).get("label").as_str().unwrap_or("extra").chars().take(40).collect();
                    let key = new_key(rand(c, 16, 40));
                    c.data = Value::Str(key.clone());
                    return Ok(Step::Io(vec![rpc("sitrade_add_key", obj(vec![
                        ("p_account", id), ("p_key_hash", Value::Str(key_hash(&key))), ("p_prefix", Value::Str(key[..12].to_string())), ("p_label", Value::Str(label)),
                    ]))]));
                }
                rpc_result(&res[0])?;
                Ok(Step::Done(201, obj(vec![("api_key", c.data.clone())])))
            }
            ("DELETE", path) if path.starts_with("/v1/keys/") => {
                if c.stage == 1 {
                    let prefix = path["/v1/keys/".len()..].to_string();
                    return Ok(Step::Io(vec![rpc("sitrade_revoke_key", obj(vec![("p_account", id), ("p_prefix", Value::Str(prefix))]))]));
                }
                Ok(Step::Done(200, obj(vec![("revoked", rpc_result(&res[0])?)])))
            }
            ("DELETE", "/v1/account") | ("DELETE", "/v1/me") => {
                if c.stage == 1 {
                    // Deleting is permanent, so the caller must repeat its username to confirm.
                    let body = parse(&c.body).unwrap_or(Value::Null);
                    let confirm = body.get("confirm").as_str().or(c.query.get("confirm").as_str()).unwrap_or("").to_string();
                    let user = c.acc.get("username").as_str().unwrap_or("").to_string();
                    if confirm != user {
                        return err(400, "confirm_required",
                            "Deleting an account is permanent. Repeat your username to confirm: {\"confirm\":\"<your username>\"} (or ?confirm=<your username>).");
                    }
                    return Ok(Step::Io(vec![rpc("sitrade_delete_account", obj(vec![("p_account", id)]))]));
                }
                let gone = rpc_result(&res[0])?;
                if gone.is_null() { return err(404, "not_found", "Account not found."); }
                Ok(Step::Done(200, obj(vec![("deleted", Value::Bool(true)), ("username", c.acc.get("username").clone()),
                    ("note", s("The account, its API keys, positions and trade history are permanently deleted."))])))
            }
            _ => not_found(c),
        }
    }

    fn portfolio(&mut self, c: &mut Ctx, res: &[Value]) -> R {
        if c.stage == 1 {
            return Ok(Step::Io(vec![rpc("sitrade_portfolio", obj(vec![("p_account", c.acc.get("id").clone())]))]));
        }
        if c.stage == 2 {
            c.data = rpc_result(&res[0])?;
            let syms: Vec<(String, Class)> = c.data.get("positions").arr().iter().filter_map(|p| normalize(p.get("symbol").as_str().unwrap_or(""))).collect();
            let mut ios = Vec::new();
            self.plan_quotes(c, &syms, 5.0, &mut ios);
            if !ios.is_empty() { return Ok(Step::Io(ios)); }
        } else {
            self.collect_quotes(c, res);
        }
        let d = &c.data;
        let mut mv = 0.0;
        let positions: Vec<Value> = d.get("positions").arr().iter().map(|p| {
            let sym = p.get("symbol").as_str().unwrap_or("");
            let q = c.quotes.iter().find(|q| q.symbol == sym);
            let qty = p.get("qty").f();
            let basis = p.get("cost_basis").f();
            let value = q.map(|q| r2(qty * q.bid));
            if let Some(v) = value { mv += v; }
            obj(vec![
                ("symbol", s(sym)), ("asset_class", p.get("asset_class").clone()), ("qty", n(qty)),
                ("avg_cost", n(if qty > 0.0 { basis / qty } else { 0.0 })), ("cost_basis", n(basis)),
                ("price", opt(q.map(|q| q.price))), ("bid", opt(q.map(|q| q.bid))), ("market_value", opt(value)),
                ("unrealized_pnl", opt(value.map(|v| r2(v - basis)))),
                ("unrealized_pnl_pct", opt(value.filter(|_| basis > 0.0).map(|v| r2((v - basis) / basis * 100.0)))),
                ("change_pct_today", opt(q.and_then(|q| q.change_pct()))),
            ])
        }).collect();
        let cash = d.get("cash").f();
        let start = d.get("starting_cash").f();
        let eq = r2(cash + mv);
        let acc = obj(vec![("id", c.acc.get("id").clone()), ("username", c.acc.get("username").clone()), ("kind", c.acc.get("kind").clone()), ("created_at", c.acc.get("created_at").clone())]);
        if c.path == "/v1/positions" { return Ok(Step::Done(200, obj(vec![("positions", Value::Arr(positions))]))); }
        Ok(Step::Done(200, obj(vec![
            ("account", acc), ("cash", n(cash)), ("market_value", n(r2(mv))), ("equity", n(eq)), ("starting_cash", n(start)),
            ("total_pnl", n(r2(eq - start))), ("total_return_pct", n(r2((eq - start) / start * 100.0))),
            ("positions", Value::Arr(positions)),
        ])))
    }

    fn order(&mut self, c: &mut Ctx, res: &[Value]) -> R {
        if c.stage == 1 {
            let b = body_json(c)?;
            let side = b.get("side").as_str().unwrap_or("").to_ascii_lowercase();
            if side != "buy" && side != "sell" { return err(400, "bad_side", "side must be \"buy\" or \"sell\"."); }
            if let Some(t) = b.get("type").as_str() { if t != "market" { return err(400, "unsupported_type", "Only market orders are supported."); } }
            let Some((sym, class)) = normalize(b.get("symbol").as_str().unwrap_or("")) else {
                return err(400, "bad_symbol", "Unrecognized symbol. Stocks: ticker like AAPL. Crypto: BASE-USD like BTC-USD.");
            };
            let sell_all = b.get("qty").as_str() == Some("all");
            let qty = if sell_all { None } else { b.get("qty").as_f64() };
            let notional = b.get("notional").as_f64();
            if sell_all && side != "sell" { return err(400, "bad_size", "qty \"all\" is only for sells."); }
            if !sell_all && qty.is_some() == notional.is_some() { return err(400, "bad_size", "Give exactly one of qty (units) or notional (USD)."); }
            if qty.map_or(false, |x| !(x > 0.0 && x < 1e12)) || notional.map_or(false, |x| !(x > 0.0 && x < 1e12)) {
                return err(400, "bad_size", "Size must be a positive number.");
            }
            c.order = Some(OrderReq { sym: sym.clone(), class, buy: side == "buy", qty, notional, sell_all, preview: c.path.ends_with("/preview") });
            let mut ios = Vec::new();
            self.plan_quotes(c, &[(sym.clone(), class)], 1.0, &mut ios);
            c.extra_at = ios.len();
            ios.push(rpc("sitrade_position", obj(vec![("p_account", c.acc.get("id").clone()), ("p_symbol", s(&sym))])));
            return Ok(Step::Io(ios));
        }
        if c.stage == 2 {
            self.collect_quotes(c, res);
            let o = c.order.clone().unwrap();
            if let Some((_, code, msg)) = c.qerrs.first() {
                let st = if *code == "quote_unavailable" { 502 } else if *code == "unknown_symbol" { 404 } else { 400 };
                return Err((st, code, msg.clone()));
            }
            let q = c.quotes.iter().find(|q| q.symbol == o.sym).cloned().unwrap();
            if !q.market_open {
                let mut m = String::from("The US stock market is closed. Regular hours are 9:30am-4:00pm ET on trading days.");
                if let Some(no) = &q.next_open { m.push_str(" Next open: "); m.push_str(no); m.push('.'); }
                m.push_str(" Crypto trades 24/7.");
                return Err((409, "market_closed", m));
            }
            let held = rpc_result(&res[c.extra_at])?.as_f64().unwrap_or(0.0);
            let dp = qty_dp(o.class);
            let (mut qty, mut notional) = (o.qty, o.notional);
            if !o.buy {
                if held <= 0.0 { return err(400, "insufficient_position", "You don't hold any of this."); }
                if o.sell_all { qty = Some(held); }
                if let Some(x) = qty { if x > held && x - held < 1e-6 { qty = Some(held); } }
                if let Some(usd) = notional { qty = Some((trunc_dp(usd / q.bid, dp)).min(held)); notional = None; }
            }
            let f = price_order(&q, o.buy, qty, notional).map_err(|(code, msg)| (400u16, code, msg))?;
            if o.preview {
                return Ok(Step::Done(200, obj(vec![
                    ("preview", obj(vec![
                        ("symbol", s(&q.symbol)), ("asset_class", s(q.class.name())), ("side", s(if o.buy { "buy" } else { "sell" })),
                        ("type", s("market")), ("qty", n(f.qty)), ("price", n(f.price)), ("gross", n(f.gross)),
                        ("fees", fees_obj(f.commission, f.sec, f.taf, f.exchange)), ("fee_total", n(f.fee_total)), ("net_cash", n(f.net_cash)),
                        ("quote", obj(vec![("bid", n(q.bid)), ("ask", n(q.ask)), ("time", s(&q.time))])),
                    ])),
                    ("cash", n(c.acc.get("cash").f())), ("held", n(held)),
                ])));
            }
            return Ok(Step::Io(vec![rpc("sitrade_execute_trade", obj(vec![
                ("p_account", c.acc.get("id").clone()), ("p_symbol", s(&q.symbol)), ("p_class", s(q.class.name())),
                ("p_side", s(if o.buy { "buy" } else { "sell" })), ("p_qty", n(f.qty)), ("p_price", n(f.price)), ("p_gross", n(f.gross)),
                ("p_fee_commission", n(f.commission)), ("p_fee_sec", n(f.sec)), ("p_fee_taf", n(f.taf)), ("p_fee_exchange", n(f.exchange)),
                ("p_bid", n(q.bid)), ("p_ask", n(q.ask)), ("p_quote_time", if q.time.is_empty() { Value::Null } else { s(&q.time) }),
            ]))]));
        }
        let t = match rpc_result(&res[0]) {
            Ok(t) => t,
            Err((_, _, msg)) if msg.starts_with("insufficient_funds") => return Err((400, "insufficient_funds", cat(&["Not enough cash. ", after_colon(&msg)]))),
            Err((_, _, msg)) if msg.starts_with("insufficient_position") => return Err((400, "insufficient_position", cat(&["Not enough to sell. ", after_colon(&msg)]))),
            Err(e) => return Err(e),
        };
        Ok(Step::Done(201, obj(vec![("status", s("filled")), ("order", fmt_trade(&t))])))
    }
}

// ======================= helpers =======================
fn done(status: u16, body: &str) -> String {
    obj(vec![("status", n(status as f64)), ("type", s("application/json")), ("body", s(body))]).to_json()
}
fn error_body(code: &str, msg: &str) -> String {
    obj(vec![("error", obj(vec![("code", s(code)), ("message", s(msg))]))]).to_json()
}
fn not_found(c: &Ctx) -> R {
    Err((404, "not_found", cat(&["No route ", &c.method, " ", &c.path, ". See /docs."])))
}
fn is_known_route(m: &str, p: &str) -> bool {
    matches!((m, p), ("GET", "/v1/portfolio") | ("GET", "/v1/me") | ("GET", "/v1/account") | ("GET", "/v1/positions")
        | ("GET", "/v1/orders") | ("GET", "/v1/trades") | ("POST", "/v1/orders") | ("POST", "/v1/orders/preview")
        | ("GET", "/v1/keys") | ("POST", "/v1/keys") | ("DELETE", "/v1/account") | ("DELETE", "/v1/me")) || (m == "DELETE" && p.starts_with("/v1/keys/"))
}
fn after_colon(m: &str) -> &str { m.split_once(": ").map_or("", |x| x.1) }
fn body_json(c: &Ctx) -> Result<Value, (u16, &'static str, String)> {
    match parse(&c.body) { Some(v @ Value::Obj(_)) => Ok(v), _ => err(400, "bad_json", "Request body must be a JSON object.") }
}
/// PostgREST RPC result: 2xx -> parsed JSON; otherwise an error carrying the DB message.
fn rpc_result(r: &Value) -> Result<Value, (u16, &'static str, String)> {
    let st = r.get("status").f() as u16;
    let body = parse(r.get("body").as_str().unwrap_or("")).unwrap_or(Value::Null);
    if (200..300).contains(&st) { return Ok(body); }
    let msg = body.get("message").as_str().unwrap_or("").to_string();
    match msg.as_str() {
        "username_taken" => err(409, "username_taken", "That username is taken."),
        "rate_limited" => err(429, "rate_limited", "Too many accounts created from this address. Try again later."),
        m if m.starts_with("insufficient_") => Err((400, "db", msg)),
        _ => err(502, "storage_error", "The database did not answer. Try again in a moment."),
    }
}
fn valid_username(u: &str) -> bool {
    (3..=32).contains(&u.len()) && u.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}
fn rand(c: &Ctx, a: usize, b: usize) -> Vec<u8> {
    c.rand.get(a..b).map(|x| x.to_vec()).unwrap_or_else(|| sha256(&c.rand)[..(b - a).min(32)].to_vec())
}
fn new_key(r: Vec<u8>) -> String { cat(&["sit_", &b64url(&r)]) }
fn key_hash(k: &str) -> String { hex(&sha256(k.as_bytes())) }
pub fn hash_password(pw: &str, salt: Vec<u8>) -> String {
    let mut it = String::new();
    json::push_u64(PBKDF2_ITERS as u64, &mut it);
    cat(&["pbkdf2$", &it, "$", &b64url(&salt), "$", &b64url(&pbkdf2(pw.as_bytes(), &salt, PBKDF2_ITERS))])
}
pub fn verify_password(pw: &str, stored: &str) -> bool {
    let parts: Vec<&str> = stored.split('$').collect();
    if parts.len() != 4 || parts[0] != "pbkdf2" { return false; }
    let (Ok(iters), Some(salt), Some(want)) = (parts[1].parse::<u32>(), from_b64url(parts[2]), from_b64url(parts[3])) else { return false };
    if iters == 0 || iters > 1_000_000 { return false; }
    ct_eq(&pbkdf2(pw.as_bytes(), &salt, iters), &want)
}
fn fees_obj(cm: f64, sec: f64, taf: f64, ex: f64) -> Value {
    obj(vec![("commission", n(cm)), ("sec", n(sec)), ("taf", n(taf)), ("exchange", n(ex))])
}
fn fmt_trade(t: &Value) -> Value {
    let o = |k: &str| opt(t.get(k).as_f64());
    obj(vec![
        ("id", o("id")), ("symbol", t.get("symbol").clone()), ("asset_class", t.get("asset_class").clone()), ("side", t.get("side").clone()),
        ("type", s("market")), ("status", s("filled")), ("qty", o("qty")), ("price", o("price")), ("gross", o("gross")),
        ("fees", fees_obj(t.get("fee_commission").f(), t.get("fee_sec").f(), t.get("fee_taf").f(), t.get("fee_exchange").f())),
        ("fee_total", o("fee_total")), ("net_cash", o("net_cash")), ("realized_pnl", o("realized_pnl")), ("cash_after", o("cash_after")),
        ("filled_at", t.get("created_at").clone()),
    ])
}

const FEE_NOTES: [&str; 5] = [
    "Stocks: $0 commission. Sells pay the SEC Section 31 fee ($20.60 per $1M sold) and the FINRA TAF ($0.000195/share, max $9.79), each rounded up to the cent, passed through as real brokers do.",
    "Stocks: buys fill at the ask and sells at the bid. The quote feed has no live NBBO, so a 1 bp half-spread (min $0.01) is applied around the last trade.",
    "Stocks: market orders only fill during regular hours (9:30am-4:00pm ET on trading days).",
    "Crypto: Coinbase Advanced lowest-tier taker fee, 0.60% of trade value. Fills at the live Coinbase best bid/ask, so the real spread applies.",
    "Minimum order: $1.",
];

fn markets() -> Value {
    let list = |xs: &[&str]| Value::Arr(xs.iter().map(|x| s(x)).collect());
    obj(vec![
        ("stocks", obj(vec![("note", s("Any US-listed stock or ETF ticker (e.g. AAPL, NVDA, SPY).")), ("popular", list(&["AAPL", "MSFT", "NVDA", "TSLA", "AMZN", "GOOGL", "META", "AMD", "SPY", "QQQ"]))])),
        ("crypto", obj(vec![("note", s("Any Coinbase USD pair, written BASE-USD.")), ("popular", list(&["BTC-USD", "ETH-USD", "SOL-USD", "XRP-USD", "DOGE-USD", "ADA-USD", "AVAX-USD", "LINK-USD"]))])),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn passwords() {
        let h = hash_password("correct horse", vec![7u8; 16]);
        assert!(verify_password("correct horse", &h));
        assert!(!verify_password("wrong horse", &h));
    }
    #[test]
    fn flow_register_io_then_done() {
        let mut e = Engine::default();
        let out = e.start(r#"{"method":"POST","path":"/sitrade/v1/register","body":"{\"username\":\"bot_1\"}","now":1,"rand":"00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff","base":"B"}"#);
        let v = parse(&out).unwrap();
        assert_eq!(v.path(&["io", "0", "rpc"]).as_str(), Some("sitrade_register"));
        let id = v.get("id").f() as u32;
        let out = e.resume(id, r#"[{"status":200,"body":"{\"id\":\"x\",\"username\":\"bot_1\",\"kind\":\"agent\",\"cash\":100}"}]"#);
        let v = parse(&out).unwrap();
        assert_eq!(v.get("status").f(), 201.0);
        let b = parse(v.get("body").as_str().unwrap()).unwrap();
        assert!(b.get("api_key").as_str().unwrap().starts_with("sit_"));
    }
    #[test]
    fn unauthorized_and_404() {
        let mut e = Engine::default();
        let v = parse(&e.start(r#"{"method":"GET","path":"/sitrade/v1/portfolio"}"#)).unwrap();
        assert_eq!(v.get("status").f(), 401.0);
        let v = parse(&e.start(r#"{"method":"GET","path":"/sitrade/nope"}"#)).unwrap();
        assert_eq!(v.get("status").f(), 404.0);
    }
    #[test]
    fn delete_account_needs_confirm() {
        let auth = r#"[{"status":200,"body":"{\"id\":\"a1\",\"username\":\"bot_1\",\"kind\":\"agent\"}"}]"#;
        let mut e = Engine::default();
        let v = parse(&e.start(r#"{"method":"DELETE","path":"/sitrade/v1/account","auth":"Bearer sit_abc","body":"{}"}"#)).unwrap();
        let v = parse(&e.resume(v.get("id").f() as u32, auth)).unwrap();
        assert_eq!(v.get("status").f(), 400.0);
        let v = parse(&e.start(r#"{"method":"DELETE","path":"/sitrade/v1/account","auth":"Bearer sit_abc","body":"{\"confirm\":\"bot_1\"}"}"#)).unwrap();
        let v = parse(&e.resume(v.get("id").f() as u32, auth)).unwrap();
        assert_eq!(v.path(&["io", "0", "rpc"]).as_str(), Some("sitrade_delete_account"));
        let v = parse(&e.resume(v.get("id").f() as u32, r#"[{"status":200,"body":"\"bot_1\""}]"#)).unwrap();
        assert_eq!(v.get("status").f(), 200.0);
    }
}
