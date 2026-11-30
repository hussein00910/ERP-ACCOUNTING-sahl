//! Accounting domain core for the Arabic ERP.
//!
//! No I/O and no external dependencies: everything here is plain, testable
//! business logic. The server and any client sit on top of this crate.

pub mod account;
pub mod journal;
pub mod ledger;
pub mod money;
pub mod report;

pub use account::{Account, AccountKind, Chart, ChartError, Side};
pub use journal::{BranchId, Date, EntryId, InvalidDate, JournalEntry, JournalError, JournalLine};
pub use ledger::{Ledger, PostedEntry, TrialBalance, TrialBalanceRow};
pub use money::{Money, MoneyParseError};
pub use report::{RolledAccount, rollup};
