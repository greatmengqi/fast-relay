//! Optional static file serving for a prebuilt `console-web` bundle.
//!
//! The Rust binary never embeds frontend assets at compile time. Operators can
//! opt in at runtime with `--ui-dir <path>`; otherwise no UI routes are mounted.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::extract::Path as AxumPath;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;

use crate::error::CoreError;

// The Director address is operator-configurable (browsers may connect to
// another host/port), so connect-src permits http(s)/ws(s) origins. The
// standalone HTML shell also forbids framing and referrer leakage.
const UI_CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self' data:; connect-src 'self' http: https: ws: wss:";

#[derive(Clone)]
struct UiRoot {
    dir: Arc<PathBuf>,
}

/// Builds static UI routes that serve `ui_dir` at `/ui` and redirect `/` to `/ui`.
///
/// # Errors
/// Returns [`CoreError::Config`] when `ui_dir` is missing, not a directory, or
/// does not contain `index.html`.
pub fn ui_routes<S>(ui_dir: &Path) -> Result<Router<S>, CoreError>
where
    S: Clone + Send + Sync + 'static,
{
    let dir = std::fs::canonicalize(ui_dir).map_err(|err| {
        CoreError::Config(format!(
            "ui_dir {} is not accessible: {err}",
            ui_dir.display()
        ))
    })?;
    if !dir.is_dir() {
        return Err(CoreError::Config(format!(
            "ui_dir {} is not a directory",
            ui_dir.display()
        )));
    }
    if !dir.join("index.html").is_file() {
        return Err(CoreError::Config(format!(
            "ui_dir {} does not contain index.html",
            ui_dir.display()
        )));
    }
    let state = UiRoot { dir: Arc::new(dir) };
    let index_state = state.clone();
    let slash_state = state.clone();
    let path_state = state;
    Ok(Router::new()
        .route("/", get(redirect_to_ui))
        .route(
            "/ui",
            get(move || {
                let state = index_state.clone();
                async move { serve_index(&state).await }
            }),
        )
        .route(
            "/ui/",
            get(move || {
                let state = slash_state.clone();
                async move { serve_index(&state).await }
            }),
        )
        .route(
            "/ui/{*path}",
            get(move |AxumPath(path): AxumPath<String>| {
                let state = path_state.clone();
                async move { serve_relative(&state, &path).await }
            }),
        ))
}

async fn redirect_to_ui() -> Redirect {
    Redirect::to("/ui")
}

fn content_type_for(path: &Path) -> &'static str {
    let extension = match path.extension().and_then(|ext| ext.to_str()) {
        Some(ext) => ext.to_ascii_lowercase(),
        None => return "application/octet-stream",
    };
    match extension.as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "txt" | "md" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn cache_control_for(path: &Path) -> &'static str {
    match path.extension().and_then(|ext| ext.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case("html") => "no-cache",
        _ => "public, max-age=31536000, immutable",
    }
}

async fn serve_index(state: &UiRoot) -> Response {
    let index = state.dir.join("index.html");
    serve_file(&index).await
}

fn safe_relative_path(raw: &str) -> Option<PathBuf> {
    let mut relative = PathBuf::new();
    for segment in raw.split('/') {
        match segment {
            "" | "." => {}
            ".." => return None,
            other => {
                if other.contains('\\') || other.contains('\0') {
                    return None;
                }
                relative.push(other);
            }
        }
    }
    Some(relative)
}

fn has_extension(raw: &str) -> bool {
    match raw.rsplit('/').next() {
        Some(last) => last.contains('.'),
        None => false,
    }
}

async fn serve_relative(state: &UiRoot, raw: &str) -> Response {
    let Some(relative) = safe_relative_path(raw) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let candidate = state.dir.join(&relative);
    match tokio::fs::canonicalize(&candidate).await {
        Ok(resolved) if resolved.starts_with(state.dir.as_path()) => {
            match tokio::fs::metadata(&resolved).await {
                Ok(metadata) if metadata.is_file() => serve_file(&resolved).await,
                Ok(_) => spa_fallback_or_404(state, raw).await,
                Err(_) => spa_fallback_or_404(state, raw).await,
            }
        }
        Ok(_) => StatusCode::NOT_FOUND.into_response(),
        Err(_) => spa_fallback_or_404(state, raw).await,
    }
}

async fn spa_fallback_or_404(state: &UiRoot, raw: &str) -> Response {
    if has_extension(raw) {
        StatusCode::NOT_FOUND.into_response()
    } else {
        serve_index(state).await
    }
}

async fn serve_file(path: &Path) -> Response {
    let bytes = match tokio::fs::read(path).await {
        Ok(bytes) => bytes,
        Err(err) => {
            tracing::warn!(path = %path.display(), error = %err, "failed to read ui asset");
            return StatusCode::NOT_FOUND.into_response();
        }
    };
    let mut response = bytes.into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(content_type_for(path)),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control_for(path)),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("html"))
    {
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(UI_CONTENT_SECURITY_POLICY),
        );
        headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
        headers.insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        );
    }
    response
}
