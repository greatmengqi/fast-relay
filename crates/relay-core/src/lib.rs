//! fast-relay core: the Director control plane, the Cell data plane, and the
//! capability tokens that connect them.

pub mod auth;
pub mod cell;
pub mod config;
pub mod control_auth;
pub mod cors;
pub mod director;
pub mod error;
pub mod forwarder;
pub mod ingress;
pub mod metrics;
mod proof;
pub mod rate_limit;
pub mod readiness;
mod seat_log;
pub mod server;
pub mod tls;
pub mod ui;

pub use auth::{AuthError, JwksSettings, JwksVerifier, TokenAuthority, TokenVerifier};
pub use cell::{CellSettings, CellState};
pub use config::{ConfigLayer, List, Role, ServerConfig, SettingDoc, example_toml, setting_docs};
pub use cors::CorsConfig;
pub use director::{DirectorSettings, DirectorState};
pub use error::{ApiError, CoreError};
pub use metrics::Metrics;
pub use server::{RunningServer, start_cell, start_combined, start_director, start_server};
