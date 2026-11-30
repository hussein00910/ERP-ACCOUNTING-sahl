//! Chart of accounts.

use std::collections::BTreeMap;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AccountKind {
    Asset,
    Liability,
    Equity,
    Revenue,
    Expense,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Side {
    Debit,
    Credit,
}

impl AccountKind {
    /// The side on which an account of this kind normally carries its balance.
    pub fn normal_side(self) -> Side {
        match self {
            AccountKind::Asset | AccountKind::Expense => Side::Debit,
            AccountKind::Liability | AccountKind::Equity | AccountKind::Revenue => Side::Credit,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub code: String,
    pub name_ar: String,
    pub kind: AccountKind,
    /// Code of the parent (group) account, if any.
    pub parent: Option<String>,
    /// Only postable (leaf) accounts can appear in journal entries.
    pub postable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChartError {
    EmptyCode,
    DuplicateCode(String),
    ParentNotFound(String),
    ParentIsPostable(String),
    KindMismatch { code: String, parent: String },
}

impl fmt::Display for ChartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyCode => write!(f, "account code must not be empty"),
            Self::DuplicateCode(c) => write!(f, "account code {c} already exists"),
            Self::ParentNotFound(c) => write!(f, "parent account {c} does not exist"),
            Self::ParentIsPostable(c) => {
                write!(f, "parent account {c} is postable and cannot have children")
            }
            Self::KindMismatch { code, parent } => {
                write!(
                    f,
                    "account {code} must have the same kind as its parent {parent}"
                )
            }
        }
    }
}

impl std::error::Error for ChartError {}

#[derive(Debug, Clone, Default)]
pub struct Chart {
    accounts: BTreeMap<String, Account>,
}

impl Chart {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, account: Account) -> Result<(), ChartError> {
        if account.code.trim().is_empty() {
            return Err(ChartError::EmptyCode);
        }
        if self.accounts.contains_key(&account.code) {
            return Err(ChartError::DuplicateCode(account.code));
        }
        if let Some(parent_code) = &account.parent {
            let parent = self
                .accounts
                .get(parent_code)
                .ok_or_else(|| ChartError::ParentNotFound(parent_code.clone()))?;
            if parent.postable {
                return Err(ChartError::ParentIsPostable(parent_code.clone()));
            }
            if parent.kind != account.kind {
                return Err(ChartError::KindMismatch {
                    code: account.code.clone(),
                    parent: parent_code.clone(),
                });
            }
        }
        self.accounts.insert(account.code.clone(), account);
        Ok(())
    }

    pub fn get(&self, code: &str) -> Option<&Account> {
        self.accounts.get(code)
    }

    /// Accounts ordered by code.
    pub fn iter(&self) -> impl Iterator<Item = &Account> {
        self.accounts.values()
    }

    pub fn len(&self) -> usize {
        self.accounts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.accounts.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acct(code: &str, kind: AccountKind, parent: Option<&str>, postable: bool) -> Account {
        Account {
            code: code.to_string(),
            name_ar: format!("حساب {code}"),
            kind,
            parent: parent.map(str::to_string),
            postable,
        }
    }

    #[test]
    fn normal_sides() {
        assert_eq!(AccountKind::Asset.normal_side(), Side::Debit);
        assert_eq!(AccountKind::Expense.normal_side(), Side::Debit);
        assert_eq!(AccountKind::Liability.normal_side(), Side::Credit);
        assert_eq!(AccountKind::Equity.normal_side(), Side::Credit);
        assert_eq!(AccountKind::Revenue.normal_side(), Side::Credit);
    }

    #[test]
    fn adds_hierarchy() {
        let mut chart = Chart::new();
        chart
            .add(acct("1000", AccountKind::Asset, None, false))
            .unwrap();
        chart
            .add(acct("1100", AccountKind::Asset, Some("1000"), true))
            .unwrap();
        assert_eq!(chart.len(), 2);
        assert!(chart.get("1100").unwrap().postable);
    }

    #[test]
    fn rejects_invalid_accounts() {
        let mut chart = Chart::new();
        assert_eq!(
            chart.add(acct(" ", AccountKind::Asset, None, true)),
            Err(ChartError::EmptyCode)
        );
        chart
            .add(acct("1000", AccountKind::Asset, None, false))
            .unwrap();
        chart
            .add(acct("1100", AccountKind::Asset, Some("1000"), true))
            .unwrap();
        assert_eq!(
            chart.add(acct("1000", AccountKind::Asset, None, false)),
            Err(ChartError::DuplicateCode("1000".into()))
        );
        assert_eq!(
            chart.add(acct("1200", AccountKind::Asset, Some("9999"), true)),
            Err(ChartError::ParentNotFound("9999".into()))
        );
        assert_eq!(
            chart.add(acct("1110", AccountKind::Asset, Some("1100"), true)),
            Err(ChartError::ParentIsPostable("1100".into()))
        );
        assert_eq!(
            chart.add(acct("1300", AccountKind::Expense, Some("1000"), true)),
            Err(ChartError::KindMismatch {
                code: "1300".into(),
                parent: "1000".into()
            })
        );
    }
}
