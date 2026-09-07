use axum::{
    body::Body,
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use include_dir::{Dir, include_dir};

static DIST: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/web/dist");

pub async fn serve(uri: Uri, headers: HeaderMap) -> Response {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    let asset = path.starts_with("assets/");
    let file = DIST.get_file(path).or_else(|| {
        if asset {
            None
        } else {
            DIST.get_file("index.html")
        }
    });
    let cache_control = if asset {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    match file {
        Some(file) => {
            // Asset filenames are content-hashed by Vite, so their path is a stable validator.
            let etag = format!("\"{}\"", file.path().display());
            if asset
                && headers
                    .get(header::IF_NONE_MATCH)
                    .is_some_and(|value| value == etag.as_str())
            {
                return (
                    StatusCode::NOT_MODIFIED,
                    [
                        (header::CACHE_CONTROL, cache_control),
                        (header::ETAG, etag.as_str()),
                    ],
                )
                    .into_response();
            }
            let mut response = (
                [
                    (
                        header::CONTENT_TYPE,
                        mime_guess::from_path(file.path())
                            .first_or_octet_stream()
                            .as_ref(),
                    ),
                    (header::CACHE_CONTROL, cache_control),
                ],
                Body::from(file.contents()),
            )
                .into_response();
            if asset {
                response
                    .headers_mut()
                    .insert(header::ETAG, etag.parse().unwrap());
            }
            response
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn missing_asset_is_not_cached_html() {
        let response = serve("/assets/missing.js".parse().unwrap(), HeaderMap::new()).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(!response.headers().contains_key(header::CACHE_CONTROL));
    }

    #[tokio::test]
    async fn embedded_assets_support_immutable_cache_and_revalidation() {
        let Some(file) = DIST
            .get_dir("assets")
            .and_then(|assets| assets.files().next())
        else {
            // Source-only checkouts do not have a built frontend.
            return;
        };
        let uri: Uri = format!("/{}", file.path().display()).parse().unwrap();
        let response = serve(uri.clone(), HeaderMap::new()).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );
        let mut headers = HeaderMap::new();
        headers.insert(
            header::IF_NONE_MATCH,
            response.headers()[header::ETAG].clone(),
        );
        assert_eq!(serve(uri, headers).await.status(), StatusCode::NOT_MODIFIED);
    }

    #[tokio::test]
    async fn spa_routes_revalidate_html() {
        if DIST.get_file("index.html").is_none() {
            return;
        }
        let response = serve("/repos/test/repo".parse().unwrap(), HeaderMap::new()).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-cache");
    }
}
