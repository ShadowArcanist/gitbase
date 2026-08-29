use axum::{Json, Router, routing::get};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::SqlitePool;
use tower_http::cors::{Any, CorsLayer};

#[derive(Clone)]
#[allow(dead_code)]
pub struct State {
    pub db: SqlitePool,
}

#[derive(Serialize)]
struct Health {
    ok: bool,
    time: DateTime<Utc>,
}

pub fn router(state: State) -> Router {
    Router::new()
        .route("/api/health", get(health))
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
