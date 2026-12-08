//! Symbols, quote parsing, fee schedule and order pricing.
use crate::json::{n, obj, opt, s, Value};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Class { Stock, Crypto }
impl Class {
    pub fn name(self) -> &'static str { match self { Class::Stock => "stock", Class::Crypto => "crypto" } }
}

// ---------- Fee schedule: real US retail costs (Dec 2026) ----------
pub const STOCK_COMMISSION: f64 = 0.0;
pub const SEC_FEE_PER_MILLION: f64 = 20.60; // SEC Section 31, effective 2026-04-04
pub const FINRA_TAF_PER_SHARE: f64 = 0.000195; // FINRA TAF, 2026
pub const FINRA_TAF_MAX: f64 = 9.79;
pub const STOCK_HALF_SPREAD_BPS: f64 = 1.0; // feed has no NBBO; simulate ask/bid around last
pub const CRYPTO_TAKER_FEE: f64 = 0.006; // Coinbase Advanced, $0-10K tier, taker
pub const MIN_ORDER_USD: f64 = 1.0;

pub fn fee_schedule() -> Value {
    obj(vec![
        ("stock", obj(vec![
            ("commission", n(STOCK_COMMISSION)),
            ("sec_fee_per_million", n(SEC_FEE_PER_MILLION)),
            ("finra_taf_per_share", n(FINRA_TAF_PER_SHARE)),
            ("finra_taf_max", n(FINRA_TAF_MAX)),
            ("half_spread_bps", n(STOCK_HALF_SPREAD_BPS)),
            ("min_order_usd", n(MIN_ORDER_USD)),
        ])),
        ("crypto", obj(vec![
            ("taker_fee_rate", n(CRYPTO_TAKER_FEE)),
            ("min_order_usd", n(MIN_ORDER_USD)),
        ])),
    ])
}

pub fn r2(x: f64) -> f64 { round(x * 100.0 + if x >= 0.0 { 1e-9 } else { -1e-9 }) / 100.0 }
pub fn ceil2(x: f64) -> f64 { ceil(x * 100.0 - 1e-7) / 100.0 }
pub fn trunc_dp(x: f64, dp: i32) -> f64 { let m = pow10(dp); floor(x * m + 1e-9) / m }
fn pow10(dp: i32) -> f64 { let mut m = 1.0; for _ in 0..dp { m *= 10.0; } m }
// f64 rounding helpers without libm (wasm32 has native instructions; core lacks the methods)
pub fn floor(x: f64) -> f64 { let t = x as i64 as f64; if t > x { t - 1.0 } else { t } }
pub fn ceil(x: f64) -> f64 { let t = x as i64 as f64; if t < x { t + 1.0 } else { t } }
pub fn round(x: f64) -> f64 { if x >= 0.0 { floor(x + 0.5) } else { ceil(x - 0.5) } }

/// "aapl" -> AAPL (stock), "btc/usd" -> BTC-USD (crypto), "brk.b" -> BRK-B.
pub fn normalize(raw: &str) -> Option<(String, Class)> {
    let up: String = raw.trim().to_ascii_uppercase().replace('/', "-");
    if let Some(base) = up.strip_suffix("-USD") {
        if !base.is_empty() && base.len() <= 10 && base.bytes().all(|c| c.is_ascii_alphanumeric()) {
            return Some((up, Class::Crypto));
        }
        return None;
    }
    let t = up.replace('.', "-");
    let mut parts = t.split('-');
    let a = parts.next()?;
    let b = parts.next();
    if parts.next().is_some() { return None; }
    let ok_a = !a.is_empty() && a.len() <= 5 && a.bytes().all(|c| c.is_ascii_uppercase());
    let ok_b = b.map_or(true, |b| !b.is_empty() && b.len() <= 2 && b.bytes().all(|c| c.is_ascii_uppercase()));
    if ok_a && ok_b { Some((t, Class::Stock)) } else { None }
}

#[derive(Clone, Debug)]
pub struct Quote {
    pub symbol: String,
    pub class: Class,
    pub name: Option<String>,
    pub price: f64,
    pub bid: f64,
    pub ask: f64,
    pub prev_close: Option<f64>,
    pub time: String,
    pub market_open: bool,
    pub next_open: Option<String>,
    pub source: &'static str,
}
impl Quote {
    pub fn change_pct(&self) -> Option<f64> {
        self.prev_close.filter(|p| *p > 0.0).map(|p| r2((self.price - p) / p * 100.0))
    }
    pub fn to_value(&self) -> Value {
        obj(vec![
            ("symbol", s(&self.symbol)),
            ("asset_class", s(self.class.name())),
            ("name", self.name.as_deref().map(s).unwrap_or(Value::Null)),
            ("price", n(self.price)),
            ("bid", n(self.bid)),
            ("ask", n(self.ask)),
            ("prev_close", opt(self.prev_close)),
            ("change_pct", opt(self.change_pct())),
            ("time", s(&self.time)),
            ("market_open", Value::Bool(self.market_open)),
            ("next_open", self.next_open.as_deref().map(s).unwrap_or(Value::Null)),
            ("source", s(self.source)),
        ])
    }
}

pub fn coinbase_ticker_url(sym: &str) -> String { format_url("https://api.exchange.coinbase.com/products/", sym, "/ticker") }
pub fn coinbase_stats_url(sym: &str) -> String { format_url("https://api.exchange.coinbase.com/products/", sym, "/stats") }
pub fn yahoo_url(sym: &str, interval: &str, range: &str) -> String {
    let mut u = format_url("https://query1.finance.yahoo.com/v8/finance/chart/", sym, "?interval=");
    u.push_str(interval);
    u.push_str("&range=");
    u.push_str(range);
    u.push_str("&includePrePost=false");
    u
}
fn format_url(a: &str, b: &str, c: &str) -> String { let mut u = String::from(a); u.push_str(b); u.push_str(c); u }

pub enum QErr { NotFound(String), Unsupported(String), Feed(u16) }

pub fn parse_crypto(sym: &str, t_status: u16, ticker: &Value, stats: &Value) -> Result<Quote, QErr> {
    if t_status == 404 || t_status == 400 { return Err(QErr::NotFound(sym.to_string())); }
    if t_status != 200 { return Err(QErr::Feed(t_status)); }
    let price = ticker.get("price").f();
    if !(price > 0.0) { return Err(QErr::Feed(502)); }
    let open = stats.get("open").as_f64().filter(|x| *x > 0.0);
    Ok(Quote {
        symbol: sym.to_string(), class: Class::Crypto, name: None, price,
        bid: ticker.get("bid").f(), ask: ticker.get("ask").f(), prev_close: open,
        time: ticker.get("time").as_str().unwrap_or("").to_string(),
        market_open: true, next_open: None, source: "coinbase",
    })
}

pub fn parse_stock(sym: &str, status: u16, body: &Value, now_s: f64) -> Result<Quote, QErr> {
    if status == 404 { return Err(QErr::NotFound(sym.to_string())); }
    if status != 200 { return Err(QErr::Feed(status)); }
    let m = body.path(&["chart", "result", "0", "meta"]);
    let price = m.get("regularMarketPrice").f();
    if m.is_null() || !(price > 0.0) { return Err(QErr::NotFound(sym.to_string())); }
    let it = m.get("instrumentType").as_str().unwrap_or("");
    if it != "EQUITY" && it != "ETF" {
        return Err(QErr::Unsupported(format_url(sym, " is not a stock or ETF (", &(it.to_string() + ")"))));
    }
    if m.get("currency").as_str() != Some("USD") {
        return Err(QErr::Unsupported(format_url(sym, " is not USD-listed", "")));
    }
    let prev = m.get("chartPreviousClose").as_f64().or(m.get("previousClose").as_f64()).filter(|x| *x > 0.0);
    let reg = m.path(&["currentTradingPeriod", "regular"]);
    let (start, end) = (reg.get("start").f(), reg.get("end").f());
    let open = start.is_finite() && end.is_finite() && now_s >= start && now_s < end;
    let half = (price * STOCK_HALF_SPREAD_BPS / 10_000.0).max(0.01);
    let mt = m.get("regularMarketTime").as_f64().unwrap_or(now_s);
    let name = m.get("longName").as_str().or(m.get("shortName").as_str()).map(|x| x.to_string());
    Ok(Quote {
        symbol: sym.to_string(), class: Class::Stock, name, price,
        bid: r2(price - half), ask: r2(price + half), prev_close: prev,
        time: iso(mt), market_open: open,
        next_open: if !open && start.is_finite() && now_s < start { Some(iso(start)) } else { None },
        source: "yahoo",
    })
}

/// Candles as [{t,o,h,l,c}] from either feed.
pub fn parse_candles(class: Class, body: &Value) -> Value {
    let mut out = Vec::new();
    match class {
        Class::Crypto => {
            // Coinbase: [[time, low, high, open, close, volume], ...] newest first
            for row in body.arr().iter().rev() {
                out.push(obj(vec![("t", n(row.idx(0).f())), ("o", n(row.idx(3).f())), ("h", n(row.idx(2).f())), ("l", n(row.idx(1).f())), ("c", n(row.idx(4).f()))]));
            }
        }
        Class::Stock => {
            let r = body.path(&["chart", "result", "0"]);
            let q = r.path(&["indicators", "quote", "0"]);
            for (i, t) in r.get("timestamp").arr().iter().enumerate() {
                let c = q.get("close").idx(i);
                if c.is_null() { continue; }
                out.push(obj(vec![("t", n(t.f())), ("o", n(q.get("open").idx(i).f())), ("h", n(q.get("high").idx(i).f())), ("l", n(q.get("low").idx(i).f())), ("c", n(c.f()))]));
            }
        }
    }
    Value::Arr(out)
}

// ---------- Order pricing ----------
#[derive(Debug, Clone)]
pub struct Fill {
    pub qty: f64,
    pub price: f64,
    pub gross: f64,
    pub commission: f64,
    pub sec: f64,
    pub taf: f64,
    pub exchange: f64,
    pub fee_total: f64,
    pub net_cash: f64,
}

pub fn qty_dp(c: Class) -> i32 { if c == Class::Crypto { 8 } else { 6 } }

/// Prices a market order against a quote. Exactly one of qty / notional.
/// Buy notional is the total cash out including fees.
pub fn price_order(q: &Quote, buy: bool, qty_in: Option<f64>, notional: Option<f64>) -> Result<Fill, (&'static str, String)> {
    let px = if buy { q.ask } else { q.bid };
    if !(px > 0.0) { return Err(("quote_unavailable", "No executable price right now.".into())); }
    let dp = qty_dp(q.class);
    let rate = if q.class == Class::Crypto { CRYPTO_TAKER_FEE } else { 0.0 };
    let qty = match (qty_in, notional) {
        (Some(x), _) => trunc_dp(x, dp),
        (None, Some(usd)) => if buy { trunc_dp(usd / (px * (1.0 + rate)), dp) } else { trunc_dp(usd / px, dp) },
        _ => 0.0,
    };
    if !(qty > 0.0) { return Err(("qty_too_small", "Order size rounds to zero.".into())); }
    let gross = r2(qty * px);
    if gross < MIN_ORDER_USD {
        let mut m = String::from("Minimum order is $1.00. This order is $");
        m.push_str(&money(gross));
        m.push('.');
        return Err(("below_minimum", m));
    }
    let (mut sec, mut taf, mut exch) = (0.0, 0.0, 0.0);
    match q.class {
        Class::Stock => if !buy {
            sec = ceil2(gross * SEC_FEE_PER_MILLION / 1e6).max(0.01);
            taf = ceil2(qty * FINRA_TAF_PER_SHARE).max(0.01).min(FINRA_TAF_MAX);
        },
        Class::Crypto => exch = r2(gross * CRYPTO_TAKER_FEE).max(0.01),
    }
    let fee_total = r2(STOCK_COMMISSION + sec + taf + exch);
    let net_cash = if buy { -r2(gross + fee_total) } else { r2(gross - fee_total) };
    Ok(Fill { qty, price: px, gross, commission: 0.0, sec, taf, exchange: exch, fee_total, net_cash })
}

pub fn money(x: f64) -> String {
    let c = round(x * 100.0) as i64;
    let mut out = String::new();
    if c < 0 { out.push('-'); }
    let c = c.unsigned_abs();
    crate::json::push_u64(c / 100, &mut out);
    out.push('.');
    let f = c % 100;
    out.push((b'0' + (f / 10) as u8) as char);
    out.push((b'0' + (f % 10) as u8) as char);
    out
}

/// Unix seconds -> "YYYY-MM-DDTHH:MM:SSZ" (Howard Hinnant's civil_from_days).
pub fn iso(secs: f64) -> String {
    let t = floor(secs) as i64;
    let days = t.div_euclid(86_400);
    let sod = t.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 { y += 1; }
    let mut o = String::new();
    let p = |o: &mut String, v: i64, w: usize| {
        let mut t = String::new();
        crate::json::push_u64(v as u64, &mut t);
        for _ in t.len()..w { o.push('0'); }
        o.push_str(&t);
    };
    p(&mut o, y, 4); o.push('-'); p(&mut o, m, 2); o.push('-'); p(&mut o, d, 2); o.push('T');
    p(&mut o, sod / 3600, 2); o.push(':'); p(&mut o, sod % 3600 / 60, 2); o.push(':'); p(&mut o, sod % 60, 2); o.push('Z');
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    fn q(class: Class, bid: f64, ask: f64) -> Quote {
        Quote { symbol: "X".into(), class, name: None, price: (bid + ask) / 2.0, bid, ask, prev_close: None, time: String::new(), market_open: true, next_open: None, source: "t" }
    }
    #[test]
    fn symbols() {
        assert_eq!(normalize("aapl").unwrap(), ("AAPL".into(), Class::Stock));
        assert_eq!(normalize("btc/usd").unwrap(), ("BTC-USD".into(), Class::Crypto));
        assert_eq!(normalize("BRK.B").unwrap(), ("BRK-B".into(), Class::Stock));
        assert!(normalize("TOOLONGX").is_none());
        assert!(normalize("../x").is_none());
    }
    #[test]
    fn stock_fees() {
        // Buy: no fees
        let f = price_order(&q(Class::Stock, 199.98, 200.02), true, None, Some(50.0)).unwrap();
        assert_eq!(f.fee_total, 0.0);
        assert_eq!(f.qty, 0.249975);
        // Sell 0.25 sh at 199.98: gross 50.00 -> SEC ceil(0.00103)=0.01, TAF ceil(0.0000487)=0.01
        let f = price_order(&q(Class::Stock, 199.98, 200.02), false, Some(0.25), None).unwrap();
        assert_eq!(f.gross, 50.0);
        assert_eq!((f.sec, f.taf, f.fee_total, f.net_cash), (0.01, 0.01, 0.02, 49.98));
        // Big sell: 100k shares at $100 -> SEC 206.00, TAF capped 9.79
        let f = price_order(&q(Class::Stock, 100.0, 100.02), false, Some(100_000.0), None).unwrap();
        assert_eq!((f.sec, f.taf), (206.0, 9.79));
    }
    #[test]
    fn crypto_fees() {
        let f = price_order(&q(Class::Crypto, 99_990.0, 100_000.0), true, None, Some(50.0)).unwrap();
        assert!(f.gross + f.fee_total <= 50.0 + 1e-9);
        assert_eq!(f.exchange, r2(f.gross * 0.006));
        assert!(price_order(&q(Class::Crypto, 1.0, 1.0), true, Some(0.5), None).is_err());
    }
    #[test]
    fn time() {
        assert_eq!(iso(0.0), "1970-01-01T00:00:00Z");
        assert_eq!(iso(1_796_688_000.0), "2026-12-08T00:00:00Z");
        assert_eq!(money(12.5), "12.50");
    }
}
