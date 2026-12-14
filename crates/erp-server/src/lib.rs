//! ERP HTTP API server library. `main.rs` is a thin binary around [`router`].

pub mod accounts;
pub mod app;
pub mod audit;
pub mod auth;
pub mod backup;
pub mod company;
pub mod error;
pub mod invoices;
pub mod journal;
pub mod json;
pub mod masters;
pub mod quotations;
pub mod reports;
pub mod state;
pub mod stock_docs;
pub mod users;
pub mod vouchers;
pub mod zatca;

pub use app::{router, router_with};
pub use error::ApiError;
pub use state::AppState;
