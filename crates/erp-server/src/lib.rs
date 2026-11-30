//! ERP HTTP API server library. `main.rs` is a thin binary around [`router`].

pub mod accounts;
pub mod app;
pub mod audit;
pub mod auth;
pub mod error;
pub mod journal;
pub mod json;
pub mod reports;
pub mod state;
pub mod vouchers;

pub use app::router;
pub use error::ApiError;
pub use state::AppState;
