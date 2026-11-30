//! Money formatting.

/// Format an amount in halalas as `1,234.56` (`-` prefix when negative).
pub fn format_money(halalas: i64) -> String {
    // `unsigned_abs` is defined for `i64::MIN`, so there is no overflow.
    let abs = halalas.unsigned_abs();
    let whole = (abs / 100).to_string();
    let frac = abs % 100;

    let mut out = String::with_capacity(whole.len() + whole.len() / 3 + 4);
    if halalas < 0 {
        out.push('-');
    }
    let first_group = match whole.len() % 3 {
        0 => 3,
        n => n,
    };
    for (i, ch) in whole.chars().enumerate() {
        if i >= first_group && (i - first_group) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.push('.');
    out.push_str(&format!("{frac:02}"));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_small_amounts() {
        assert_eq!(format_money(0), "0.00");
        assert_eq!(format_money(5), "0.05");
        assert_eq!(format_money(100), "1.00");
    }

    #[test]
    fn groups_thousands() {
        assert_eq!(format_money(123_456), "1,234.56");
        assert_eq!(format_money(100_000_000), "1,000,000.00");
    }

    #[test]
    fn formats_negatives() {
        assert_eq!(format_money(-1), "-0.01");
        assert_eq!(format_money(-123_456), "-1,234.56");
    }

    #[test]
    fn handles_i64_extremes_without_overflow() {
        assert_eq!(format_money(i64::MAX), "92,233,720,368,547,758.07");
        assert_eq!(format_money(i64::MIN), "-92,233,720,368,547,758.08");
    }
}
