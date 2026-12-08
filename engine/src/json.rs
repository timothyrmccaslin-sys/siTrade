//! Minimal JSON parser and serializer. No dependencies.

#[derive(Clone, Debug, PartialEq, Default)]
pub enum Value {
    #[default]
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Value>),
    Obj(Vec<(String, Value)>),
}

pub static NULL: Value = Value::Null;

impl Value {
    pub fn get(&self, k: &str) -> &Value {
        if let Value::Obj(v) = self {
            for (kk, vv) in v {
                if kk == k {
                    return vv;
                }
            }
        }
        &NULL
    }
    pub fn idx(&self, i: usize) -> &Value {
        match self {
            Value::Arr(a) => a.get(i).unwrap_or(&NULL),
            _ => &NULL,
        }
    }
    pub fn path(&self, p: &[&str]) -> &Value {
        let mut v = self;
        for k in p {
            v = match k.parse::<usize>() {
                Ok(i) if matches!(v, Value::Arr(_)) => v.idx(i),
                _ => v.get(k),
            };
        }
        v
    }
    pub fn as_str(&self) -> Option<&str> {
        if let Value::Str(s) = self { Some(s) } else { None }
    }
    /// Numbers, or strings holding numbers (Postgres numerics sometimes arrive as strings).
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Num(n) => Some(*n),
            Value::Str(s) => s.trim().parse::<f64>().ok(),
            _ => None,
        }
    }
    pub fn f(&self) -> f64 {
        self.as_f64().unwrap_or(f64::NAN)
    }
    pub fn arr(&self) -> &[Value] {
        if let Value::Arr(a) = self { a } else { &[] }
    }
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }
    pub fn set(&mut self, k: &str, val: Value) {
        if let Value::Obj(v) = self {
            for (kk, vv) in v.iter_mut() {
                if kk == k {
                    *vv = val;
                    return;
                }
            }
            v.push((k.to_string(), val));
        }
    }
    pub fn to_json(&self) -> String {
        let mut s = String::new();
        write_value(self, &mut s);
        s
    }
}

pub fn obj(items: Vec<(&str, Value)>) -> Value {
    Value::Obj(items.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}
pub fn s(x: &str) -> Value {
    Value::Str(x.to_string())
}
pub fn n(x: f64) -> Value {
    if x.is_finite() { Value::Num(x) } else { Value::Null }
}
pub fn opt(x: Option<f64>) -> Value {
    match x {
        Some(v) => n(v),
        None => Value::Null,
    }
}

// ---------- serializer ----------
fn write_value(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Num(x) => write_num(*x, out),
        Value::Str(st) => write_str(st, out),
        Value::Arr(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 { out.push(','); }
                write_value(x, out);
            }
            out.push(']');
        }
        Value::Obj(o) => {
            out.push('{');
            for (i, (k, x)) in o.iter().enumerate() {
                if i > 0 { out.push(','); }
                write_str(k, out);
                out.push(':');
                write_value(x, out);
            }
            out.push('}');
        }
    }
}

/// Prints a number with up to 10 decimals, trimming trailing zeros. Enough precision
/// for money, prices and crypto quantities, without pulling in float formatting.
pub fn write_num(x: f64, out: &mut String) {
    if !x.is_finite() {
        out.push_str("null");
        return;
    }
    let neg = x < 0.0;
    let ax = if neg { -x } else { x };
    if ax >= 1e15 {
        // Out of our fixed-point range; integers this large don't occur in this app.
        push_u64(ax as u64, out);
        return;
    }
    let scale = 1e10;
    let scaled = (ax * scale + 0.5) as u64;
    let int = scaled / 10_000_000_000;
    let mut frac = scaled % 10_000_000_000;
    if neg && scaled != 0 { out.push('-'); }
    push_u64(int, out);
    if frac > 0 {
        let mut digits = [b'0'; 10];
        for i in (0..10).rev() {
            digits[i] = b'0' + (frac % 10) as u8;
            frac /= 10;
        }
        let mut end = 10;
        while end > 0 && digits[end - 1] == b'0' { end -= 1; }
        out.push('.');
        for d in &digits[..end] { out.push(*d as char); }
    }
}

pub fn push_u64(mut v: u64, out: &mut String) {
    let mut buf = [0u8; 20];
    let mut i = 20;
    if v == 0 { out.push('0'); return; }
    while v > 0 {
        i -= 1;
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    for b in &buf[i..] { out.push(*b as char); }
}

pub fn num_str(x: f64) -> String {
    let mut s = String::new();
    write_num(x, &mut s);
    s
}

fn write_str(st: &str, out: &mut String) {
    out.push('"');
    for c in st.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str("\\u00");
                let h = b"0123456789abcdef";
                out.push(h[(c as usize) >> 4] as char);
                out.push(h[(c as usize) & 15] as char);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

// ---------- parser ----------
pub fn parse(src: &str) -> Option<Value> {
    let mut p = Parser { b: src.as_bytes(), i: 0 };
    p.ws();
    let v = p.value(0)?;
    p.ws();
    if p.i == p.b.len() { Some(v) } else { None }
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Parser<'a> {
    fn ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\n' | b'\r' | b'\t') {
            self.i += 1;
        }
    }
    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }
    fn lit(&mut self, word: &str, v: Value) -> Option<Value> {
        if self.b[self.i..].starts_with(word.as_bytes()) {
            self.i += word.len();
            Some(v)
        } else {
            None
        }
    }
    fn value(&mut self, depth: u32) -> Option<Value> {
        if depth > 64 { return None; }
        match self.peek()? {
            b'n' => self.lit("null", Value::Null),
            b't' => self.lit("true", Value::Bool(true)),
            b'f' => self.lit("false", Value::Bool(false)),
            b'"' => self.string().map(Value::Str),
            b'[' => {
                self.i += 1;
                let mut a = Vec::new();
                self.ws();
                if self.peek()? == b']' { self.i += 1; return Some(Value::Arr(a)); }
                loop {
                    self.ws();
                    a.push(self.value(depth + 1)?);
                    self.ws();
                    match self.peek()? {
                        b',' => self.i += 1,
                        b']' => { self.i += 1; return Some(Value::Arr(a)); }
                        _ => return None,
                    }
                }
            }
            b'{' => {
                self.i += 1;
                let mut o = Vec::new();
                self.ws();
                if self.peek()? == b'}' { self.i += 1; return Some(Value::Obj(o)); }
                loop {
                    self.ws();
                    let k = self.string()?;
                    self.ws();
                    if self.peek()? != b':' { return None; }
                    self.i += 1;
                    self.ws();
                    let v = self.value(depth + 1)?;
                    o.push((k, v));
                    self.ws();
                    match self.peek()? {
                        b',' => self.i += 1,
                        b'}' => { self.i += 1; return Some(Value::Obj(o)); }
                        _ => return None,
                    }
                }
            }
            _ => self.number(),
        }
    }
    fn number(&mut self) -> Option<Value> {
        let start = self.i;
        while self.i < self.b.len() && matches!(self.b[self.i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
            self.i += 1;
        }
        let t = core::str::from_utf8(&self.b[start..self.i]).ok()?;
        t.parse::<f64>().ok().map(Value::Num)
    }
    fn hex4(&mut self) -> Option<u32> {
        let t = core::str::from_utf8(self.b.get(self.i..self.i + 4)?).ok()?;
        self.i += 4;
        u32::from_str_radix(t, 16).ok()
    }
    fn string(&mut self) -> Option<String> {
        if self.peek()? != b'"' { return None; }
        self.i += 1;
        let mut out = String::new();
        loop {
            let start = self.i;
            while self.i < self.b.len() && self.b[self.i] != b'"' && self.b[self.i] != b'\\' {
                self.i += 1;
            }
            out.push_str(core::str::from_utf8(&self.b[start..self.i]).ok()?);
            match self.peek()? {
                b'"' => { self.i += 1; return Some(out); }
                _ => {
                    self.i += 1;
                    let e = self.peek()?;
                    self.i += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let mut c = self.hex4()?;
                            if (0xD800..0xDC00).contains(&c) && self.b.get(self.i..self.i + 2) == Some(b"\\u") {
                                self.i += 2;
                                let lo = self.hex4()?;
                                c = 0x10000 + ((c - 0xD800) << 10) + (lo.wrapping_sub(0xDC00) & 0x3FF);
                            }
                            out.push(char::from_u32(c).unwrap_or('\u{FFFD}'));
                        }
                        _ => return None,
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip() {
        let v = parse(r#"{"a":[1,2.5,-3e2,"x\"yé"],"b":null,"c":true}"#).unwrap();
        assert_eq!(v.get("a").idx(1).f(), 2.5);
        assert_eq!(v.get("a").idx(2).f(), -300.0);
        assert_eq!(v.get("a").idx(3).as_str(), Some("x\"yé"));
        assert_eq!(v.to_json(), r#"{"a":[1,2.5,-300,"x\"yé"],"b":null,"c":true}"#);
        assert_eq!(num_str(0.1 + 0.2), "0.3");
        assert_eq!(num_str(-12.5), "-12.5");
        assert_eq!(num_str(0.00000123), "0.00000123");
    }
}
