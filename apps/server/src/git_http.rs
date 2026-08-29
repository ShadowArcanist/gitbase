use crate::{app::State, git, store};
use axum::{
    body::{Body, Bytes},
    extract::{Path, State as AppState},
    http::{HeaderMap, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use flate2::read::GzDecoder;
use std::{
    io::Read,
    path::{Path as FsPath, PathBuf},
};
use tokio::process::Command;

pub async fn handle(
    AppState(state): AppState<State>,
    Path(path): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    match handle_inner(state, path, method, uri, headers, body).await {
        Ok(response) => response,
        Err((status, message)) => (status, message).into_response(),
    }
}

type HttpError = (StatusCode, String);

async fn handle_inner(
    state: State,
    path: String,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, HttpError> {
    let git_marker = path.find(".git").ok_or_else(not_found)?;
    let slug = path[..git_marker].trim_matches('/');
    let suffix = &path[git_marker + 4..];
    let repo = state.config.repo_dir.join(format!("{slug}.git"));
    if !repo.is_dir() {
        return Err((
            StatusCode::NOT_FOUND,
            format!("repository not found: {slug}"),
        ));
    }
    let _ = git::run(&repo, &["config", "http.receivepack", "true"]).await;
    let _ = git::run(&repo, &["config", "http.uploadpack", "true"]).await;

    if method == Method::GET && suffix == "/info/refs" {
        let service = uri
            .query()
            .and_then(|query| {
                query
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("service=git-"))
            })
            .ok_or_else(not_found)?;
        if service != "upload-pack" && service != "receive-pack" {
            return Err(not_found());
        }
        let refs = service_command(
            &repo,
            service,
            &["--stateless-rpc", "--advertise-refs", "."],
            &[],
        )
        .await?;
        let heading = format!("# service=git-{service}\n");
        let mut data = format!("{:04x}{heading}0000", heading.len() + 4).into_bytes();
        data.extend(refs);
        return Ok((
            [
                (
                    header::CONTENT_TYPE,
                    format!("application/x-git-{service}-advertisement"),
                ),
                (header::CACHE_CONTROL, "no-cache".into()),
            ],
            Body::from(data),
        )
            .into_response());
    }

    let service = match (method, suffix) {
        (Method::POST, "/git-upload-pack") => "upload-pack",
        (Method::POST, "/git-receive-pack") => "receive-pack",
        (Method::GET, "/HEAD") => return serve_file(repo.join("HEAD"), "text/plain").await,
        (Method::GET, value) if value.starts_with("/objects/") => {
            let relative = value.trim_start_matches('/');
            if relative.split('/').any(|part| part == "..") {
                return Err(not_found());
            }
            let content_type = if relative.ends_with(".pack") {
                "application/x-git-packed-objects"
            } else if relative.ends_with(".idx") {
                "application/x-git-packed-objects-toc"
            } else {
                "application/x-git-loose-object"
            };
            return serve_file(repo.join(relative), content_type).await;
        }
        _ => return Err(not_found()),
    };
    let expected = format!("application/x-git-{service}-request");
    if headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        != Some(&expected)
    {
        return Err((StatusCode::BAD_REQUEST, "invalid content type".into()));
    }
    let input = if headers
        .get(header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        == Some("gzip")
    {
        let mut decoder = GzDecoder::new(body.as_ref());
        let mut decoded = Vec::new();
        decoder.read_to_end(&mut decoded).map_err(internal)?;
        decoded
    } else {
        body.to_vec()
    };
    let output = service_command(
        &repo,
        service,
        &["--stateless-rpc", repo.to_string_lossy().as_ref()],
        &input,
    )
    .await?;
    if service == "receive-pack" {
        sync_after_push(&state, slug, &repo).await;
    }
    Ok((
        [(
            header::CONTENT_TYPE,
            format!("application/x-git-{service}-result"),
        )],
        Body::from(output),
    )
        .into_response())
}

async fn service_command(
    repo: &FsPath,
    service: &str,
    args: &[&str],
    input: &[u8],
) -> Result<Vec<u8>, HttpError> {
    use tokio::io::AsyncWriteExt;
    let mut child = Command::new("git")
        .arg(service)
        .args(args)
        .current_dir(repo)
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "safe.directory")
        .env("GIT_CONFIG_VALUE_0", "*")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(internal)?;
    if !input.is_empty() {
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(input)
            .await
            .map_err(internal)?;
    }
    drop(child.stdin.take());
    let output = child.wait_with_output().await.map_err(internal)?;
    if !output.status.success() {
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ));
    }
    Ok(output.stdout)
}

async fn sync_after_push(state: &State, slug: &str, repo_dir: &FsPath) {
    let Ok(branches) = git::refs(repo_dir, "refs/heads/", false).await else {
        return;
    };
    let Some(repo) = store::repo(&state.db, slug).await.ok().flatten() else {
        return;
    };
    let names: Vec<_> = branches.iter().map(|branch| branch.name()).collect();
    let chosen = if names.contains(&repo.default_branch.as_str()) {
        repo.default_branch
    } else {
        ["main", "master", "trunk", "develop"]
            .into_iter()
            .find(|candidate| names.contains(candidate))
            .or_else(|| names.first().copied())
            .unwrap_or_default()
            .to_owned()
    };
    if !chosen.is_empty() {
        let _ = git::run(
            repo_dir,
            &["symbolic-ref", "HEAD", &format!("refs/heads/{chosen}")],
        )
        .await;
        let _ = sqlx::query("UPDATE repos SET default_branch = ? WHERE id = ?")
            .bind(chosen)
            .bind(repo.id)
            .execute(&state.db)
            .await;
    }
    crate::system::update_repo_size(&state.db, repo.id, repo_dir.to_path_buf()).await;
}

async fn serve_file(path: PathBuf, content_type: &'static str) -> Result<Response, HttpError> {
    let data = tokio::fs::read(path).await.map_err(|_| not_found())?;
    Ok(([(header::CONTENT_TYPE, content_type)], Body::from(data)).into_response())
}

fn not_found() -> HttpError {
    (StatusCode::NOT_FOUND, "not found".into())
}
fn internal(error: impl std::fmt::Display) -> HttpError {
    (StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
}
