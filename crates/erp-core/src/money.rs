//! Money is stored as a whole number of halalas (1 SAR = 100 halalas).
//! Floating point is never used for amounts.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Money(i64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoneyParseError {
    Empty,
    InvalidFormat,
    TooManyDecimals,
    OutOfRange,
}

impl fmt::Display for MoneyParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "empty amount"),
            Self::InvalidFormat => write!(f, "invalid amount format"),
            Self::TooManyDecimals => write!(f, "at most 2 decimal places are allowed"),
            Self::OutOfRange => write!(f, "amount is out of range"),
        }
    }
}

impl std::error::Error for MoneyParseError {}

impl Money {
    pub const ZERO: Money = Money(0);

    pub const fn from_halalas(halalas: i64) -> Self {
        Money(halalas)
    }

    pub const fn halalas(self) -> i64 {
        self.0
    }

    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }

    pub const fn is_positive(self) -> bool {
        self.0 > 0
    }

    pub const fn is_negative(self) -> bool {
        self.0 < 0
    }

    pub fn checked_add(self, other: Money) -> Option<Money> {
        self.0.checked_add(other.0).map(Money)
    }

    pub fn checked_sub(self, other: Money) -> Option<Money> {
        self.0.checked_sub(other.0).map(Money)
    }

    pub fn checked_neg(self) -> Option<Money> {
        self.0.checked_neg().map(Money)
    }

    /// Parses "123", "123.4", "123.45", "-1.50". Anything else is rejected.
    pub fn parse(input: &str) -> Result<Money, MoneyParseError> {
        let s = input.trim();
        if s.is_empty() {
            return Err(MoneyParseError::Empty);
        }
        let (negative, digits) = match s.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, s),
        };
        let (int_part, frac_part) = match digits.split_once('.') {
            Some((i, f)) => (i, f),
            None => (digits, ""),
        };
        if int_part.is_empty() || !int_part.bytes().all(|b| b.is_ascii_digit()) {
            return Err(MoneyParseError::InvalidFormat);
        }
        if !frac_part.bytes().all(|b| b.is_ascii_digit()) {
            return Err(MoneyParseError::InvalidFormat);
        }
        if digits.contains('.') && frac_part.is_empty() {
            return Err(MoneyParseError::InvalidFormat);
        }
        if frac_part.len() > 2 {
            return Err(MoneyParseError::TooManyDecimals);
        }
        let whole: i64 = int_part.parse().map_err(|_| MoneyParseError::OutOfRange)?;
        let frac: i64 = match frac_part.len() {
            0 => 0,
            1 => frac_part.parse::<i64>().unwrap_or(0) * 10,
            _ => frac_part.parse::<i64>().unwrap_or(0),
        };
        let total = whole
            .checked_mul(100)
            .and_then(|w| w.checked_add(frac))
            .ok_or(MoneyParseError::OutOfRange)?;
        Ok(Money(if negative { -total } else { total }))
    }
}

impl fmt::Display for Money {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let abs = self.0.unsigned_abs();
        let sign = if self.0 < 0 { "-" } else { "" };
        write!(f, "{}{}.{:02}", sign, abs / 100, abs % 100)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_formats() {
        assert_eq!(Money::parse("110").unwrap().halalas(), 11_000);
        assert_eq!(Money::parse("95.65").unwrap().halalas(), 9_565);
        assert_eq!(Money::parse("4.3").unwrap().halalas(), 430);
        assert_eq!(Money::parse("-1.50").unwrap().halalas(), -150);
        assert_eq!(Money::parse(" 0.05 ").unwrap().halalas(), 5);
    }

    #[test]
    fn rejects_bad_input() {
        assert_eq!(Money::parse(""), Err(MoneyParseError::Empty));
        assert_eq!(Money::parse("abc"), Err(MoneyParseError::InvalidFormat));
        assert_eq!(Money::parse("1."), Err(MoneyParseError::InvalidFormat));
        assert_eq!(Money::parse(".5"), Err(MoneyParseError::InvalidFormat));
        assert_eq!(Money::parse("1.234"), Err(MoneyParseError::TooManyDecimals));
        assert_eq!(
            Money::parse("99999999999999999999"),
            Err(MoneyParseError::OutOfRange)
        );
    }

    #[test]
    fn display_round_trips() {
        for text in ["0.00", "1226.09", "-0.05", "27370.97"] {
            assert_eq!(Money::parse(text).unwrap().to_string(), text);
        }
    }

    #[test]
    fn checked_arithmetic_detects_overflow() {
        let max = Money::from_halalas(i64::MAX);
        assert!(max.checked_add(Money::from_halalas(1)).is_none());
        assert_eq!(
            Money::from_halalas(5).checked_sub(Money::from_halalas(7)),
            Some(Money::from_halalas(-2))
        );
    }
}
