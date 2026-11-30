//! Report arithmetic that follows the chart hierarchy.

use crate::account::{Account, AccountKind, Chart};
use crate::money::Money;
use std::collections::BTreeMap;

/// One account of a roll-up, in depth-first chart order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RolledAccount {
    pub code: String,
    pub name_ar: String,
    pub kind: AccountKind,
    /// 0 for a root account, one more than the parent otherwise.
    pub depth: usize,
    pub postable: bool,
    /// The account's own amount plus those of all its descendants.
    pub amount: Money,
}

/// Rolls the per-account amounts in `own` up the chart hierarchy.
///
/// `own` maps an account code to that account's own amount (an absent code
/// counts as zero); the caller decides which side the amounts are measured on.
/// The result lists every account of the chart depth-first: roots (accounts
/// without a parent) first-to-last in code order, each followed by its
/// children in code order. A parent's `amount` is its own amount plus the
/// amounts of all its descendants, so a negative child reduces its parent.
///
/// Codes in `own` that are not in the chart are ignored.
///
/// Totals are accumulated exactly (in `i128`, which cannot overflow for any
/// chart that fits in memory), so the result is `None` only when some
/// account's final total does not fit `i64` halalas; intermediate sums never
/// matter. An empty chart gives `Some(vec![])`. Uses an explicit stack, so a
/// deep chart cannot overflow the call stack.
pub fn rollup(chart: &Chart, own: &BTreeMap<String, Money>) -> Option<Vec<RolledAccount>> {
    // `Chart::iter` is code-ordered, so every list below is too.
    let mut roots = Vec::new();
    let mut children: BTreeMap<&str, Vec<&Account>> = BTreeMap::new();
    for account in chart.iter() {
        match &account.parent {
            None => roots.push(account),
            Some(parent) => children.entry(parent.as_str()).or_default().push(account),
        }
    }

    // Depth-first pre-order. `parent` is the index of the parent in `order`,
    // so a parent always precedes its descendants.
    struct Visit<'a> {
        account: &'a Account,
        depth: usize,
        parent: Option<usize>,
    }
    let mut order: Vec<Visit<'_>> = Vec::with_capacity(chart.len());
    let mut stack: Vec<(&Account, usize, Option<usize>)> =
        roots.iter().rev().map(|a| (*a, 0, None)).collect();
    while let Some((account, depth, parent)) = stack.pop() {
        let index = order.len();
        order.push(Visit {
            account,
            depth,
            parent,
        });
        if let Some(kids) = children.get(account.code.as_str()) {
            stack.extend(kids.iter().rev().map(|k| (*k, depth + 1, Some(index))));
        }
    }

    // Walking the pre-order backwards finishes every descendant before its
    // ancestor, so each total is complete when it is added into its parent.
    let mut totals: Vec<i128> = order
        .iter()
        .map(|v| {
            own.get(&v.account.code)
                .map_or(0, |m| i128::from(m.halalas()))
        })
        .collect();
    for index in (0..order.len()).rev() {
        if let Some(parent) = order[index].parent {
            totals[parent] += totals[index];
        }
    }

    order
        .iter()
        .zip(totals)
        .map(|(v, total)| {
            Some(RolledAccount {
                code: v.account.code.clone(),
                name_ar: v.account.name_ar.clone(),
                kind: v.account.kind,
                depth: v.depth,
                postable: v.account.postable,
                amount: Money::from_halalas(i64::try_from(total).ok()?),
            })
        })
        .collect()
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

    fn chart(accounts: &[(&str, Option<&str>, bool)]) -> Chart {
        let mut chart = Chart::new();
        for (code, parent, postable) in accounts {
            chart
                .add(acct(code, AccountKind::Asset, *parent, *postable))
                .unwrap();
        }
        chart
    }

    fn own(entries: &[(&str, &str)]) -> BTreeMap<String, Money> {
        entries
            .iter()
            .map(|(code, amount)| ((*code).to_string(), Money::parse(amount).unwrap()))
            .collect()
    }

    fn summary(rolled: &[RolledAccount]) -> Vec<(&str, usize, i64)> {
        rolled
            .iter()
            .map(|r| (r.code.as_str(), r.depth, r.amount.halalas()))
            .collect()
    }

    #[test]
    fn rollup_sums_children_into_parents() {
        let chart = chart(&[
            ("1000", None, false),
            ("1100", Some("1000"), true),
            ("1200", Some("1000"), true),
        ]);
        let rolled = rollup(&chart, &own(&[("1100", "10.00"), ("1200", "5.50")])).unwrap();
        assert_eq!(
            summary(&rolled),
            [("1000", 0, 1550), ("1100", 1, 1000), ("1200", 1, 550)]
        );
        assert!(!rolled[0].postable);
        assert!(rolled[1].postable);
        assert_eq!(rolled[0].name_ar, "حساب 1000");
        assert_eq!(rolled[0].kind, AccountKind::Asset);
    }

    #[test]
    fn rollup_three_levels() {
        let chart = chart(&[
            ("1000", None, false),
            ("1100", Some("1000"), false),
            ("1110", Some("1100"), true),
            ("1120", Some("1100"), true),
            ("1200", Some("1000"), true),
        ]);
        let rolled = rollup(
            &chart,
            &own(&[("1110", "1.00"), ("1120", "2.00"), ("1200", "4.00")]),
        )
        .unwrap();
        assert_eq!(
            summary(&rolled),
            [
                ("1000", 0, 700),
                ("1100", 1, 300),
                ("1110", 2, 100),
                ("1120", 2, 200),
                ("1200", 1, 400),
            ]
        );
    }

    #[test]
    fn rollup_negative_child_reduces_parent() {
        let chart = chart(&[
            ("1000", None, false),
            ("1100", Some("1000"), true),
            ("1200", Some("1000"), true),
        ]);
        let rolled = rollup(&chart, &own(&[("1100", "10.00"), ("1200", "-2.00")])).unwrap();
        assert_eq!(
            summary(&rolled),
            [("1000", 0, 800), ("1100", 1, 1000), ("1200", 1, -200)]
        );
    }

    #[test]
    fn rollup_missing_own_is_zero() {
        let chart = chart(&[
            ("1000", None, false),
            ("1100", Some("1000"), true),
            ("1200", Some("1000"), true),
        ]);
        let rolled = rollup(&chart, &own(&[("1100", "3.00")])).unwrap();
        assert_eq!(
            summary(&rolled),
            [("1000", 0, 300), ("1100", 1, 300), ("1200", 1, 0)]
        );
        assert_eq!(rollup(&Chart::new(), &BTreeMap::new()), Some(vec![]));
    }

    #[test]
    fn rollup_overflow_is_none() {
        let chart = chart(&[
            ("1000", None, false),
            ("1100", Some("1000"), true),
            ("1200", Some("1000"), true),
        ]);
        let max = Money::from_halalas(i64::MAX);
        let own: BTreeMap<String, Money> = [("1100".to_string(), max), ("1200".to_string(), max)]
            .into_iter()
            .collect();
        assert_eq!(rollup(&chart, &own), None);
    }

    #[test]
    fn rollup_multiple_roots_in_code_order() {
        let chart = chart(&[
            ("2000", None, false),
            ("1000", None, false),
            ("2100", Some("2000"), true),
            ("1100", Some("1000"), true),
            ("3000", None, true),
        ]);
        let rolled = rollup(
            &chart,
            &own(&[("1100", "1.00"), ("2100", "2.00"), ("3000", "3.00")]),
        )
        .unwrap();
        assert_eq!(
            summary(&rolled),
            [
                ("1000", 0, 100),
                ("1100", 1, 100),
                ("2000", 0, 200),
                ("2100", 1, 200),
                ("3000", 0, 300),
            ]
        );
    }

    #[test]
    fn rollup_follows_hierarchy_not_code_order() {
        // The child's code sorts before its parent's.
        let chart = chart(&[("9000", None, false), ("1100", Some("9000"), true)]);
        let rolled = rollup(&chart, &own(&[("1100", "1.00")])).unwrap();
        assert_eq!(summary(&rolled), [("9000", 0, 100), ("1100", 1, 100)]);
    }

    #[test]
    fn rollup_partial_sum_overflow_but_total_fits() {
        let chart = chart(&[
            ("1000", None, false),
            ("1100", Some("1000"), true),
            ("1200", Some("1000"), true),
            ("1300", Some("1000"), true),
        ]);
        let own: BTreeMap<String, Money> = [
            // Added into the parent in reverse code order: MAX, then 1 (a
            // partial sum that overflows), then -1.
            ("1300".to_string(), Money::from_halalas(i64::MAX)),
            ("1200".to_string(), Money::from_halalas(1)),
            ("1100".to_string(), Money::from_halalas(-1)),
        ]
        .into_iter()
        .collect();
        let rolled = rollup(&chart, &own).unwrap();
        assert_eq!(rolled[0].code, "1000");
        assert_eq!(rolled[0].amount.halalas(), i64::MAX);
    }

    #[test]
    fn rollup_ignores_unknown_codes() {
        let chart = chart(&[("1000", None, false), ("1100", Some("1000"), true)]);
        let rolled = rollup(&chart, &own(&[("1100", "1.00"), ("9999", "50.00")])).unwrap();
        assert_eq!(summary(&rolled), [("1000", 0, 100), ("1100", 1, 100)]);
    }

    #[test]
    fn rollup_deep_chain_does_not_overflow_stack() {
        const DEPTH: usize = 5000;
        let mut chart = Chart::new();
        let mut parent: Option<String> = None;
        for level in 0..DEPTH {
            let code = format!("{level:05}");
            let postable = level == DEPTH - 1;
            chart
                .add(acct(&code, AccountKind::Asset, parent.as_deref(), postable))
                .unwrap();
            parent = Some(code);
        }
        let leaf = format!("{:05}", DEPTH - 1);
        let own: BTreeMap<String, Money> = [(leaf.clone(), Money::from_halalas(7))].into();
        let rolled = rollup(&chart, &own).unwrap();
        assert_eq!(rolled.len(), DEPTH);
        assert_eq!(rolled[0].depth, 0);
        assert_eq!(rolled[0].amount.halalas(), 7);
        assert_eq!(rolled[DEPTH - 1].code, leaf);
        assert_eq!(rolled[DEPTH - 1].depth, DEPTH - 1);
    }
}
