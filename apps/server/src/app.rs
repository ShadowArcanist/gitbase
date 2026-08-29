use crate::{config::Config, store};
use axum::{
    Json, Router,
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
        .route("/api/stats", get(stats))
        .route("/api/activity", get(activity))
        .route("/api/settings", get(settings).patch(patch_settings))
        .route("/api/repos", get(list_repos))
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
}
