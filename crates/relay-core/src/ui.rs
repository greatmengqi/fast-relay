//! Optional static serving of a prebuilt console bundle.
//!
//! The binary embeds no frontend assets. An operator opts in at runtime with a
//! directory; without one no UI route exists.

use std::path::Path;

use axum::Router;
use axum::http::{HeaderValue, header};
use axum::response::{Redirect, Response};
use axum::routing::get;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::set_header::SetResponseHeaderLayer;

use crate::error::CoreError;

// The Director address is operator-configurable (a browser may talk to another
// origin), so connect-src permits http(s) and ws(s) origins.
const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
     img-src 'self' data:; font-src 'self' data:; connect-src 'self' http: https: ws: wss:; \
     frame-ancestors 'none'; base-uri 'self'";

/// The application shell must always be revalidated; fingerprinted assets never change.
fn cache_control<B>(response: &Response<B>) -> Option<HeaderValue> {
    let html = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|content_type| content_type.starts_with("text/html"));
    Some(HeaderValue::from_static(if html {
        "no-cache"
    } else {
        "public, max-age=31536000, immutable"
    }))
}

/// Routes serving `ui_dir` at `/ui`, with `/` redirecting there.
///
/// # Errors
/// Returns [`CoreError::Config`] when `ui_dir` is not a directory holding `index.html`.
pub fn ui_routes<S: Clone + Send + Sync + 'static>(ui_dir: &Path) -> Result<Router<S>, CoreError> {
    let unusable = |why: &str| CoreError::Config(format!("ui_dir {}: {why}", ui_dir.display()));
    let root = std::fs::canonicalize(ui_dir).map_err(|error| unusable(&error.to_string()))?;
    if !root.is_dir() {
        return Err(unusable("not a directory"));
    }
    let index = root.join("index.html");
    if !index.is_file() {
        return Err(unusable("does not contain index.html"));
    }
    // Paths that are not files are client-side routes: hand back the application shell.
    let bundle = ServeDir::new(&root)
        .append_index_html_on_directories(true)
        .fallback(ServeFile::new(index));
    let fixed =
        |name, value| SetResponseHeaderLayer::overriding(name, HeaderValue::from_static(value));
    Ok(Router::new()
        .route("/", get(|| async { Redirect::to("/ui") }))
        .nest_service("/ui", bundle)
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CACHE_CONTROL,
            cache_control,
        ))
        .layer(fixed(
            header::CONTENT_SECURITY_POLICY,
            CONTENT_SECURITY_POLICY,
        ))
        .layer(fixed(header::X_FRAME_OPTIONS, "DENY"))
        .layer(fixed(header::REFERRER_POLICY, "no-referrer"))
        .layer(fixed(header::X_CONTENT_TYPE_OPTIONS, "nosniff")))
}
