use sqlx::{Connection, Row, SqliteConnection};
use std::path::PathBuf;

#[tokio::test]
async fn production_fixture_has_expected_legacy_shape_when_available() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../experiment/_data/app.db");
    if !path.exists() {
        return;
    }
    let mut db = SqliteConnection::connect(&format!("sqlite://{}?mode=ro", path.display()))
        .await
        .unwrap();
    let tables: Vec<String> = sqlx::query("SELECT name FROM sqlite_master WHERE type='table'")
        .fetch_all(&mut db)
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.get(0))
        .collect();
    for required in [
        "repos",
        "namespaces",
        "app_settings",
        "events",
        "ssh_keys",
        "labels",
        "issues",
        "pull_requests",
    ] {
        assert!(
            tables.iter().any(|table| table == required),
            "missing legacy table {required}"
        );
    }
    let repos: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM repos")
        .fetch_one(&mut db)
        .await
        .unwrap();
    assert!(repos > 0, "production fixture should contain repositories");
}
