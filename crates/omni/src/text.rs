//! Text helpers whose exact result matters: file names, cache keys and exported values are built from them.

/// A static regular expression: `rx!(name, "pattern")` defines `fn name() -> &'static Regex`.
macro_rules! rx {
    ($name:ident, $re:expr) => {
        fn $name() -> &'static regex::Regex {
            static R: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
            R.get_or_init(|| regex::Regex::new($re).expect("valid pattern"))
        }
    };
}
pub(crate) use rx;

/// Shortest decimal form that reads back as `x`, always with a fraction or an exponent (`1.0`, `0.35`, `1e-05`).
pub fn float(x: f64) -> String {
    if !x.is_finite() {
        return if x.is_nan() {
            "nan".into()
        } else if x > 0.0 {
            "inf".into()
        } else {
            "-inf".into()
        };
    }
    let a = x.abs();
    if a != 0.0 && !(1e-4..1e16).contains(&a) {
        let s = format!("{x:e}");
        let (m, e) = s.split_once('e').unwrap_or((&s, "0"));
        let (sign, digits) = match e.strip_prefix('-') {
            Some(d) => ('-', d),
            None => ('+', e),
        };
        return format!("{m}e{sign}{digits:0>2}");
    }
    let s = x.to_string();
    if s.contains('.') {
        s
    } else {
        s + ".0"
    }
}

/// Rounded to `n` decimals, ties to even on the exact value.
pub fn round_to(x: f64, n: usize) -> f64 {
    if !x.is_finite() || x.abs() >= 1e16 {
        return x;
    }
    format!("{x:.n$}").parse().unwrap_or(x)
}

/// Six significant digits without useless zeros (`%g`): `1`, `0.35`, `1e-05`.
pub fn general(x: f64) -> String {
    if x == 0.0 || !x.is_finite() {
        return if x == 0.0 { "0".into() } else { float(x) };
    }
    let sci = format!("{x:.5e}");
    let (m, e) = sci.split_once('e').unwrap_or((&sci, "0"));
    let e: i32 = e.parse().unwrap_or(0);
    let trim = |s: &str| {
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s.to_string()
        }
    };
    if (-4..6).contains(&e) {
        trim(&format!("{x:.*}", (5 - e) as usize))
    } else {
        format!("{}e{}{:02}", trim(m), if e < 0 { '-' } else { '+' }, e.abs())
    }
}

/// `(0.1, 2.0)`: numbers rounded to 4 decimals, as the tags of coloured variants are computed from.
pub fn tuple(v: impl IntoIterator<Item = f64>) -> String {
    let v: Vec<String> = v.into_iter().map(|x| float(round_to(x, 4))).collect();
    match v.as_slice() {
        [one] => format!("({one},)"),
        _ => format!("({})", v.join(", ")),
    }
}

/// First `n` hexadecimal digits of the SHA-1 of a text.
pub fn sha1_tag(s: &str, n: usize) -> String {
    use sha1::{Digest, Sha1};
    let hex: String = Sha1::digest(s.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    hex[..n].into()
}

pub fn latin1(b: &[u8]) -> String {
    b.iter().map(|c| *c as char).collect()
}

/// ASCII, anything else replaced.
pub fn ascii(b: &[u8]) -> String {
    b.iter()
        .map(|c| if c.is_ascii() { *c as char } else { '\u{FFFD}' })
        .collect()
}

pub fn crc(name: &str) -> u32 {
    crc32fast::hash(name.as_bytes())
}

/// The key of a Glacier resource as text: 16 upper-case hexadecimal digits.
pub fn key(h: u64) -> String {
    format!("{h:016X}")
}

pub fn unkey(k: &str) -> anyhow::Result<u64> {
    u64::from_str_radix(k, 16).map_err(|_| anyhow::anyhow!("invalid key '{k}'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats_read_like_the_1x_exports() {
        for (x, s) in [
            (1.0, "1.0"),
            (0.35, "0.35"),
            (1e-5, "1e-05"),
            (0.0001, "0.0001"),
            (-2.5e-7, "-2.5e-07"),
            (1e16, "1e+16"),
            (123456789012345.0, "123456789012345.0"),
            (72057594037927936.0, "7.205759403792794e+16"),
            (-0.0, "-0.0"),
        ] {
            assert_eq!(float(x), s);
        }
    }

    #[test]
    fn tags_of_variants() {
        assert_eq!(tuple([0.25, 1.0]), "(0.25, 1.0)");
        assert_eq!(tuple([0.123456]), "(0.1235,)");
        assert_eq!(sha1_tag("abc", 6), "a9993e");
    }

    #[test]
    fn rounding_is_exact() {
        for (x, n, r) in [
            (0.03125, 4, 0.0312),
            (0.25, 1, 0.2),
            (1.00005, 4, 1.0001),
            (0.12345, 4, 0.1235),
        ] {
            assert_eq!(round_to(x, n), r);
        }
    }

    #[test]
    fn six_significant_digits() {
        let all = [1.0, 0.35, 0.1f32 as f64, 1e-5, 1234567.0, 100000.0, 0.0, -2.5];
        let want = ["1", "0.35", "0.1", "1e-05", "1.23457e+06", "100000", "0", "-2.5"];
        assert_eq!(all.map(general), want);
    }
}
