use axum::body::Body;
use axum::http::{header, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use rust_embed::RustEmbed;

/// Embedded production Web Console assets built in `web/dist`.
#[derive(RustEmbed)]
#[folder = "../../web/dist"]
struct WebAssets;

/// Serves embedded static assets with MIME detection and SPA fallback to `index.html`.
pub async fn serve_static(uri: Uri) -> Response {
    let raw_path = uri.path().trim_start_matches('/');

    // Unknown API routes return JSON 404 rather than SPA HTML fallback.
    if raw_path.starts_with("api/") || raw_path.starts_with("v1/") || raw_path.starts_with("v1beta/") {
        return (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "application/json")],
            axum::Json(serde_json::json!({ "error": "endpoint not found" })),
        )
            .into_response();
    }

    if !raw_path.is_empty() {
        if let Some(asset) = WebAssets::get(raw_path) {
            let mime = mime_guess::from_path(raw_path).first_or_octet_stream();
            let content_type = if mime.type_() == mime_guess::mime::TEXT
                || mime.type_() == mime_guess::mime::APPLICATION
            {
                format!("{mime}; charset=utf-8")
            } else {
                mime.to_string()
            };
            let immutable = raw_path.starts_with("assets/");
            return build_asset_response(
                StatusCode::OK,
                content_type,
                asset.data.into_owned(),
                immutable,
            );
        }

        // Missing hashed asset files return 404 instead of HTML fallback.
        if raw_path.starts_with("assets/") {
            return (
                StatusCode::NOT_FOUND,
                [(header::CONTENT_TYPE, "application/json")],
                axum::Json(serde_json::json!({ "error": "asset not found" })),
            )
                .into_response();
        }
    }

    // SPA fallback to index.html.
    if let Some(index) = WebAssets::get("index.html") {
        build_asset_response(
            StatusCode::OK,
            "text/html; charset=utf-8".to_string(),
            index.data.into_owned(),
            false,
        )
    } else {
        (
            StatusCode::NOT_FOUND,
            "Web Console assets were not embedded at build time",
        )
            .into_response()
    }
}

fn build_asset_response(
    status: StatusCode,
    content_type: String,
    data: Vec<u8>,
    immutable: bool,
) -> Response {
    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::X_FRAME_OPTIONS, "DENY")
        .header(header::REFERRER_POLICY, "no-referrer");

    if immutable {
        builder = builder.header(header::CACHE_CONTROL, "public, max-age=31536000, immutable");
    } else {
        builder = builder.header(header::CACHE_CONTROL, "no-cache");
    }

    builder
        .body(Body::from(Bytes::from(data)))
        .unwrap_or_else(|_| {
            let mut resp = StatusCode::INTERNAL_SERVER_ERROR.into_response();
            resp.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            );
            resp
        })
}
