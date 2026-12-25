//! JSON read with its key order kept, and written as msgpack in that order.
//!
//! The hash a signer signs covers the action's msgpack, and the bytes depend on
//! the order the action's keys were written in. `serde_json::Value` sorts keys,
//! so recorded actions are read here instead. Reading only: nothing here signs.
//!
//! Integers take the smallest msgpack form, as `msgpack.packb` does. A JSON
//! number with a fraction or an exponent is refused: no recorded action has one,
//! and guessing how it was packed would give a wrong hash with no warning.

use std::io::Write;

/// A JSON value whose objects keep the order the text had.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Json {
    /// `null`.
    Null,
    /// `true` or `false`.
    Bool(bool),
    /// A whole number that fits `u64`.
    Uint(u64),
    /// A negative whole number that fits `i64`.
    Int(i64),
    /// A string, escapes resolved.
    Str(String),
    /// An array.
    Arr(Vec<Json>),
    /// An object, keys in file order. Repeated keys are kept.
    Obj(Vec<(String, Json)>),
}

/// Why a text is not read, or not encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum OrderedError {
    /// Not valid JSON, at this byte.
    #[error("invalid json at byte {0}")]
    Syntax(usize),
    /// A number with a fraction or exponent, or past 64 bits.
    #[error("number not a 64-bit integer at byte {0}")]
    Number(usize),
    /// Nested deeper than the reader allows.
    #[error("nesting deeper than {MAX_DEPTH}")]
    Depth,
    /// More items than msgpack's 32-bit length holds.
    #[error("collection too long for msgpack")]
    TooLong,
}

const MAX_DEPTH: usize = 64;

/// Read one JSON value; only whitespace may follow it.
pub fn parse_json(text: &str) -> Result<Json, OrderedError> {
    let mut p = Parser {
        s: text.as_bytes(),
        i: 0,
    };
    let v = p.value(0)?;
    p.ws();
    if p.i != p.s.len() {
        return Err(OrderedError::Syntax(p.i));
    }
    Ok(v)
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while matches!(self.s.get(self.i), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.i += 1;
        }
    }

    fn eat(&mut self, lit: &[u8]) -> Result<(), OrderedError> {
        if self.s[self.i..].starts_with(lit) {
            self.i += lit.len();
            Ok(())
        } else {
            Err(OrderedError::Syntax(self.i))
        }
    }

    fn value(&mut self, depth: usize) -> Result<Json, OrderedError> {
        if depth > MAX_DEPTH {
            return Err(OrderedError::Depth);
        }
        self.ws();
        match self.s.get(self.i) {
            Some(b'n') => self.eat(b"null").map(|()| Json::Null),
            Some(b't') => self.eat(b"true").map(|()| Json::Bool(true)),
            Some(b'f') => self.eat(b"false").map(|()| Json::Bool(false)),
            Some(b'"') => self.string().map(Json::Str),
            Some(b'[') => {
                self.i += 1;
                let mut items = Vec::new();
                self.ws();
                if self.s.get(self.i) == Some(&b']') {
                    self.i += 1;
                    return Ok(Json::Arr(items));
                }
                loop {
                    items.push(self.value(depth + 1)?);
                    self.ws();
                    match self.s.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b']') => {
                            self.i += 1;
                            return Ok(Json::Arr(items));
                        }
                        _ => return Err(OrderedError::Syntax(self.i)),
                    }
                }
            }
            Some(b'{') => {
                self.i += 1;
                let mut items = Vec::new();
                self.ws();
                if self.s.get(self.i) == Some(&b'}') {
                    self.i += 1;
                    return Ok(Json::Obj(items));
                }
                loop {
                    self.ws();
                    let key = self.string()?;
                    self.ws();
                    self.eat(b":")?;
                    items.push((key, self.value(depth + 1)?));
                    self.ws();
                    match self.s.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {
                            self.i += 1;
                            return Ok(Json::Obj(items));
                        }
                        _ => return Err(OrderedError::Syntax(self.i)),
                    }
                }
            }
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => Err(OrderedError::Syntax(self.i)),
        }
    }

    fn number(&mut self) -> Result<Json, OrderedError> {
        let start = self.i;
        let neg = self.s[self.i] == b'-';
        if neg {
            self.i += 1;
        }
        let digits = self.i;
        while matches!(self.s.get(self.i), Some(b'0'..=b'9')) {
            self.i += 1;
        }
        if self.i == digits || (self.s[digits] == b'0' && self.i - digits > 1) {
            return Err(OrderedError::Syntax(start));
        }
        if matches!(self.s.get(self.i), Some(b'.' | b'e' | b'E')) {
            return Err(OrderedError::Number(start));
        }
        let mut n: u64 = 0;
        for d in &self.s[digits..self.i] {
            n = n
                .checked_mul(10)
                .and_then(|n| n.checked_add(u64::from(d - b'0')))
                .ok_or(OrderedError::Number(start))?;
        }
        if !neg {
            return Ok(Json::Uint(n));
        }
        // -0 is 0; i64::MIN is one more than i64::MAX.
        match i64::try_from(n) {
            Ok(n) => Ok(Json::Int(-n)),
            Err(_) if n == 1 << 63 => Ok(Json::Int(i64::MIN)),
            Err(_) => Err(OrderedError::Number(start)),
        }
    }

    fn hex4(&mut self) -> Result<u32, OrderedError> {
        let end = self.i + 4;
        let h = self
            .s
            .get(self.i..end)
            .ok_or(OrderedError::Syntax(self.i))?;
        let mut n = 0u32;
        for b in h {
            let d = char::from(*b)
                .to_digit(16)
                .ok_or(OrderedError::Syntax(self.i))?;
            n = n * 16 + d;
        }
        self.i = end;
        Ok(n)
    }

    fn string(&mut self) -> Result<String, OrderedError> {
        if self.s.get(self.i) != Some(&b'"') {
            return Err(OrderedError::Syntax(self.i));
        }
        self.i += 1;
        let mut out: Vec<u8> = Vec::new();
        loop {
            let Some(&b) = self.s.get(self.i) else {
                return Err(OrderedError::Syntax(self.i));
            };
            self.i += 1;
            match b {
                b'"' => break,
                b'\\' => {
                    let Some(&e) = self.s.get(self.i) else {
                        return Err(OrderedError::Syntax(self.i));
                    };
                    self.i += 1;
                    let c = match e {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let mut cp = self.hex4()?;
                            if (0xd800..0xdc00).contains(&cp) {
                                self.eat(b"\\u")?;
                                let lo = self.hex4()?;
                                if !(0xdc00..0xe000).contains(&lo) {
                                    return Err(OrderedError::Syntax(self.i));
                                }
                                cp = 0x10000 + ((cp - 0xd800) << 10) + (lo - 0xdc00);
                            }
                            char::from_u32(cp).ok_or(OrderedError::Syntax(self.i))?
                        }
                        _ => return Err(OrderedError::Syntax(self.i)),
                    };
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                }
                0..=0x1f => return Err(OrderedError::Syntax(self.i)),
                _ => out.push(b),
            }
        }
        String::from_utf8(out).map_err(|_| OrderedError::Syntax(self.i))
    }
}

impl Json {
    /// The value under `key` of an object (the first, when repeated).
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(items) => items.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// The text of a string.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    /// Write this value as msgpack, keys in the order held.
    pub fn write_msgpack<W: Write>(&self, w: &mut W) -> Result<(), OrderedError> {
        // Writes to a hasher or a Vec do not fail; a failed write is the
        // caller's sink, reported as the one error that fits.
        fn io<E>(_: E) -> OrderedError {
            OrderedError::TooLong
        }
        match self {
            Json::Null => rmp::encode::write_nil(w).map_err(io),
            Json::Bool(b) => rmp::encode::write_bool(w, *b).map_err(io),
            Json::Uint(n) => rmp::encode::write_uint(w, *n).map(|_| ()).map_err(io),
            Json::Int(n) => rmp::encode::write_sint(w, *n).map(|_| ()).map_err(io),
            Json::Str(s) => rmp::encode::write_str(w, s).map_err(io),
            Json::Arr(items) => {
                let n = u32::try_from(items.len()).map_err(|_| OrderedError::TooLong)?;
                rmp::encode::write_array_len(w, n).map_err(io)?;
                items.iter().try_for_each(|v| v.write_msgpack(w))
            }
            Json::Obj(items) => {
                let n = u32::try_from(items.len()).map_err(|_| OrderedError::TooLong)?;
                rmp::encode::write_map_len(w, n).map_err(io)?;
                items.iter().try_for_each(|(k, v)| {
                    rmp::encode::write_str(w, k).map_err(io)?;
                    v.write_msgpack(w)
                })
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn mp(text: &str) -> Vec<u8> {
        let mut out = Vec::new();
        parse_json(text).unwrap().write_msgpack(&mut out).unwrap();
        out
    }

    #[test]
    fn keys_keep_the_order_of_the_text() {
        assert_eq!(mp(r#"{"b":1,"a":2}"#), b"\x82\xa1b\x01\xa1a\x02");
        assert_eq!(mp(r#"{"a":2,"b":1}"#), b"\x82\xa1a\x02\xa1b\x01");
    }

    #[test]
    fn integers_take_the_smallest_form() {
        assert_eq!(mp("127"), [0x7f]);
        assert_eq!(mp("128"), [0xcc, 0x80]);
        assert_eq!(mp("65536"), [0xce, 0, 1, 0, 0]);
        assert_eq!(mp("-1"), [0xff]);
        assert_eq!(mp("-33"), [0xd0, 0xdf]);
        assert_eq!(mp("0"), [0]);
        assert_eq!(mp("-0"), [0]);
        assert_eq!(
            mp("18446744073709551615"),
            [0xcf, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]
        );
    }

    #[test]
    fn null_bool_nested_and_escapes() {
        assert_eq!(mp("[null,true,false]"), [0x93, 0xc0, 0xc3, 0xc2]);
        assert_eq!(mp(r#""a\né😀""#)[1..], *"a\n\u{e9}\u{1f600}".as_bytes());
        assert_eq!(mp(" { } "), [0x80]);
        assert_eq!(mp("[ ]"), [0x90]);
    }

    #[test]
    fn what_is_not_read_is_refused() {
        for bad in [
            "",
            "{",
            "[1,]",
            r#"{"a"}"#,
            "01",
            "-",
            "tru",
            r#""\x""#,
            "1 2",
            r#""\ud800""#,
        ] {
            assert!(parse_json(bad).is_err(), "{bad:?}");
        }
        for fl in ["1.5", "1e3", "18446744073709551616", "-9223372036854775809"] {
            assert!(
                matches!(parse_json(fl), Err(OrderedError::Number(_))),
                "{fl}"
            );
        }
        assert_eq!(parse_json("-9223372036854775808"), Ok(Json::Int(i64::MIN)));
        let deep = format!("{}{}", "[".repeat(100), "]".repeat(100));
        assert_eq!(parse_json(&deep), Err(OrderedError::Depth));
    }
}
