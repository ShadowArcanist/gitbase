use crate::{config::Config, git, store};
use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Query, State as AppState},
    http::StatusCode,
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
        .route("/api/health", get(health))
        .route("/git/{*path}", axum::routing::any(crate::git_http::handle))
        .route("/api/stats", get(stats))
        .route("/api/activity", get(activity))
        .route("/api/settings", get(settings).patch(patch_settings))
        .route("/api/repos", get(list_repos))
        .route("/api/repos/{*path}", get(get_repo_path))
        .route("/api/namespaces", get(list_namespaces))
        .route("/api/namespaces/{*name}", get(get_namespace))
        .route("/api/ssh/status", get(ssh_status))
        .route("/api/ssh/keys", get(list_ssh_keys))
        .fallback(crate::web::serve)
        .layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods(Any)
                .allow_headers(Any),
        )
        .with_state(state)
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
    Ok(Json(Stats {
        repo_count,
        namespace_count,
        disk_used,
        disk_total: 0,
        ram_used: 0,
        ram_total: 0,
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

async fn get_namespace(
    AppState(state): AppState<State>,
    Path(name): Path<String>,
) -> Result<Json<store::Namespace>, ApiError> {
    if let Some(name) = name.strip_suffix("/repos") {
        // The dedicated namespace repository route is added with write operations.
        return Err(ApiError::not_found(format!(
            "namespace route not found: {name}/repos"
        )));
    }
    Ok(Json(store::namespace(&state.db, &name).await?))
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

async fn get_repo_path(
    AppState(state): AppState<State>,
    Path(path): Path<String>,
    Query(query): Query<GitQuery>,
) -> Result<Response, ApiError> {
    let actions = [
        "branches",
        "tags",
        "commit-count",
        "commits",
        "tree",
        "blob",
        "raw",
        "readme",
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
        return Ok(Json(repo).into_response());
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
        "commit-count" => {
            Ok(Json(json!({ "count": git::commit_count(&repo_dir, rev).await? })).into_response())
        }
        "commits" if tail.is_empty() => Ok(Json(
            git::commits(&repo_dir, rev, query.limit.unwrap_or(50), path).await?,
        )
        .into_response()),
        "tree" => {
            let entries = git::tree(&repo_dir, rev, path).await?;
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
            for name in ["README.md", "README.markdown", "README.txt", "README"] {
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

#[derive(Default, Deserialize)]
struct GitQuery {
    rev: Option<String>,
    path: Option<String>,
    limit: Option<usize>,
}

struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
        }
    }

    fn not_found(message: impl Into<String>) -> Self {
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
