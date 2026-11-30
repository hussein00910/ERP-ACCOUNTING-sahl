//! Journal entries and their validation rules.

use crate::account::Chart;
use crate::money::Money;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EntryId(pub u64);

/// Identifies a branch. Every journal entry belongs to exactly one branch;
/// a business with a single branch simply uses one id everywhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BranchId(pub u64);

/// A calendar date (Gregorian), validated on construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date {
    year: i32,
    month: u8,
    day: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidDate;

impl fmt::Display for InvalidDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid date")
    }
}

impl std::error::Error for InvalidDate {}

fn is_leap(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i32, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(year) => 29,
        _ => 28,
    }
}

impl Date {
    pub fn new(year: i32, month: u8, day: u8) -> Result<Date, InvalidDate> {
        if !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
            return Err(InvalidDate);
        }
        Ok(Date { year, month, day })
    }

    pub fn year(self) -> i32 {
        self.year
    }

    pub fn month(self) -> u8 {
        self.month
    }

    pub fn day(self) -> u8 {
        self.day
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalLine {
    pub account: String,
    pub debit: Money,
    pub credit: Money,
    pub memo: Option<String>,
}

impl JournalLine {
    pub fn debit(account: impl Into<String>, amount: Money) -> Self {
        Self {
            account: account.into(),
            debit: amount,
            credit: Money::ZERO,
            memo: None,
        }
    }

    pub fn credit(account: impl Into<String>, amount: Money) -> Self {
        Self {
            account: account.into(),
            debit: Money::ZERO,
            credit: amount,
            memo: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalEntry {
    pub date: Date,
    pub branch: BranchId,
    pub memo: String,
    pub lines: Vec<JournalLine>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JournalError {
    TooFewLines,
    /// A line must carry exactly one positive amount, on either debit or credit.
    InvalidLine {
        index: usize,
    },
    UnknownAccount(String),
    NotPostable(String),
    Unbalanced {
        debit: Money,
        credit: Money,
    },
    Overflow,
    UnknownEntry(EntryId),
    AlreadyReversed(EntryId),
    CannotReverseReversal(EntryId),
}

impl fmt::Display for JournalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooFewLines => write!(f, "a journal entry needs at least two lines"),
            Self::InvalidLine { index } => write!(
                f,
                "line {} must have exactly one positive amount (debit or credit)",
                index + 1
            ),
            Self::UnknownAccount(c) => write!(f, "account {c} does not exist"),
            Self::NotPostable(c) => {
                write!(f, "account {c} is a group account and cannot be posted to")
            }
            Self::Unbalanced { debit, credit } => {
                write!(f, "entry is not balanced: debit {debit}, credit {credit}")
            }
            Self::Overflow => write!(f, "amount overflow"),
            Self::UnknownEntry(id) => write!(f, "entry {} does not exist", id.0),
            Self::AlreadyReversed(id) => write!(f, "entry {} was already reversed", id.0),
            Self::CannotReverseReversal(id) => {
                write!(
                    f,
                    "entry {} is itself a reversal and cannot be reversed",
                    id.0
                )
            }
        }
    }
}

impl std::error::Error for JournalError {}

impl JournalEntry {
    /// Checks every rule an entry must satisfy before it can be posted.
    pub fn validate(&self, chart: &Chart) -> Result<(), JournalError> {
        if self.lines.len() < 2 {
            return Err(JournalError::TooFewLines);
        }
        let mut total_debit = Money::ZERO;
        let mut total_credit = Money::ZERO;
        for (index, line) in self.lines.iter().enumerate() {
            let one_side = line.debit.is_positive() != line.credit.is_positive();
            let non_negative = !line.debit.is_negative() && !line.credit.is_negative();
            if !one_side || !non_negative {
                return Err(JournalError::InvalidLine { index });
            }
            let account = chart
                .get(&line.account)
                .ok_or_else(|| JournalError::UnknownAccount(line.account.clone()))?;
            if !account.postable {
                return Err(JournalError::NotPostable(line.account.clone()));
            }
            total_debit = total_debit
                .checked_add(line.debit)
                .ok_or(JournalError::Overflow)?;
            total_credit = total_credit
                .checked_add(line.credit)
                .ok_or(JournalError::Overflow)?;
        }
        if total_debit != total_credit {
            return Err(JournalError::Unbalanced {
                debit: total_debit,
                credit: total_credit,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_dates() {
        assert!(Date::new(2026, 11, 30).is_ok());
        assert!(Date::new(2024, 2, 29).is_ok());
        assert!(Date::new(2026, 2, 29).is_err());
        assert!(Date::new(2100, 2, 29).is_err());
        assert!(Date::new(2000, 2, 29).is_ok());
        assert!(Date::new(2026, 13, 1).is_err());
        assert!(Date::new(2026, 4, 31).is_err());
        assert!(Date::new(2026, 1, 0).is_err());
    }

    #[test]
    fn dates_order_and_print() {
        let a = Date::new(2026, 11, 30).unwrap();
        let b = Date::new(2026, 12, 1).unwrap();
        assert!(a < b);
        assert_eq!(a.to_string(), "2026-11-30");
    }
}
