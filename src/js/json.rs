//! `JSON.parse` as ECMA-262 defines it, not as serde_json does.
//!
//! The canonical indexer decides whether a transaction is a mezcalstone, a
//! cenotaph, or nothing at all from what `JSON.parse` makes of the OP_RETURN
//! payload, so the grammar has to match exactly: lone surrogate escapes are
//! legal, numbers overflow to Infinity instead of failing, duplicate keys keep
//! the last value, and nesting depth is unbounded.
//!
//! The parser is iterative, so a 100 kB payload of `[[[[...` cannot overflow
//! the stack. Containers nested deeper than the schema can ever look are
//! validated but not built (`Value::Opaque`).

/// The mezcalstone schema inspects at most six levels; anything below this is
/// syntax-checked only.
const MAX_BUILD_DEPTH: usize = 12;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Value>),
    Obj(Vec<(String, Value)>),
    /// A syntactically valid array or object too deep to matter.
    Opaque,
}

impl Value {
    /// Own-property lookup on an object (`None` for a missing key).
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Obj(items) => items.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

enum Frame {
    Arr(Vec<Value>),
    Obj(Vec<(String, Value)>, String),
    OpaqueArr,
    OpaqueObj,
}

struct Parser<'a> {
    b: &'a [u8],
    s: &'a str,
    i: usize,
}

impl<'a> Parser<'a> {
    #[inline]
    fn skip_ws(&mut self) {
        while let Some(c) = self.b.get(self.i) {
            if matches!(c, b' ' | b'\t' | b'\n' | b'\r') {
                self.i += 1;
            } else {
                break;
            }
        }
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    fn expect(&mut self, c: u8) -> Option<()> {
        if self.peek()? == c {
            self.i += 1;
            Some(())
        } else {
            None
        }
    }

    fn literal(&mut self, word: &str) -> Option<()> {
        if self.b[self.i..].starts_with(word.as_bytes()) {
            self.i += word.len();
            Some(())
        } else {
            None
        }
    }

    fn hex4(&mut self) -> Option<u32> {
        let chunk = self.b.get(self.i..self.i + 4)?;
        let mut v = 0u32;
        for c in chunk {
            v = v * 16 + (*c as char).to_digit(16)?;
        }
        self.i += 4;
        Some(v)
    }

    /// Parses a string whose opening quote is at `self.i`.
    fn string(&mut self) -> Option<String> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let start = self.i;
            // Copy the run of ordinary characters in one go.
            while let Some(c) = self.b.get(self.i) {
                if *c == b'"' || *c == b'\\' || *c < 0x20 {
                    break;
                }
                self.i += 1;
            }
            out.push_str(&self.s[start..self.i]);
            match self.peek()? {
                b'"' => {
                    self.i += 1;
                    return Some(out);
                }
                b'\\' => {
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
                            let hi = self.hex4()?;
                            if (0xd800..0xdc00).contains(&hi) {
                                // A high surrogate pairs only with an escaped low one.
                                let save = self.i;
                                let mut paired = None;
                                if self.b.get(self.i) == Some(&b'\\')
                                    && self.b.get(self.i + 1) == Some(&b'u')
                                {
                                    self.i += 2;
                                    if let Some(lo) = self.hex4() {
                                        if (0xdc00..0xe000).contains(&lo) {
                                            paired = char::from_u32(
                                                0x10000 + ((hi - 0xd800) << 10) + (lo - 0xdc00),
                                            );
                                        }
                                    }
                                }
                                match paired {
                                    Some(c) => out.push(c),
                                    None => {
                                        // Lone surrogate: one UTF-16 unit, one code point.
                                        self.i = save;
                                        out.push('\u{fffd}');
                                    }
                                }
                            } else if (0xdc00..0xe000).contains(&hi) {
                                out.push('\u{fffd}');
                            } else {
                                out.push(char::from_u32(hi)?);
                            }
                        }
                        _ => return None,
                    }
                }
                _ => return None, // raw control character
            }
        }
    }

    fn number(&mut self) -> Option<f64> {
        let start = self.i;
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        match self.peek()? {
            b'0' => self.i += 1,
            b'1'..=b'9' => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.i += 1;
                }
            }
            _ => return None,
        }
        if self.peek() == Some(b'.') {
            self.i += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return None;
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.i += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return None;
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.i += 1;
            }
        }
        // Rust's parser is correctly rounded and saturates to infinity, as JS does.
        self.s[start..self.i].parse::<f64>().ok()
    }
}

fn insert(items: &mut Vec<(String, Value)>, key: String, value: Value) {
    // Duplicate keys: the last value wins, in the first key's position.
    if let Some(slot) = items.iter_mut().find(|(k, _)| *k == key) {
        slot.1 = value;
    } else {
        items.push((key, value));
    }
}

/// `JSON.parse(text)`; `None` where JS would throw a SyntaxError.
pub fn parse(text: &str) -> Option<Value> {
    let mut p = Parser { b: text.as_bytes(), s: text, i: 0 };
    let mut stack: Vec<Frame> = Vec::new();

    'value: loop {
        p.skip_ws();
        let deep = stack.len() >= MAX_BUILD_DEPTH;
        let mut v = match p.peek()? {
            b'[' => {
                p.i += 1;
                p.skip_ws();
                if p.peek() == Some(b']') {
                    p.i += 1;
                    if deep {
                        Value::Opaque
                    } else {
                        Value::Arr(Vec::new())
                    }
                } else {
                    stack.push(if deep { Frame::OpaqueArr } else { Frame::Arr(Vec::new()) });
                    continue 'value;
                }
            }
            b'{' => {
                p.i += 1;
                p.skip_ws();
                if p.peek() == Some(b'}') {
                    p.i += 1;
                    if deep {
                        Value::Opaque
                    } else {
                        Value::Obj(Vec::new())
                    }
                } else {
                    let key = p.string()?;
                    p.skip_ws();
                    p.expect(b':')?;
                    stack.push(if deep { Frame::OpaqueObj } else { Frame::Obj(Vec::new(), key) });
                    continue 'value;
                }
            }
            b'"' => Value::Str(p.string()?),
            b't' => {
                p.literal("true")?;
                Value::Bool(true)
            }
            b'f' => {
                p.literal("false")?;
                Value::Bool(false)
            }
            b'n' => {
                p.literal("null")?;
                Value::Null
            }
            b'-' | b'0'..=b'9' => Value::Num(p.number()?),
            _ => return None,
        };

        // Attach the finished value to its parent, closing containers as they end.
        loop {
            let Some(frame) = stack.last_mut() else {
                p.skip_ws();
                return if p.i == p.b.len() { Some(v) } else { None };
            };
            let is_array = match frame {
                Frame::Arr(items) => {
                    items.push(v);
                    true
                }
                Frame::Obj(items, key) => {
                    insert(items, std::mem::take(key), v);
                    false
                }
                Frame::OpaqueArr => true,
                Frame::OpaqueObj => false,
            };
            p.skip_ws();
            match (is_array, p.peek()?) {
                (true, b',') => {
                    p.i += 1;
                    continue 'value;
                }
                (false, b',') => {
                    p.i += 1;
                    p.skip_ws();
                    let key = p.string()?;
                    p.skip_ws();
                    p.expect(b':')?;
                    if let Some(Frame::Obj(_, slot)) = stack.last_mut() {
                        *slot = key;
                    }
                    continue 'value;
                }
                (true, b']') | (false, b'}') => {
                    p.i += 1;
                    v = match stack.pop().unwrap() {
                        Frame::Arr(items) => Value::Arr(items),
                        Frame::Obj(items, _) => Value::Obj(items),
                        Frame::OpaqueArr | Frame::OpaqueObj => Value::Opaque,
                    };
                }
                _ => return None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalars_and_whitespace() {
        assert_eq!(parse(" 12 "), Some(Value::Num(12.0)));
        assert_eq!(parse("-0"), Some(Value::Num(-0.0)));
        assert_eq!(parse("1e999"), Some(Value::Num(f64::INFINITY)));
        assert_eq!(parse("null"), Some(Value::Null));
        assert_eq!(parse("\"a\\u0041\""), Some(Value::Str("aA".into())));
        for bad in ["", "01", "1.", ".5", "+1", "tru", "1 2", "\u{feff}1", "'a'", "\"\t\"", "[1,]"]
        {
            assert_eq!(parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn surrogates() {
        assert_eq!(parse(r#""\ud83c\udf2e""#), Some(Value::Str("🌮".into())));
        assert_eq!(parse(r#""\ud83c""#), Some(Value::Str("\u{fffd}".into())));
        assert_eq!(parse(r#""\ud83cx""#), Some(Value::Str("\u{fffd}x".into())));
        assert_eq!(parse(r#""\udf2e\ud83c""#), Some(Value::Str("\u{fffd}\u{fffd}".into())));
    }

    #[test]
    fn containers() {
        let v = parse(r#"{"a":1,"b":[true,{"c":null}],"a":2}"#).unwrap();
        assert_eq!(v.get("a"), Some(&Value::Num(2.0)));
        assert!(matches!(v.get("b"), Some(Value::Arr(items)) if items.len() == 2));
        assert_eq!(parse("{}"), Some(Value::Obj(vec![])));
        assert_eq!(parse("[ ]"), Some(Value::Arr(vec![])));
        assert_eq!(parse("{\"a\"}"), None);
        assert_eq!(parse("[1}"), None);
    }

    #[test]
    fn deep_nesting_does_not_overflow() {
        let n = 200_000;
        let text = format!("{}{}", "[".repeat(n), "]".repeat(n));
        assert!(parse(&text).is_some());
        assert!(parse(&"[".repeat(n)).is_none());
    }
}
