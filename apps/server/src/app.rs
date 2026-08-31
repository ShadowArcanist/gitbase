use crate::{config::Config, git, store};
use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Path, Query, State as AppState},
    http::{HeaderMap, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::SqlitePool;
use std::collections::HashMap;
use tower_http::cors::{Any, CorsLayer};

#[derive(Clone)]
pub struct State {
    pub db: SqlitePool,
    pub config: Config,
    pub ssh_fingerprint: String,
}

#[derive(Serialize)]
struct Health {
    ok: bool,
    time: DateTime<Utc>,
}

pub fn router(state: State) -> Router {
    Router::new()
        .route("/git/{*path}", axum::routing::any(crate::git_http::handle))
        .route("/api/health", get(health))
        .route("/api/stats", get(stats))
        .route("/api/activity", get(activity))
        .route("/api/settings", get(settings).patch(patch_settings))
        .route(
            "/api/settings/commit-avatar",
            axum::routing::any(commit_avatar),
        )
        .route("/api/repos", get(list_repos).post(create_repo))
        .route("/api/repos/{*path}", axum::routing::any(repo_path))
        .route(
            "/api/namespaces",
            get(list_namespaces).post(create_namespace),
        )
        .route(
            "/api/namespaces/{*name}",
            axum::routing::any(namespace_path),
        )
        .route("/api/ssh/status", get(ssh_status))
        .route("/api/ssh/keys", get(list_ssh_keys).post(add_ssh_key))
        .route("/api/ssh/keys/{id}", axum::routing::delete(delete_ssh_key))
        .fallback(crate::web::serve)
        .layer(middleware::from_fn(log_request))
        .layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods(Any)
                .allow_headers(Any),
        )
        .layer(DefaultBodyLimit::disable())
        .with_state(state)
}

async fn log_request(request: axum::extract::Request, next: Next) -> Response {
    let method = request.method().clone();
    let uri = request.uri().clone();
    let started = std::time::Instant::now();
    let response = next.run(request).await;
    tracing::info!(
        "{method} {uri} {} {}ms",
        response.status().as_u16(),
        started.elapsed().as_millis()
    );
    response
}

async fn health() -> Json<Health> {
    Json(Health {
        ok: true,
        time: Utc::now(),
    })
}

#[derive(Serialize)]
struct Stats {
    repo_count: i64,
    namespace_count: i64,
    disk_used: i64,
    disk_total: i64,
    ram_used: i64,
    ram_total: i64,
}

async fn stats(AppState(state): AppState<State>) -> Result<Json<Stats>, ApiError> {
    let (repo_count, disk_used): (i64, i64) =
        sqlx::query_as("SELECT COUNT(*), COALESCE(SUM(size_bytes), 0) FROM repos")
            .fetch_one(&state.db)
            .await?;
    let namespace_count = sqlx::query_scalar("SELECT COUNT(*) FROM namespaces")
        .fetch_one(&state.db)
        .await?;
    let (disk_used, disk_total, ram_used, ram_total) = crate::system::usage(
        state.config.data_dir.clone(),
        state.config.repo_dir.clone(),
        disk_used,
    )
    .await;
    Ok(Json(Stats {
        repo_count,
        namespace_count,
        disk_used,
        disk_total,
        ram_used,
        ram_total,
    }))
}

async fn activity(AppState(state): AppState<State>) -> Result<Json<Vec<store::Event>>, ApiError> {
    Ok(Json(store::events(&state.db, 10).await?))
}

#[derive(Serialize)]
struct Settings {
    default_branch: String,
    commit_avatar: String,
}

async fn current_settings(db: &SqlitePool) -> Result<Settings, sqlx::Error> {
    let values: HashMap<String, String> = sqlx::query_as("SELECT key, value FROM app_settings")
        .fetch_all(db)
        .await?
        .into_iter()
        .collect();
    Ok(Settings {
        default_branch: values
            .get("default_branch")
            .filter(|v| !v.is_empty())
            .cloned()
            .unwrap_or_else(|| "main".into()),
        commit_avatar: values.get("commit_avatar").cloned().unwrap_or_default(),
    })
}

async fn settings(AppState(state): AppState<State>) -> Result<Json<Settings>, ApiError> {
    Ok(Json(current_settings(&state.db).await?))
}

#[derive(Deserialize)]
struct SettingsPatch {
    default_branch: Option<String>,
}

async fn patch_settings(
    AppState(state): AppState<State>,
    Json(patch): Json<SettingsPatch>,
) -> Result<Json<Settings>, ApiError> {
    if let Some(branch) = patch.default_branch {
        let branch = branch.trim();
        if branch.is_empty() {
            return Err(ApiError::bad_request("default_branch required"));
        }
        sqlx::query(
            "INSERT INTO app_settings (key, value, updated_at) VALUES ('default_branch', ?, CURRENT_TIMESTAMP) ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = CURRENT_TIMESTAMP",
        )
        .bind(branch)
        .execute(&state.db)
        .await?;
    }
    Ok(Json(current_settings(&state.db).await?))
}

#[derive(Default, Deserialize)]
struct RepoQuery {
    q: Option<String>,
    namespace: Option<String>,
}

async fn list_repos(
    AppState(state): AppState<State>,
    Query(query): Query<RepoQuery>,
) -> Result<Json<Vec<store::Repo>>, ApiError> {
    Ok(Json(
        store::repos(
            &state.db,
            query.q.as_deref().unwrap_or_default(),
            query.namespace.as_deref().unwrap_or_default(),
        )
        .await?,
    ))
}

async fn list_namespaces(
    AppState(state): AppState<State>,
) -> Result<Json<Vec<store::NamespaceSummary>>, ApiError> {
    Ok(Json(store::namespaces(&state.db).await?))
}

async fn namespace_path(
    AppState(state): AppState<State>,
    Path(path): Path<String>,
    method: Method,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let (name, action) = if let Some(name) = path.strip_suffix("/repos") {
        (name, "repos")
    } else if let Some(name) = path.strip_suffix("/image") {
        (name, "image")
    } else {
        (&*path, "")
    };
    if action == "image" {
        return crate::media::namespace_image(&state, name, method, &headers, &body).await;
    }
    if action == "repos" {
        if method != Method::GET {
            return Err(ApiError::method_not_allowed());
        }
        return Ok(Json(store::repos(&state.db, "", name).await?).into_response());
    }
    match method {
        Method::GET => Ok(Json(store::namespace(&state.db, name).await?).into_response()),
        Method::PATCH => {
            let patch: NamespacePatch = serde_json::from_slice(&body)
                .map_err(|error| ApiError::bad_request(error.to_string()))?;
            let new_name = patch
                .name
                .as_deref()
                .filter(|v| !v.is_empty())
                .unwrap_or(name)
                .trim_matches('/')
                .to_owned();
            if new_name != name {
                let old = state.config.repo_dir.join(name);
                let new = state.config.repo_dir.join(&new_name);
                if old.exists() {
                    tokio::fs::create_dir_all(new.parent().unwrap())
                        .await
                        .map_err(ApiError::internal)?;
                    tokio::fs::rename(old, new)
                        .await
                        .map_err(ApiError::internal)?;
                }
                sqlx::query("UPDATE repos SET namespace = ? || substr(namespace, length(?) + 1), slug = ? || substr(slug, length(?) + 1), updated_at=CURRENT_TIMESTAMP WHERE namespace=? OR namespace LIKE ?")
                    .bind(&new_name).bind(name).bind(&new_name).bind(name).bind(name).bind(format!("{name}/%"))
                    .execute(&state.db).await?;
                sqlx::query(
                    "UPDATE namespaces SET name=?, updated_at=CURRENT_TIMESTAMP WHERE name=?",
                )
                .bind(&new_name)
                .bind(name)
                .execute(&state.db)
                .await?;
            }
            if let Some(description) = patch.description {
                sqlx::query("INSERT INTO namespaces(name, description) VALUES (?, ?) ON CONFLICT(name) DO UPDATE SET description=excluded.description, updated_at=CURRENT_TIMESTAMP")
                    .bind(&new_name).bind(description).execute(&state.db).await?;
            }
            let _ = store::record_event(
                &state.db,
                "namespace.updated",
                "namespace",
                &new_name,
                "Namespace updated",
            )
            .await;
            Ok(Json(store::namespace(&state.db, &new_name).await?).into_response())
        }
        Method::DELETE => {
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM repos WHERE namespace=? OR namespace LIKE ?",
            )
            .bind(name)
            .bind(format!("{name}/%"))
            .fetch_one(&state.db)
            .await?;
            if count > 0 {
                return Err(ApiError::bad_request("namespace is not empty"));
            }
            sqlx::query("DELETE FROM namespaces WHERE name=?")
                .bind(name)
                .execute(&state.db)
                .await?;
            let _ = store::record_event(
                &state.db,
                "namespace.deleted",
                "namespace",
                name,
                "Namespace deleted",
            )
            .await;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        _ => Err(ApiError::method_not_allowed()),
    }
}

#[derive(Deserialize)]
struct NamespacePatch {
    name: Option<String>,
    description: Option<String>,
}
#[derive(Deserialize)]
struct CreateNamespace {
    name: String,
    description: Option<String>,
}
async fn create_namespace(
    AppState(state): AppState<State>,
    Json(request): Json<CreateNamespace>,
) -> Result<(StatusCode, Json<store::Namespace>), ApiError> {
    let name = request.name.trim().trim_matches('/').to_ascii_lowercase();
    if name.is_empty() {
        return Err(ApiError::bad_request("name required"));
    }
    sqlx::query(
        "INSERT INTO namespaces(name, description) VALUES (?, ?) ON CONFLICT(name) DO NOTHING",
    )
    .bind(&name)
    .bind(request.description.unwrap_or_default())
    .execute(&state.db)
    .await?;
    let _ = store::record_event(
        &state.db,
        "namespace.created",
        "namespace",
        &name,
        "Namespace created",
    )
    .await;
    Ok((
        StatusCode::CREATED,
        Json(store::namespace(&state.db, &name).await?),
    ))
}

async fn commit_avatar(
    AppState(state): AppState<State>,
    method: Method,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    crate::media::commit_avatar(&state, method, headers, body).await
}

#[derive(Serialize)]
struct SshStatus {
    enabled: bool,
    port: u16,
    host_fingerprint: String,
    public_url: String,
}

async fn ssh_status(AppState(state): AppState<State>) -> Json<SshStatus> {
    Json(SshStatus {
        enabled: state.config.ssh_enabled,
        port: state.config.ssh_port,
        host_fingerprint: state.ssh_fingerprint,
        public_url: state.config.public_url,
    })
}

async fn list_ssh_keys(
    AppState(state): AppState<State>,
) -> Result<Json<Vec<store::SshKey>>, ApiError> {
    Ok(Json(store::ssh_keys(&state.db).await?))
}

#[derive(Deserialize)]
struct AddSshKey {
    name: String,
    public_key: String,
}
async fn add_ssh_key(
    AppState(state): AppState<State>,
    Json(request): Json<AddSshKey>,
) -> Result<(StatusCode, Json<store::SshKey>), ApiError> {
    if request.name.trim().is_empty() {
        return Err(ApiError::bad_request("name required"));
    }
    let (public_key, fingerprint) = crate::ssh::parse_public_key(&request.public_key)?;
    let result = sqlx::query("INSERT INTO ssh_keys(name,fingerprint,public_key) VALUES(?,?,?)")
        .bind(request.name.trim())
        .bind(&fingerprint)
        .bind(public_key)
        .execute(&state.db)
        .await
        .map_err(|error| {
            if error.to_string().contains("UNIQUE") {
                ApiError::conflict("key already exists")
            } else {
                error.into()
            }
        })?;
    let key = sqlx::query_as("SELECT id,name,fingerprint,created_at FROM ssh_keys WHERE id=?")
        .bind(result.last_insert_rowid())
        .fetch_one(&state.db)
        .await?;
    Ok((StatusCode::CREATED, Json(key)))
}
async fn delete_ssh_key(
    AppState(state): AppState<State>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    sqlx::query("DELETE FROM ssh_keys WHERE id=?")
        .bind(id)
        .execute(&state.db)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn repo_path(
    AppState(state): AppState<State>,
    Path(path): Path<String>,
    Query(query): Query<GitQuery>,
    method: Method,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    let actions = [
        "branches",
        "tags",
        "commit-count",
        "commits",
        "diff",
        "tree-meta",
        "tree",
        "blob",
        "raw",
        "readme",
        "image",
        "labels",
        "issues",
        "pulls",
    ];
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    let action_index = parts.iter().position(|part| actions.contains(part));
    let (slug, action, tail) = match action_index {
        Some(index) => (parts[..index].join("/"), parts[index], &parts[index + 1..]),
        None => (path.trim_matches('/').to_owned(), "", &[][..]),
    };
    let repo = store::repo(&state.db, &slug)
        .await?
        .ok_or_else(|| ApiError::not_found("repository not found"))?;
    if action.is_empty() {
        return match method {
            Method::GET => Ok(Json(repo).into_response()),
            Method::PATCH => patch_repo(&state, repo, &body).await,
            Method::DELETE => delete_repo(&state, repo).await,
            _ => Err(ApiError::method_not_allowed()),
        };
    }
    if action == "branches" && method == Method::POST {
        return create_branch(&state, &repo, &body).await;
    }
    if action == "branches" && method == Method::DELETE && !tail.is_empty() {
        return delete_branch(&state, &repo, &tail.join("/")).await;
    }
    if action == "image" {
        return crate::media::repo_image(&state, &repo, method, &headers, &body).await;
    }
    if ["labels", "issues", "pulls"].contains(&action) {
        return crate::collaboration::handle(
            &state,
            &repo,
            action,
            tail,
            method,
            body,
            query.state.as_deref(),
        )
        .await;
    }
    if method != Method::GET {
        return Err(ApiError::method_not_allowed());
    }
    let repo_dir = state.config.repo_dir.join(format!("{}.git", repo.slug));
    let rev = query
        .rev
        .as_deref()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| {
            if repo.default_branch.is_empty() {
                "HEAD"
            } else {
                &repo.default_branch
            }
        });
    let path = query.path.as_deref().unwrap_or_default();
    match action {
        "branches" => {
            let branches = git::refs(&repo_dir, "refs/heads/", false).await?;
            let head = git::head(&repo_dir).await;
            Ok(Json(json!({ "branches": branches, "head": head, "default_branch": repo.default_branch })).into_response())
        }
        "tags" => Ok(Json(git::refs(&repo_dir, "refs/tags/", true).await?).into_response()),
        "commit-count" => Ok(Json(
            json!({ "count": git::commit_count(&repo_dir, rev).await.unwrap_or(0) }),
        )
        .into_response()),
        "commits" if tail.is_empty() => Ok(Json(
            git::commits(&repo_dir, rev, query.limit.unwrap_or(50), path)
                .await
                .unwrap_or_default(),
        )
        .into_response()),
        "commits" if tail.len() == 1 => {
            let (commit, patch) = git::show(&repo_dir, tail[0]).await?;
            Ok(Json(json!({"commit":commit,"patch":patch})).into_response())
        }
        "diff" => {
            let sha = query
                .sha
                .as_deref()
                .ok_or_else(|| ApiError::bad_request("sha required"))?;
            Ok(Json(json!({"sha":sha,"patch":git::diff(&repo_dir,sha).await?})).into_response())
        }
        "tree-meta" => Ok(Json(
            json!({"path":path,"rev":rev,"meta":git::tree_meta(&repo_dir,rev,path).await?}),
        )
        .into_response()),
        "tree" => {
            let entries = git::tree(&repo_dir, rev, path).await?;
            if entries.is_empty() && !path.is_empty() {
                let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
                if let Some(entry) = git::tree(&repo_dir, rev, parent)
                    .await?
                    .into_iter()
                    .find(|entry| entry.name == name && entry.kind == "blob")
                {
                    return Ok(Json(json!({
                        "path": path, "rev": rev, "kind": "blob", "entry": entry
                    }))
                    .into_response());
                }
            }
            Ok(
                Json(json!({ "path": path, "rev": rev, "kind": "tree", "entries": entries }))
                    .into_response(),
            )
        }
        "blob" | "raw" => {
            let (sha, size, data, truncated) =
                git::blob(&repo_dir, rev, path, state.config.max_blob_bytes as usize).await?;
            if action == "raw" {
                let content_type = mime_guess::from_path(path)
                    .first_or_octet_stream()
                    .to_string();
                return Ok((
                    [(axum::http::header::CONTENT_TYPE, content_type)],
                    Body::from(data),
                )
                    .into_response());
            }
            let binary = git::is_binary(&data);
            let content = (!binary).then(|| String::from_utf8_lossy(&data).into_owned());
            Ok(Json(json!({
                "path": path, "rev": rev, "sha": sha, "size": size,
                "truncated": truncated, "binary": binary, "content": content
            }))
            .into_response())
        }
        "readme" => {
            for name in [
                "README.md",
                "README.markdown",
                "README.txt",
                "README.rst",
                "README",
                "readme.md",
                "readme.txt",
                "readme",
            ] {
                if let Ok((_sha, size, data, truncated)) =
                    git::blob(&repo_dir, rev, name, state.config.max_blob_bytes as usize).await
                {
                    return Ok(Json(json!({
                        "exists": true, "path": name,
                        "content": String::from_utf8_lossy(&data),
                        "truncated": truncated, "size": size
                    }))
                    .into_response());
                }
            }
            Ok(Json(json!({ "exists": false })).into_response())
        }
        _ => Err(ApiError::not_found("repository route not found")),
    }
}

#[derive(Deserialize)]
struct CreateRepo {
    namespace: Option<String>,
    name: String,
    description: Option<String>,
    default_branch: Option<String>,
    import_url: Option<String>,
    import_token: Option<String>,
}

async fn create_repo(
    AppState(state): AppState<State>,
    Json(request): Json<CreateRepo>,
) -> Result<(StatusCode, Json<store::Repo>), ApiError> {
    let namespace = request
        .namespace
        .unwrap_or_default()
        .trim_matches('/')
        .to_owned();
    if namespace.is_empty() || request.name.trim().is_empty() {
        return Err(ApiError::bad_request("namespace and name required"));
    }
    let name = slug::slugify(request.name.trim());
    let namespace = namespace
        .split('/')
        .map(slug::slugify)
        .collect::<Vec<_>>()
        .join("/");
    let slug = format!("{namespace}/{name}");
    let branch = match request.default_branch.filter(|value| !value.is_empty()) {
        Some(branch) => branch,
        None => sqlx::query_scalar(
            "SELECT COALESCE((SELECT value FROM app_settings WHERE key='default_branch'), 'main')",
        )
        .fetch_one(&state.db)
        .await?,
    };
    if store::repo(&state.db, &slug).await?.is_some() {
        return Err(ApiError::conflict("repository already exists"));
    }
    let repo_dir = state.config.repo_dir.join(format!("{slug}.git"));
    if repo_dir.exists() {
        return Err(ApiError::conflict("repo path already exists"));
    }
    tokio::fs::create_dir_all(repo_dir.parent().unwrap())
        .await
        .map_err(ApiError::internal)?;
    if let Some(url) = request.import_url.filter(|v| !v.trim().is_empty()) {
        let clone_url = if let Some(token) = request.import_token.filter(|v| !v.is_empty()) {
            url.strip_prefix("https://")
                .map(|rest| format!("https://x-access-token:{token}@{rest}"))
                .unwrap_or(url)
        } else {
            url
        };
        git::run_plain(&[
            "clone",
            "--bare",
            &clone_url,
            repo_dir.to_string_lossy().as_ref(),
        ])
        .await?;
    } else {
        git::run_plain(&["init", "--bare", repo_dir.to_string_lossy().as_ref()]).await?;
    }
    let _ = git::run(&repo_dir, &["config", "http.receivepack", "true"]).await;
    let _ = git::run(&repo_dir, &["config", "http.uploadpack", "true"]).await;
    let actual_branch = {
        let head = git::head(&repo_dir).await;
        if head.is_empty() { branch } else { head }
    };
    let _ = git::run(
        &repo_dir,
        &[
            "symbolic-ref",
            "HEAD",
            &format!("refs/heads/{actual_branch}"),
        ],
    )
    .await;
    let created = match store::create_repo(
        &state.db,
        &slug,
        &namespace,
        &name,
        request.description.as_deref().unwrap_or_default(),
        &actual_branch,
    )
    .await
    {
        Ok(repo) => repo,
        Err(error) => {
            let _ = tokio::fs::remove_dir_all(&repo_dir).await;
            return Err(error.into());
        }
    };
    let _ = store::record_event(
        &state.db,
        "repo.created",
        "repo",
        &slug,
        "Repository created",
    )
    .await;
    Ok((StatusCode::CREATED, Json(created)))
}

#[derive(Deserialize)]
struct RepoPatch {
    description: Option<String>,
    default_branch: Option<String>,
    namespace: Option<String>,
    name: Option<String>,
}

async fn patch_repo(state: &State, repo: store::Repo, body: &[u8]) -> Result<Response, ApiError> {
    let patch: RepoPatch =
        serde_json::from_slice(body).map_err(|error| ApiError::bad_request(error.to_string()))?;
    let new_namespace = patch.namespace.as_deref().unwrap_or(&repo.namespace);
    let new_name = patch.name.as_deref().unwrap_or(&repo.name);
    let new_slug = format!(
        "{}/{}",
        new_namespace
            .trim_matches('/')
            .split('/')
            .map(slug::slugify)
            .collect::<Vec<_>>()
            .join("/"),
        slug::slugify(new_name)
    );
    let mut repo_dir = state.config.repo_dir.join(format!("{}.git", repo.slug));
    if new_slug != repo.slug {
        let target = state.config.repo_dir.join(format!("{new_slug}.git"));
        if target.exists() {
            return Err(ApiError::conflict("target path exists"));
        }
        tokio::fs::create_dir_all(target.parent().unwrap())
            .await
            .map_err(ApiError::internal)?;
        tokio::fs::rename(&repo_dir, &target)
            .await
            .map_err(ApiError::internal)?;
        repo_dir = target;
    }
    let branch = patch
        .default_branch
        .as_deref()
        .unwrap_or(&repo.default_branch);
    if branch != repo.default_branch {
        git::run(
            &repo_dir,
            &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
        )
        .await?;
    }
    sqlx::query("UPDATE repos SET slug=?, namespace=?, name=?, description=?, default_branch=?, updated_at=CURRENT_TIMESTAMP WHERE id=?")
        .bind(&new_slug).bind(new_namespace).bind(new_name)
        .bind(patch.description.as_deref().unwrap_or(&repo.description)).bind(branch).bind(repo.id)
        .execute(&state.db).await?;
    let updated = store::repo(&state.db, &new_slug).await?.unwrap();
    let _ = store::record_event(
        &state.db,
        "repo.updated",
        "repo",
        &new_slug,
        if new_slug == repo.slug {
            "Repository updated"
        } else {
            "Repository renamed"
        },
    )
    .await;
    Ok(Json(updated).into_response())
}

async fn delete_repo(state: &State, repo: store::Repo) -> Result<Response, ApiError> {
    tokio::fs::remove_dir_all(state.config.repo_dir.join(format!("{}.git", repo.slug)))
        .await
        .map_err(ApiError::internal)?;
    sqlx::query("DELETE FROM repos WHERE id=?")
        .bind(repo.id)
        .execute(&state.db)
        .await?;
    let _ = store::record_event(
        &state.db,
        "repo.deleted",
        "repo",
        &repo.slug,
        "Repository deleted",
    )
    .await;
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(Deserialize)]
struct BranchRequest {
    name: String,
    source: Option<String>,
}
async fn create_branch(
    state: &State,
    repo: &store::Repo,
    body: &[u8],
) -> Result<Response, ApiError> {
    let request: BranchRequest =
        serde_json::from_slice(body).map_err(|error| ApiError::bad_request(error.to_string()))?;
    if request.name.trim().is_empty() {
        return Err(ApiError::bad_request("name required"));
    }
    let source = request.source.filter(|v| !v.is_empty()).unwrap_or_else(|| {
        if repo.default_branch.is_empty() {
            "HEAD".into()
        } else {
            repo.default_branch.clone()
        }
    });
    git::run(
        &state.config.repo_dir.join(format!("{}.git", repo.slug)),
        &["branch", request.name.trim(), &source],
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"name": request.name.trim(), "source": source})),
    )
        .into_response())
}

async fn delete_branch(
    state: &State,
    repo: &store::Repo,
    name: &str,
) -> Result<Response, ApiError> {
    if name == repo.default_branch
        || name == git::head(&state.config.repo_dir.join(format!("{}.git", repo.slug))).await
    {
        return Err(ApiError::bad_request(
            "cannot delete default or HEAD branch",
        ));
    }
    git::run(
        &state.config.repo_dir.join(format!("{}.git", repo.slug)),
        &["branch", "-D", name],
    )
    .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(Default, Deserialize)]
struct GitQuery {
    rev: Option<String>,
    path: Option<String>,
    limit: Option<usize>,
    state: Option<String>,
    sha: Option<String>,
}

pub(crate) struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    pub(crate) fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
        }
    }

    fn conflict(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            message: message.into(),
        }
    }

    pub(crate) fn method_not_allowed() -> Self {
        Self {
            status: StatusCode::METHOD_NOT_ALLOWED,
            message: "method not allowed".into(),
        }
    }

    pub(crate) fn internal(error: impl std::fmt::Display) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: error.to_string(),
        }
    }

    pub(crate) fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: message.into(),
        }
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(error: anyhow::Error) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: error.to_string(),
        }
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(error: sqlx::Error) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: error.to_string(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use http_body_util::BodyExt;
    use std::path::PathBuf;
    use tempfile::TempDir;
    use tower::ServiceExt;

    async fn production_app() -> Option<(Router, TempDir)> {
        let source = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../experiment/_data");
        if !source.join("app.db").exists() {
            return None;
        }
        let temp = tempfile::tempdir().unwrap();
        for name in ["app.db", "app.db-wal", "app.db-shm"] {
            let from = source.join(name);
            if from.exists() {
                std::fs::copy(from, temp.path().join(name)).unwrap();
            }
        }
        let config = Config {
            addr: ":0".into(),
            data_dir: temp.path().into(),
            repo_dir: temp.path().join("repos"),
            db_path: temp.path().join("app.db"),
            tmp_dir: temp.path().join("tmp"),
            max_blob_bytes: 5 * 1024 * 1024,
            public_url: String::new(),
            ssh_enabled: false,
            ssh_port: 2222,
            ssh_host: "0.0.0.0".into(),
        };
        let db = crate::db::open(&config.db_path).await.unwrap();
        Some((
            router(State {
                db,
                config,
                ssh_fingerprint: String::new(),
            }),
            temp,
        ))
    }

    async fn get_json(app: Router, uri: &str) -> (StatusCode, serde_json::Value) {
        let response = app
            .oneshot(Request::get(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn dashboard_endpoints_read_the_production_fixture() {
        let Some((app, _temp)) = production_app().await else {
            return;
        };
        let (status, repos) = get_json(app.clone(), "/api/repos").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(repos.as_array().unwrap().len(), 20);

        let (status, namespaces) = get_json(app.clone(), "/api/namespaces").await;
        assert_eq!(status, StatusCode::OK);
        assert!(!namespaces.as_array().unwrap().is_empty());

        let (status, settings) = get_json(app, "/api/settings").await;
        assert_eq!(status, StatusCode::OK);
        assert!(settings["default_branch"].is_string());
    }

    #[tokio::test]
    async fn advertises_production_repository_over_smart_http() {
        let Some((_app, _temp)) = production_app().await else {
            return;
        };
        let source_repos =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../experiment/_data/repos");
        if !source_repos.exists() {
            return;
        }
        // The fixture app uses a copied database but repositories remain read-only inputs.
        let mut state = app_state_for_test(_temp.path()).await;
        state.config.repo_dir = source_repos;
        let response = router(state)
            .oneshot(
                Request::get("/git/open-source/gitbase.git/info/refs?service=git-upload-pack")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let data = response.into_body().collect().await.unwrap().to_bytes();
        assert!(
            data.windows(b"# service=git-upload-pack".len())
                .any(|window| window == b"# service=git-upload-pack")
        );
    }

    #[tokio::test]
    async fn creates_and_deletes_namespace_and_repository() {
        let temp = tempfile::tempdir().unwrap();
        let state = app_state_for_test(temp.path()).await;
        let app = router(state);
        let namespace = app
            .clone()
            .oneshot(
                Request::post("/api/namespaces")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"name":"testing","description":"fixture"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(namespace.status(), StatusCode::CREATED);

        let repository = app
            .clone()
            .oneshot(
                Request::post("/api/repos")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"namespace":"testing","name":"Example Repo"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(repository.status(), StatusCode::CREATED);
        assert!(temp.path().join("repos/testing/example-repo.git").is_dir());

        let repository = app
            .clone()
            .oneshot(
                Request::get("/api/repos/testing/example-repo")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(repository.status(), StatusCode::OK);

        let deleted = app
            .oneshot(
                Request::delete("/api/repos/testing/example-repo")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn issue_label_and_pull_request_crud_uses_legacy_schema() {
        let temp = tempfile::tempdir().unwrap();
        let app = router(app_state_for_test(temp.path()).await);
        for (uri, body) in [
            ("/api/namespaces", r#"{"name":"test"}"#),
            ("/api/repos", r#"{"namespace":"test","name":"repo"}"#),
        ] {
            assert!(
                app.clone()
                    .oneshot(
                        Request::post(uri)
                            .header("content-type", "application/json")
                            .body(Body::from(body))
                            .unwrap()
                    )
                    .await
                    .unwrap()
                    .status()
                    .is_success()
            );
        }
        let repo_dir = temp.path().join("repos/test/repo.git");
        let make_commit = |parent: Option<String>, message: &'static str| {
            let repo_dir = repo_dir.clone();
            async move {
                let mut command = tokio::process::Command::new("git");
                command
                    .arg(format!("--git-dir={}", repo_dir.display()))
                    .args(["commit-tree", "4b825dc642cb6eb9a060e54bf8d69288fbee4904"])
                    .env("GIT_AUTHOR_NAME", "Test")
                    .env("GIT_AUTHOR_EMAIL", "test@example.com")
                    .env("GIT_COMMITTER_NAME", "Test")
                    .env("GIT_COMMITTER_EMAIL", "test@example.com")
                    .arg("-m")
                    .arg(message);
                if let Some(parent) = parent {
                    command.args(["-p", &parent]);
                }
                String::from_utf8(command.output().await.unwrap().stdout)
                    .unwrap()
                    .trim()
                    .to_owned()
            }
        };
        let main = make_commit(None, "main").await;
        let feature = make_commit(Some(main.clone()), "feature").await;
        git::run(&repo_dir, &["update-ref", "refs/heads/main", &main])
            .await
            .unwrap();
        git::run(&repo_dir, &["update-ref", "refs/heads/feature", &feature])
            .await
            .unwrap();
        let label = app
            .clone()
            .oneshot(
                Request::post("/api/repos/test/repo/labels")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"name":"bug","color":"ff0000"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(label.status(), StatusCode::CREATED);
        let issue = app
            .clone()
            .oneshot(
                Request::post("/api/repos/test/repo/issues")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"title":"Broken","body":"details","label_ids":[1]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(issue.status(), StatusCode::CREATED);
        let comment = app
            .clone()
            .oneshot(
                Request::post("/api/repos/test/repo/issues/1/comments")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"body":"confirmed"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(comment.status(), StatusCode::CREATED);
        let detail = app
            .clone()
            .oneshot(
                Request::get("/api/repos/test/repo/issues/1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(detail.status(), StatusCode::OK);
        let pull = app
            .clone()
            .oneshot(
                Request::post("/api/repos/test/repo/pulls")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"title":"Change","head_branch":"feature","base_branch":"main"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(pull.status(), StatusCode::CREATED);
        let pulls = app
            .oneshot(
                Request::get("/api/repos/test/repo/pulls?state=all")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(pulls.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn uploads_and_serves_images() {
        let temp = tempfile::tempdir().unwrap();
        let app = router(app_state_for_test(temp.path()).await);
        for (uri, body) in [
            ("/api/namespaces", r#"{"name":"test"}"#),
            ("/api/repos", r#"{"namespace":"test","name":"repo"}"#),
        ] {
            app.clone()
                .oneshot(
                    Request::post(uri)
                        .header("content-type", "application/json")
                        .body(Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap();
        }
        let multipart=b"--test\r\nContent-Disposition: form-data; name=\"image\"; filename=\"avatar.png\"\r\nContent-Type: image/png\r\n\r\nPNGDATA\r\n--test--\r\n";
        for uri in [
            "/api/settings/commit-avatar",
            "/api/repos/test/repo/image",
            "/api/namespaces/test/image",
        ] {
            let uploaded = app
                .clone()
                .oneshot(
                    Request::post(uri)
                        .header("content-type", "multipart/form-data; boundary=test")
                        .body(Body::from(multipart.as_slice()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert!(
                uploaded.status().is_success(),
                "upload failed for {uri}: {}",
                uploaded.status()
            );
            let served = app
                .clone()
                .oneshot(Request::get(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(served.status(), StatusCode::OK);
        }
    }

    #[tokio::test]
    async fn pushes_and_clones_over_smart_http() {
        use tokio::process::Command;
        let temp = tempfile::tempdir().unwrap();
        let state = app_state_for_test(temp.path()).await;
        let repo_dir = state.config.repo_dir.join("test/repo.git");
        tokio::fs::create_dir_all(repo_dir.parent().unwrap())
            .await
            .unwrap();
        crate::git::run_plain(&["init", "--bare", repo_dir.to_string_lossy().as_ref()])
            .await
            .unwrap();
        store::create_repo(&state.db, "test/repo", "test", "repo", "", "main")
            .await
            .unwrap();
        let large_request = router(state.clone())
            .oneshot(
                Request::post("/git/test/repo.git/git-receive-pack")
                    .header("content-type", "application/x-git-receive-pack-request")
                    .body(Body::from(vec![0; 3 * 1024 * 1024]))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_ne!(large_request.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(axum::serve(listener, router(state)).into_future());
        let source = temp.path().join("source");
        tokio::fs::create_dir_all(&source).await.unwrap();
        for args in [
            ["init", "-b", "main"].as_slice(),
            ["config", "user.name", "Test"].as_slice(),
            ["config", "user.email", "test@example.com"].as_slice(),
        ] {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(&source)
                    .status()
                    .await
                    .unwrap()
                    .success()
            );
        }
        tokio::fs::write(source.join("README.md"), "hello")
            .await
            .unwrap();
        let mut large_file = vec![0; 3 * 1024 * 1024];
        let mut value = 0x1234_5678_u32;
        for byte in &mut large_file {
            value ^= value << 13;
            value ^= value >> 17;
            value ^= value << 5;
            *byte = value as u8;
        }
        tokio::fs::write(source.join("large.bin"), large_file)
            .await
            .unwrap();
        for args in [
            ["add", "README.md", "large.bin"].as_slice(),
            ["commit", "-m", "initial"].as_slice(),
        ] {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(&source)
                    .status()
                    .await
                    .unwrap()
                    .success()
            );
        }
        let url = format!("http://127.0.0.1:{port}/git/test/repo.git");
        assert!(
            Command::new("git")
                .args(["push", &url, "main"])
                .current_dir(&source)
                .status()
                .await
                .unwrap()
                .success()
        );
        let clone = temp.path().join("http-clone");
        assert!(
            Command::new("git")
                .args(["clone", &url, clone.to_string_lossy().as_ref()])
                .status()
                .await
                .unwrap()
                .success()
        );
        assert_eq!(
            tokio::fs::read_to_string(clone.join("README.md"))
                .await
                .unwrap(),
            "hello"
        );
        assert_eq!(
            tokio::fs::metadata(clone.join("large.bin"))
                .await
                .unwrap()
                .len(),
            3 * 1024 * 1024
        );
        server.abort();
    }

    async fn app_state_for_test(data_dir: &std::path::Path) -> State {
        let config = Config {
            addr: ":0".into(),
            data_dir: data_dir.into(),
            repo_dir: data_dir.join("repos"),
            db_path: data_dir.join("app.db"),
            tmp_dir: data_dir.join("tmp"),
            max_blob_bytes: 5 * 1024 * 1024,
            public_url: String::new(),
            ssh_enabled: false,
            ssh_port: 2222,
            ssh_host: "0.0.0.0".into(),
        };
        let db = crate::db::open(&config.db_path).await.unwrap();
        State {
            db,
            config,
            ssh_fingerprint: String::new(),
        }
    }
}
