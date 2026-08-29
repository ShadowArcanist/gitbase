use crate::{
    app::{ApiError, State},
    store,
};
use axum::{
    Json,
    body::{Body, Bytes},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::{
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub async fn repo_image(
    state: &State,
    repo: &store::Repo,
    method: Method,
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<Response, ApiError> {
    let dir = state.config.data_dir.join("images");
    match method {
        Method::GET => serve(&dir, &repo.image_path).await,
        Method::POST => {
            let (ext, data) = image_part(headers, body)?;
            tokio::fs::create_dir_all(&dir)
                .await
                .map_err(ApiError::internal)?;
            remove_old(&dir, &repo.image_path).await;
            let name = format!("{}-{}.{ext}", repo.id, stamp());
            tokio::fs::write(dir.join(&name), data)
                .await
                .map_err(ApiError::internal)?;
            sqlx::query("UPDATE repos SET image_path=?,updated_at=CURRENT_TIMESTAMP WHERE id=?")
                .bind(&name)
                .bind(repo.id)
                .execute(&state.db)
                .await?;
            Ok(Json(store::repo(&state.db, &repo.slug).await?.unwrap()).into_response())
        }
        Method::DELETE => {
            remove_old(&dir, &repo.image_path).await;
            sqlx::query("UPDATE repos SET image_path='',updated_at=CURRENT_TIMESTAMP WHERE id=?")
                .bind(repo.id)
                .execute(&state.db)
                .await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        _ => Err(ApiError::method_not_allowed()),
    }
}

pub async fn namespace_image(
    state: &State,
    name: &str,
    method: Method,
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<Response, ApiError> {
    let dir = state.config.data_dir.join("namespace-images");
    let namespace = store::namespace(&state.db, name).await?;
    match method {
        Method::GET => serve(&dir, &namespace.image_path).await,
        Method::POST => {
            let (ext, data) = image_part(headers, body)?;
            tokio::fs::create_dir_all(&dir)
                .await
                .map_err(ApiError::internal)?;
            remove_old(&dir, &namespace.image_path).await;
            let file = format!("{}-{}.{}", name.replace('/', "_"), stamp(), ext);
            tokio::fs::write(dir.join(&file), data)
                .await
                .map_err(ApiError::internal)?;
            sqlx::query("INSERT INTO namespaces(name,image_path) VALUES(?,?) ON CONFLICT(name) DO UPDATE SET image_path=excluded.image_path,updated_at=CURRENT_TIMESTAMP").bind(name).bind(&file).execute(&state.db).await?;
            Ok(Json(store::namespace(&state.db, name).await?).into_response())
        }
        Method::DELETE => {
            remove_old(&dir, &namespace.image_path).await;
            sqlx::query(
                "UPDATE namespaces SET image_path='',updated_at=CURRENT_TIMESTAMP WHERE name=?",
            )
            .bind(name)
            .execute(&state.db)
            .await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        _ => Err(ApiError::method_not_allowed()),
    }
}

pub async fn commit_avatar(
    state: &State,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let dir = state.config.data_dir.join("commit-avatar");
    let current: String = sqlx::query_scalar(
        "SELECT COALESCE((SELECT value FROM app_settings WHERE key='commit_avatar'),'')",
    )
    .fetch_one(&state.db)
    .await?;
    match method {
        Method::GET => serve(&dir, &current).await,
        Method::POST => {
            let (ext, data) = image_part(&headers, &body)?;
            tokio::fs::create_dir_all(&dir)
                .await
                .map_err(ApiError::internal)?;
            remove_old(&dir, &current).await;
            let file = format!("commit-avatar-{}.{}", stamp(), ext);
            tokio::fs::write(dir.join(&file), data)
                .await
                .map_err(ApiError::internal)?;
            sqlx::query("INSERT INTO app_settings(key,value,updated_at) VALUES('commit_avatar',?,CURRENT_TIMESTAMP) ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=CURRENT_TIMESTAMP").bind(&file).execute(&state.db).await?;
            Ok(Json(serde_json::json!({"default_branch":setting(state,"default_branch","main").await?,"commit_avatar":file})).into_response())
        }
        Method::DELETE => {
            remove_old(&dir, &current).await;
            sqlx::query("DELETE FROM app_settings WHERE key='commit_avatar'")
                .execute(&state.db)
                .await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        _ => Err(ApiError::method_not_allowed()),
    }
}

async fn setting(state: &State, key: &str, default: &str) -> Result<String, ApiError> {
    Ok(
        sqlx::query_scalar("SELECT COALESCE((SELECT value FROM app_settings WHERE key=?),?)")
            .bind(key)
            .bind(default)
            .fetch_one(&state.db)
            .await?,
    )
}
async fn serve(dir: &Path, name: &str) -> Result<Response, ApiError> {
    if name.is_empty() || name.contains('/') || name.contains("..") {
        return Err(ApiError::not_found("image not found"));
    }
    let path = dir.join(name);
    let data = tokio::fs::read(&path)
        .await
        .map_err(|_| ApiError::not_found("image not found"))?;
    let content = mime_guess::from_path(path)
        .first_or_octet_stream()
        .to_string();
    Ok((
        [
            (header::CONTENT_TYPE, content),
            (header::CACHE_CONTROL, "private, max-age=300".into()),
        ],
        Body::from(data),
    )
        .into_response())
}
async fn remove_old(dir: &Path, name: &str) {
    if !name.is_empty() && !name.contains('/') && !name.contains("..") {
        let _ = tokio::fs::remove_file(dir.join(name)).await;
    }
}
fn image_part(headers: &HeaderMap, body: &Bytes) -> Result<(&'static str, Vec<u8>), ApiError> {
    if body.len() > 8 * 1024 * 1024 {
        return Err(ApiError::bad_request("image too large"));
    }
    let content = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let boundary = content
        .split("boundary=")
        .nth(1)
        .map(|v| v.trim_matches('"'))
        .ok_or_else(|| ApiError::bad_request("multipart boundary required"))?;
    let marker = format!("--{boundary}");
    let mut chosen = None;
    for part in body.split(|byte| *byte == b'\n') {
        let _ = part;
    }
    let raw = body.as_ref();
    for section in split_bytes(raw, marker.as_bytes()) {
        let Some(header_end) = find(section, b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&section[..header_end]);
        if !head.contains("name=\"image\"") {
            continue;
        }
        let filename = head
            .split("filename=\"")
            .nth(1)
            .and_then(|v| v.split('"').next())
            .unwrap_or("");
        let ext = PathBuf::from(filename)
            .extension()
            .and_then(|v| v.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let valid = match ext.as_str() {
            "png" => "png",
            "jpg" => "jpg",
            "jpeg" => "jpeg",
            "webp" => "webp",
            "gif" => "gif",
            _ => return Err(ApiError::bad_request("unsupported image type")),
        };
        let mut data = section[header_end + 4..].to_vec();
        while data.ends_with(b"\r\n") {
            data.truncate(data.len() - 2);
        }
        chosen = Some((valid, data));
        break;
    }
    chosen.ok_or_else(|| ApiError::bad_request("image field required"))
}
fn split_bytes<'a>(data: &'a [u8], needle: &[u8]) -> Vec<&'a [u8]> {
    let mut out = Vec::new();
    let mut start = 0;
    while let Some(pos) = find(&data[start..], needle) {
        out.push(&data[start..start + pos]);
        start += pos + needle.len();
    }
    out.push(&data[start..]);
    out
}
fn find(data: &[u8], needle: &[u8]) -> Option<usize> {
    data.windows(needle.len()).position(|v| v == needle)
}
fn stamp() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}
