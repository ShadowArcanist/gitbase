mod app;
mod collaboration;
mod config;
mod db;
mod git;
mod git_http;
mod media;
mod ssh;
mod store;
mod system;
mod web;

use anyhow::Context;
use app::State;
use config::Config;
use std::fmt;
use tokio::net::TcpListener;
use tracing::{Event, Subscriber};
use tracing_subscriber::{
    EnvFilter,
    fmt::{FmtContext, FormatEvent, FormatFields, format::Writer},
    registry::LookupSpan,
};

struct LogFormat;

impl<S, N> FormatEvent<S, N> for LogFormat
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        context: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        write!(
            writer,
            "[ {} ] [ {} ] ",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
            event.metadata().level()
        )?;
        context
            .field_format()
            .format_fields(writer.by_ref(), event)?;
        writeln!(writer)
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .event_format(LogFormat)
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let config = Config::load();
    tokio::fs::create_dir_all(&config.repo_dir).await?;
    tokio::fs::create_dir_all(&config.tmp_dir).await?;
    let db = db::open(&config.db_path).await?;
    sqlx::query("INSERT INTO namespaces(name) VALUES('default') ON CONFLICT(name) DO NOTHING")
        .execute(&db)
        .await?;
    tokio::spawn(system::backfill(db.clone(), config.repo_dir.clone()));
    let ssh_fingerprint = if config.ssh_enabled {
        ssh::start(&config, db.clone()).await?
    } else {
        String::new()
    };
    let addr = normalize_addr(&config.addr);
    let listener = TcpListener::bind(&addr)
        .await
        .with_context(|| format!("failed to listen on {addr}"))?;
    tracing::info!(%addr, data = %config.data_dir.display(), "Gitbase started");
    axum::serve(
        listener,
        app::router(State {
            db,
            config,
            ssh_fingerprint,
        }),
    )
    .with_graceful_shutdown(shutdown())
    .await?;
    tracing::info!("Gitbase stopped");
    Ok(())
}

fn normalize_addr(addr: &str) -> String {
    if addr.starts_with(':') {
        format!("0.0.0.0{addr}")
    } else {
        addr.into()
    }
}

async fn shutdown() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("install Ctrl+C handler")
    };
    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("install SIGTERM handler")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = terminate => {} }
}
