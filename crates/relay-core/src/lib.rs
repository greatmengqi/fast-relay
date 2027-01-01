//! fast-relay core: Director control plane, Cell data plane and ES256 capability auth.

pub mod auth;
pub mod cell;
pub mod config;
pub mod cors;
pub mod director;
pub mod error;
pub mod metrics;
mod rate_limit;
pub mod server;
pub mod tls;
pub mod ui;

pub use auth::{AuthError, TokenAuthority, TokenVerifier};
pub use cell::{CellConfig, CellState};
pub use config::{Role, ServerConfig};
pub use cors::CorsConfig;
pub use director::{DirectorConfig, DirectorState};
pub use error::{ApiError, CoreError};
pub use metrics::{Metrics, TrafficObserver, TrafficSnapshot};
pub use server::{RunningServer, start_cell, start_combined, start_director, start_server};
