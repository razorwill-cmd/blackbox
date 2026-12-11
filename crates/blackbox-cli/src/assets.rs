use axum::{
    body::{Body, Bytes},
    http::{StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "../blackbox-ui/dist/"]
struct Ui;

pub async fn serve(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    // Only public Trunk assets are served. The dist folder also has a lockfile.
    let content_type = match path.rsplit('.').next() {
        Some("html") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("wasm") => "application/wasm",
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let Some(asset) = Ui::get(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let cache = if path == "index.html" {
        "no-cache"
    } else {
        "public, max-age=31536000, immutable"
    };
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, cache),
        ],
        Body::from(Bytes::from_owner(asset.data)),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn embedded_trunk_entry_point_and_its_assets_are_servable() {
        let index = serve(Uri::from_static("/")).await;
        assert_eq!(index.status(), StatusCode::OK);
        assert_eq!(index.headers()[header::CACHE_CONTROL], "no-cache");
        let bytes = axum::body::to_bytes(index.into_body(), usize::MAX)
            .await
            .unwrap();
        let html = std::str::from_utf8(&bytes).unwrap();
        for (extension, mime) in [
            (".wasm", "application/wasm"),
            (".js", "text/javascript; charset=utf-8"),
            (".css", "text/css; charset=utf-8"),
        ] {
            let asset = Ui::iter()
                .find(|p| p.ends_with(extension) && html.contains(p.as_ref()))
                .expect("linked Trunk asset");
            let response = serve(format!("/{asset}").parse().unwrap()).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[header::CONTENT_TYPE], mime);
        }
        assert_eq!(
            serve(Uri::from_static("/.trunk-lock")).await.status(),
            StatusCode::NOT_FOUND
        );
    }
}
