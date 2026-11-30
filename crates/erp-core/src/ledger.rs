//! In-memory general ledger: posting, reversal and trial balance.
//!
//! Posted entries are never edited or deleted. A mistake is corrected by
//! posting a reversal, which keeps a complete audit trail.

use crate::account::{Chart, Side};
use crate::journal::{BranchId, Date, EntryId, JournalEntry, JournalError, JournalLine};
use crate::money::Money;
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostedEntry {
    pub id: EntryId,
    pub entry: JournalEntry,
    /// Set when this entry is the reversal of another entry.
    pub reverses: Option<EntryId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrialBalanceRow {
    pub code: String,
    pub name_ar: String,
    pub debit_balance: Money,
    pub credit_balance: Money,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrialBalance {
    pub rows: Vec<TrialBalanceRow>,
    pub total_debit: Money,
    pub total_credit: Money,
}

impl TrialBalance {
    pub fn is_balanced(&self) -> bool {
        self.total_debit == self.total_credit
    }
}

#[derive(Debug, Clone)]
pub struct Ledger {
    chart: Chart,
    entries: Vec<PostedEntry>,
    reversed: HashSet<EntryId>,
}

impl Ledger {
    pub fn new(chart: Chart) -> Self {
        Self {
            chart,
            entries: Vec::new(),
            reversed: HashSet::new(),
        }
    }

    pub fn chart(&self) -> &Chart {
        &self.chart
    }

    pub fn entries(&self) -> &[PostedEntry] {
        &self.entries
    }

    pub fn post(&mut self, entry: JournalEntry) -> Result<EntryId, JournalError> {
        self.insert(entry, None)
    }

    fn insert(
        &mut self,
        entry: JournalEntry,
        reverses: Option<EntryId>,
    ) -> Result<EntryId, JournalError> {
        entry.validate(&self.chart)?;
        let id = EntryId(self.entries.len() as u64 + 1);
        self.entries.push(PostedEntry {
            id,
            entry,
            reverses,
        });
        Ok(id)
    }

    /// Posts an entry that swaps debit and credit of an existing entry.
    pub fn reverse(
        &mut self,
        id: EntryId,
        date: Date,
        memo: impl Into<String>,
    ) -> Result<EntryId, JournalError> {
        let original = self
            .entries
            .iter()
            .find(|e| e.id == id)
            .ok_or(JournalError::UnknownEntry(id))?;
        if original.reverses.is_some() {
            return Err(JournalError::CannotReverseReversal(id));
        }
        if self.reversed.contains(&id) {
            return Err(JournalError::AlreadyReversed(id));
        }
        let branch = original.entry.branch;
        let lines: Vec<JournalLine> = original
            .entry
            .lines
            .iter()
            .map(|l| JournalLine {
                account: l.account.clone(),
                debit: l.credit,
                credit: l.debit,
                memo: l.memo.clone(),
            })
            .collect();
        let reversal = JournalEntry {
            date,
            branch,
            memo: memo.into(),
            lines,
        };
        let new_id = self.insert(reversal, Some(id))?;
        self.reversed.insert(id);
        Ok(new_id)
    }

    /// Debit and credit totals per account, for one branch or for all of them.
    fn totals_by_account(
        &self,
        branch: Option<BranchId>,
    ) -> Result<BTreeMap<&str, (Money, Money)>, JournalError> {
        let mut totals: BTreeMap<&str, (Money, Money)> = BTreeMap::new();
        for posted in self
            .entries
            .iter()
            .filter(|p| branch.is_none_or(|b| p.entry.branch == b))
        {
            for line in &posted.entry.lines {
                let slot = totals
                    .entry(line.account.as_str())
                    .or_insert((Money::ZERO, Money::ZERO));
                slot.0 = slot
                    .0
                    .checked_add(line.debit)
                    .ok_or(JournalError::Overflow)?;
                slot.1 = slot
                    .1
                    .checked_add(line.credit)
                    .ok_or(JournalError::Overflow)?;
            }
        }
        Ok(totals)
    }

    /// Balance of one account across all branches, positive when it sits on its normal side.
    pub fn account_balance(&self, code: &str) -> Result<Money, JournalError> {
        let account = self
            .chart
            .get(code)
            .ok_or_else(|| JournalError::UnknownAccount(code.to_string()))?;
        let totals = self.totals_by_account(None)?;
        let (debit, credit) = totals
            .get(code)
            .copied()
            .unwrap_or((Money::ZERO, Money::ZERO));
        match account.kind.normal_side() {
            Side::Debit => debit.checked_sub(credit),
            Side::Credit => credit.checked_sub(debit),
        }
        .ok_or(JournalError::Overflow)
    }

    /// Net balance per account that has activity, split into debit/credit columns.
    /// `None` covers all branches; `Some(id)` restricts it to one branch.
    pub fn trial_balance(&self, branch: Option<BranchId>) -> Result<TrialBalance, JournalError> {
        let mut rows = Vec::new();
        let mut total_debit = Money::ZERO;
        let mut total_credit = Money::ZERO;
        for (code, (debit, credit)) in self.totals_by_account(branch)? {
            let net = debit.checked_sub(credit).ok_or(JournalError::Overflow)?;
            let (debit_balance, credit_balance) = if net.is_negative() {
                (
                    Money::ZERO,
                    net.checked_neg().ok_or(JournalError::Overflow)?,
                )
            } else {
                (net, Money::ZERO)
            };
            total_debit = total_debit
                .checked_add(debit_balance)
                .ok_or(JournalError::Overflow)?;
            total_credit = total_credit
                .checked_add(credit_balance)
                .ok_or(JournalError::Overflow)?;
            let name_ar = self
                .chart
                .get(code)
                .map(|a| a.name_ar.clone())
                .unwrap_or_default();
            rows.push(TrialBalanceRow {
                code: code.to_string(),
                name_ar,
                debit_balance,
                credit_balance,
            });
        }
        Ok(TrialBalance {
            rows,
            total_debit,
            total_credit,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::{Account, AccountKind};

    fn m(text: &str) -> Money {
        Money::parse(text).unwrap()
    }

    fn date(d: u8) -> Date {
        Date::new(2026, 11, d).unwrap()
    }

    fn add(
        chart: &mut Chart,
        code: &str,
        name: &str,
        kind: AccountKind,
        parent: Option<&str>,
        postable: bool,
    ) {
        chart
            .add(Account {
                code: code.into(),
                name_ar: name.into(),
                kind,
                parent: parent.map(str::to_string),
                postable,
            })
            .unwrap();
    }

    fn sample_ledger() -> Ledger {
        let mut chart = Chart::new();
        add(&mut chart, "1000", "الأصول", AccountKind::Asset, None, false);
        add(
            &mut chart,
            "1100",
            "الصندوق",
            AccountKind::Asset,
            Some("1000"),
            true,
        );
        add(
            &mut chart,
            "1200",
            "العملاء",
            AccountKind::Asset,
            Some("1000"),
            true,
        );
        add(
            &mut chart,
            "2000",
            "الخصوم",
            AccountKind::Liability,
            None,
            false,
        );
        add(
            &mut chart,
            "2100",
            "ضريبة القيمة المضافة",
            AccountKind::Liability,
            Some("2000"),
            true,
        );
        add(
            &mut chart,
            "4000",
            "الإيرادات",
            AccountKind::Revenue,
            None,
            false,
        );
        add(
            &mut chart,
            "4100",
            "المبيعات",
            AccountKind::Revenue,
            Some("4000"),
            true,
        );
        Ledger::new(chart)
    }

    /// Sale of 1000.00 plus 15% VAT, on credit.
    fn sale_entry() -> JournalEntry {
        JournalEntry {
            date: date(30),
            branch: BranchId(1),
            memo: "فاتورة مبيعات".into(),
            lines: vec![
                JournalLine::debit("1200", m("1150.00")),
                JournalLine::credit("4100", m("1000.00")),
                JournalLine::credit("2100", m("150.00")),
            ],
        }
    }

    #[test]
    fn posts_balanced_entry_and_trial_balance_balances() {
        let mut ledger = sample_ledger();
        ledger.post(sale_entry()).unwrap();
        let tb = ledger.trial_balance(None).unwrap();
        assert!(tb.is_balanced());
        assert_eq!(tb.total_debit, m("1150.00"));
        assert_eq!(tb.rows.len(), 3);
        assert_eq!(ledger.account_balance("1200").unwrap(), m("1150.00"));
        assert_eq!(ledger.account_balance("4100").unwrap(), m("1000.00"));
        assert_eq!(ledger.account_balance("2100").unwrap(), m("150.00"));
        assert_eq!(ledger.account_balance("1100").unwrap(), Money::ZERO);
    }

    #[test]
    fn rejects_unbalanced_entry() {
        let mut ledger = sample_ledger();
        let mut entry = sale_entry();
        entry.lines[1] = JournalLine::credit("4100", m("999.99"));
        assert_eq!(
            ledger.post(entry),
            Err(JournalError::Unbalanced {
                debit: m("1150.00"),
                credit: m("1149.99")
            })
        );
        assert!(ledger.entries().is_empty());
    }

    #[test]
    fn rejects_unknown_and_group_accounts() {
        let mut ledger = sample_ledger();
        let mut entry = sale_entry();
        entry.lines[0] = JournalLine::debit("9999", m("1150.00"));
        assert_eq!(
            ledger.post(entry),
            Err(JournalError::UnknownAccount("9999".into()))
        );

        let mut entry = sale_entry();
        entry.lines[0] = JournalLine::debit("1000", m("1150.00"));
        assert_eq!(
            ledger.post(entry),
            Err(JournalError::NotPostable("1000".into()))
        );
    }

    #[test]
    fn rejects_malformed_lines() {
        let mut ledger = sample_ledger();

        let single = JournalEntry {
            date: date(30),
            branch: BranchId(1),
            memo: String::new(),
            lines: vec![JournalLine::debit("1100", m("10.00"))],
        };
        assert_eq!(ledger.post(single), Err(JournalError::TooFewLines));

        let zero = JournalEntry {
            date: date(30),
            branch: BranchId(1),
            memo: String::new(),
            lines: vec![
                JournalLine::debit("1100", Money::ZERO),
                JournalLine::credit("4100", Money::ZERO),
            ],
        };
        assert_eq!(
            ledger.post(zero),
            Err(JournalError::InvalidLine { index: 0 })
        );

        let both_sides = JournalEntry {
            date: date(30),
            branch: BranchId(1),
            memo: String::new(),
            lines: vec![
                JournalLine {
                    account: "1100".into(),
                    debit: m("5.00"),
                    credit: m("5.00"),
                    memo: None,
                },
                JournalLine::credit("4100", m("5.00")),
            ],
        };
        assert_eq!(
            ledger.post(both_sides),
            Err(JournalError::InvalidLine { index: 0 })
        );

        let negative = JournalEntry {
            date: date(30),
            branch: BranchId(1),
            memo: String::new(),
            lines: vec![
                JournalLine::debit("1100", m("-5.00")),
                JournalLine::credit("4100", m("-5.00")),
            ],
        };
        assert_eq!(
            ledger.post(negative),
            Err(JournalError::InvalidLine { index: 0 })
        );
    }

    #[test]
    fn reversal_zeroes_balances_and_keeps_history() {
        let mut ledger = sample_ledger();
        let id = ledger.post(sale_entry()).unwrap();
        let rev = ledger.reverse(id, date(30), "إلغاء الفاتورة").unwrap();
        assert_eq!(ledger.entries().len(), 2);
        assert_eq!(ledger.entries()[1].reverses, Some(id));
        assert_eq!(rev, EntryId(2));
        assert_eq!(ledger.account_balance("1200").unwrap(), Money::ZERO);
        let tb = ledger.trial_balance(None).unwrap();
        assert!(tb.is_balanced());
        assert_eq!(tb.total_debit, Money::ZERO);
    }

    #[test]
    fn reversal_rules() {
        let mut ledger = sample_ledger();
        let id = ledger.post(sale_entry()).unwrap();
        let rev = ledger.reverse(id, date(30), "x").unwrap();
        assert_eq!(
            ledger.reverse(id, date(30), "again"),
            Err(JournalError::AlreadyReversed(id))
        );
        assert_eq!(
            ledger.reverse(rev, date(30), "undo the undo"),
            Err(JournalError::CannotReverseReversal(rev))
        );
        assert_eq!(
            ledger.reverse(EntryId(99), date(30), "?"),
            Err(JournalError::UnknownEntry(EntryId(99)))
        );
    }

    #[test]
    fn trial_balance_nets_each_account() {
        let mut ledger = sample_ledger();
        ledger.post(sale_entry()).unwrap();
        // Customer pays part of the invoice in cash.
        ledger
            .post(JournalEntry {
                date: date(30),
                branch: BranchId(1),
                memo: "سند قبض".into(),
                lines: vec![
                    JournalLine::debit("1100", m("500.00")),
                    JournalLine::credit("1200", m("500.00")),
                ],
            })
            .unwrap();
        let tb = ledger.trial_balance(None).unwrap();
        assert!(tb.is_balanced());
        let ar = tb.rows.iter().find(|r| r.code == "1200").unwrap();
        assert_eq!(ar.debit_balance, m("650.00"));
        assert_eq!(ar.credit_balance, Money::ZERO);
        let sales = tb.rows.iter().find(|r| r.code == "4100").unwrap();
        assert_eq!(sales.credit_balance, m("1000.00"));
    }

    #[test]
    fn trial_balance_can_be_limited_to_one_branch() {
        let mut ledger = sample_ledger();
        ledger.post(sale_entry()).unwrap();

        let mut other = sale_entry();
        other.branch = BranchId(2);
        other.lines = vec![
            JournalLine::debit("1200", m("230.00")),
            JournalLine::credit("4100", m("200.00")),
            JournalLine::credit("2100", m("30.00")),
        ];
        ledger.post(other).unwrap();

        let branch1 = ledger.trial_balance(Some(BranchId(1))).unwrap();
        let branch2 = ledger.trial_balance(Some(BranchId(2))).unwrap();
        let all = ledger.trial_balance(None).unwrap();
        assert!(branch1.is_balanced() && branch2.is_balanced() && all.is_balanced());
        assert_eq!(branch1.total_debit, m("1150.00"));
        assert_eq!(branch2.total_debit, m("230.00"));
        assert_eq!(all.total_debit, m("1380.00"));
        assert!(
            ledger
                .trial_balance(Some(BranchId(3)))
                .unwrap()
                .rows
                .is_empty()
        );
    }

    #[test]
    fn reversal_stays_in_the_original_branch() {
        let mut ledger = sample_ledger();
        let mut entry = sale_entry();
        entry.branch = BranchId(2);
        let id = ledger.post(entry).unwrap();
        ledger.reverse(id, date(30), "x").unwrap();
        assert_eq!(ledger.entries()[1].entry.branch, BranchId(2));
        let tb = ledger.trial_balance(Some(BranchId(2))).unwrap();
        assert_eq!(tb.total_debit, Money::ZERO);
        assert!(
            ledger
                .trial_balance(Some(BranchId(1)))
                .unwrap()
                .rows
                .is_empty()
        );
    }

    #[test]
    fn unknown_account_balance_is_an_error() {
        let ledger = sample_ledger();
        assert_eq!(
            ledger.account_balance("0000"),
            Err(JournalError::UnknownAccount("0000".into()))
        );
    }
}
