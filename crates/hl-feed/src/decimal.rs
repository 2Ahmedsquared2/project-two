//! Prices and sizes as integers with eight decimals. No floats anywhere.

use std::io::Write;

/// Units per whole: values are stored times `10^8` (Hyperliquid prices have
/// at most 8 decimals, sizes at most 8).
pub const SCALE: u64 = 100_000_000;

/// Most integer digits accepted, so the scaled value fits a `u64`.
const MAX_INT_DIGITS: usize = 11;

/// Parses a plain decimal string (`"100941"`, `"0.022"`, `"284.88"`) into
/// units of `10^-8`. `None` for an empty string, a sign, an exponent, more
/// than 8 decimals, more than 11 integer digits or any other byte.
#[must_use]
pub fn parse_e8(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    let (int, frac) = match b.iter().position(|&c| c == b'.') {
        Some(dot) => (b.get(..dot)?, b.get(dot + 1..)?),
        None => (b, &b[..0]),
    };
    if int.is_empty() || int.len() > MAX_INT_DIGITS || frac.len() > 8 {
        return None;
    }
    // A dot must be followed by a digit.
    if frac.is_empty() && int.len() != b.len() {
        return None;
    }
    let mut value: u64 = 0;
    for &c in int {
        if !c.is_ascii_digit() {
            return None;
        }
        value = value * 10 + u64::from(c - b'0');
    }
    let mut frac_value: u64 = 0;
    let mut unit = SCALE;
    for &c in frac {
        if !c.is_ascii_digit() {
            return None;
        }
        unit /= 10;
        frac_value += u64::from(c - b'0') * unit;
    }
    Some(value * SCALE + frac_value)
}

/// Writes units of `10^-8` as the shortest plain decimal (`"0.022"`,
/// `"100941"`).
pub fn write_e8<W: Write>(out: &mut W, units: u128) -> std::io::Result<()> {
    let scale = u128::from(SCALE);
    let (int, mut frac) = (units / scale, units % scale);
    write!(out, "{int}")?;
    if frac == 0 {
        return Ok(());
    }
    let mut width = 8usize;
    while frac % 10 == 0 {
        frac /= 10;
        width -= 1;
    }
    write!(out, ".{frac:0width$}")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn fmt(units: u128) -> String {
        let mut v = Vec::new();
        write_e8(&mut v, units).unwrap();
        String::from_utf8(v).unwrap()
    }

    #[test]
    fn parses_known_values() {
        assert_eq!(parse_e8("100941"), Some(100_941 * SCALE));
        assert_eq!(parse_e8("0.022"), Some(2_200_000));
        assert_eq!(parse_e8("284.88"), Some(28_488_000_000));
        assert_eq!(parse_e8("0.00000001"), Some(1));
        assert_eq!(parse_e8("0"), Some(0));
        assert_eq!(
            parse_e8("99999999999.99999999"),
            Some(9_999_999_999_999_999_999)
        );
    }

    #[test]
    fn rejects_what_is_not_a_plain_decimal() {
        for bad in [
            "",
            ".",
            "1.",
            ".5",
            "-1",
            "+1",
            "1e5",
            "1.000000001",
            "1,0",
            " 1",
            "1 ",
            "0x10",
            "100000000000",
            "1.2.3",
            "NaN",
        ] {
            assert_eq!(parse_e8(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn formats_the_shortest_decimal() {
        assert_eq!(fmt(0), "0");
        assert_eq!(fmt(1), "0.00000001");
        assert_eq!(fmt(2_200_000), "0.022");
        assert_eq!(fmt(u128::from(100_941 * SCALE)), "100941");
        assert_eq!(fmt(28_488_000_000), "284.88");
    }

    #[test]
    fn format_then_parse_round_trips() {
        for v in [0u64, 1, 9, 10, 123_456_789, SCALE, SCALE + 1, u64::MAX / 2] {
            assert_eq!(parse_e8(&fmt(u128::from(v))), Some(v));
        }
    }
}
