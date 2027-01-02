//! Database location parsing with credential-free error messages.

use std::path::PathBuf;

use crate::StoreError;

/// Where the authoritative state lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DatabaseTarget {
    /// PostgreSQL, shared by every Director (`postgres://` or `postgresql://`).
    Postgres(String),
    /// A SQLite file for a single node (`sqlite://<path>` or a plain path).
    Sqlite(PathBuf),
}

impl DatabaseTarget {
    /// Parses a configured database location.
    ///
    /// # Errors
    /// Returns [`StoreError::Config`] for an unknown scheme or an empty path. The
    /// message never contains the password of the offending URL.
    pub fn parse(raw: &str) -> Result<Self, StoreError> {
        let value = raw.trim();
        if value.starts_with("postgres://") || value.starts_with("postgresql://") {
            return Ok(Self::Postgres(value.to_owned()));
        }
        let path = match value.strip_prefix("sqlite://") {
            Some(path) => path,
            None if value.contains("://") => {
                return Err(StoreError::Config(format!(
                    "unsupported database url {:?}: expected postgres://, postgresql://, sqlite:// or a file path",
                    redact_database_url(value)
                )));
            }
            None => value,
        };
        if path.is_empty() {
            return Err(StoreError::Config("database path must not be empty".into()));
        }
        Ok(Self::Sqlite(PathBuf::from(path)))
    }

    /// Whether this target is shared between Directors.
    #[must_use]
    pub const fn is_shared(&self) -> bool {
        matches!(self, Self::Postgres(_))
    }
}

/// Replaces the password of a URL with `***`, leaving everything else readable.
#[must_use]
pub fn redact_database_url(raw: &str) -> String {
    let Some((scheme, rest)) = raw.split_once("://") else {
        return raw.to_owned();
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    let Some((userinfo, host)) = authority.rsplit_once('@') else {
        return raw.to_owned();
    };
    let user = userinfo.split_once(':').map_or(userinfo, |(user, _)| user);
    format!("{scheme}://{user}:***@{host}{tail}")
}

#[cfg(test)]
#[path = "test/url.rs"]
mod tests;
