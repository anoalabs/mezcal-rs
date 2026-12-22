//! Query-string parameters, read the way the canonical routes read them.
//!
//! Those routes coerce with `parseInt(String(v))` in some places and
//! `Number(v)` in others; a repeated key arrives as an array, which stringifies
//! to its elements joined by commas.

pub struct Query(Vec<(String, String)>);

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' => {
                let hex = |c: u8| (c as char).to_digit(16);
                match (
                    bytes.get(i + 1).copied().and_then(hex),
                    bytes.get(i + 2).copied().and_then(hex),
                ) {
                    (Some(hi), Some(lo)) => {
                        out.push((hi * 16 + lo) as u8);
                        i += 2;
                    }
                    _ => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl Query {
    pub fn parse(raw: Option<&str>) -> Self {
        let pairs = raw
            .unwrap_or("")
            .split('&')
            .filter(|p| !p.is_empty())
            .map(|p| {
                let (k, v) = p.split_once('=').unwrap_or((p, ""));
                (percent_decode(k), percent_decode(v))
            })
            .collect();
        Query(pairs)
    }

    fn values(&self, name: &str) -> Vec<&str> {
        self.0.iter().filter(|(k, _)| k == name).map(|(_, v)| v.as_str()).collect()
    }

    /// `String(req.query[name])`, `None` when the parameter is absent.
    pub fn string(&self, name: &str) -> Option<String> {
        let values = self.values(name);
        (!values.is_empty()).then(|| values.join(","))
    }

    /// `parseInt(String(req.query[name]), radix)`; `None` for NaN.
    pub fn parse_int(&self, name: &str, radix: Option<u32>) -> Option<f64> {
        crate::js::parse_int(&self.string(name)?, radix)
    }

    /// `Number(req.query[name])`; `None` when absent. An array of more than
    /// one value is NaN, as in JS.
    pub fn number(&self, name: &str) -> Option<f64> {
        let values = self.values(name);
        match values.len() {
            0 => None,
            1 => Some(crate::js::number(values[0])),
            _ => Some(f64::NAN),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coercions() {
        let q = Query::parse(Some("page=2&limit=12abc&q=ta%20co&x=1&x=2&h=0x10"));
        assert_eq!(q.parse_int("page", Some(10)), Some(2.0));
        assert_eq!(q.parse_int("limit", Some(10)), Some(12.0));
        assert_eq!(q.parse_int("h", None), Some(16.0));
        assert_eq!(q.parse_int("h", Some(10)), Some(0.0));
        assert_eq!(q.parse_int("missing", Some(10)), None);
        assert_eq!(q.string("q").as_deref(), Some("ta co"));
        assert_eq!(q.parse_int("x", Some(10)), Some(1.0));
        assert!(q.number("x").unwrap().is_nan());
        assert_eq!(q.number("page"), Some(2.0));
    }
}
