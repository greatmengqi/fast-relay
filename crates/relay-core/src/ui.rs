//! Embedded Director NOC console served from the single `fast-relay` binary.

use axum::Router;
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;

const INDEX_HTML: &[u8] = include_bytes!("../../../web/dist/index.html");
const APP_JS: &[u8] = include_bytes!("../../../web/dist/assets/app.js");
const APP_CSS: &[u8] = include_bytes!("../../../web/dist/assets/app.css");

/// Built frontend routes for `/ui` (and `/` redirect), embedded at compile time.
pub fn ui_routes<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/", get(redirect_to_ui))
        .route("/ui", get(ui_index))
        .route("/ui/", get(ui_index))
        .route("/ui/assets/app.js", get(ui_script))
        .route("/ui/assets/app.css", get(ui_stylesheet))
}

fn static_response(body: &'static [u8], content_type: &'static str) -> Response {
    let mut response = body.into_response();
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

async fn redirect_to_ui() -> Redirect {
    Redirect::to("/ui")
}

async fn ui_index() -> Response {
    static_response(INDEX_HTML, "text/html; charset=utf-8")
}

async fn ui_script() -> Response {
    static_response(APP_JS, "text/javascript; charset=utf-8")
}

async fn ui_stylesheet() -> Response {
    static_response(APP_CSS, "text/css; charset=utf-8")
}
