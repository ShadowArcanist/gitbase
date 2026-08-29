use axum::{
    body::Body,
    http::{StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use include_dir::{Dir, include_dir};

static DIST: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/web/dist");

pub async fn serve(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    let file = DIST.get_file(path).or_else(|| DIST.get_file("index.html"));
    match file {
        Some(file) => (
            [(
                header::CONTENT_TYPE,
                mime_guess::from_path(file.path())
                    .first_or_octet_stream()
                    .as_ref(),
            )],
            Body::from(file.contents()),
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}
