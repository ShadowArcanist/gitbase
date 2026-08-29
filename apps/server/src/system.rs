use sqlx::SqlitePool;
use std::path::{Path, PathBuf};

pub async fn usage(data: PathBuf, repo: PathBuf, stored_repo_bytes: i64) -> (i64, i64, i64, i64) {
    let data_for_walk = data.clone();
    let repo_for_walk = repo.clone();
    let non_repo =
        tokio::task::spawn_blocking(move || dir_size_except(&data_for_walk, &repo_for_walk))
            .await
            .unwrap_or(0);
    let total = fs2::total_space(&data).unwrap_or(0) as i64;
    let mut system = sysinfo::System::new();
    system.refresh_memory();
    (
        non_repo as i64 + stored_repo_bytes,
        total,
        system.used_memory() as i64,
        system.total_memory() as i64,
    )
}
pub async fn backfill(db: SqlitePool, repo_root: PathBuf) {
    let rows: Vec<(i64, String, i64)> = sqlx::query_as("SELECT id,slug,size_bytes FROM repos")
        .fetch_all(&db)
        .await
        .unwrap_or_default();
    for (id, slug, known) in rows {
        if known > 0 {
            continue;
        }
        let path = repo_root.join(format!("{slug}.git"));
        let size = tokio::task::spawn_blocking(move || dir_size(&path))
            .await
            .unwrap_or(0) as i64;
        let _ = sqlx::query("UPDATE repos SET size_bytes=? WHERE id=?")
            .bind(size)
            .bind(id)
            .execute(&db)
            .await;
    }
}
fn dir_size(path: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| {
            entry
                .metadata()
                .map(|m| {
                    if m.is_dir() {
                        dir_size(&entry.path())
                    } else {
                        m.len()
                    }
                })
                .unwrap_or(0)
        })
        .sum()
}

pub async fn update_repo_size(db: &SqlitePool, id: i64, path: PathBuf) {
    let size = tokio::task::spawn_blocking(move || dir_size(&path))
        .await
        .unwrap_or(0) as i64;
    let _ = sqlx::query("UPDATE repos SET size_bytes=? WHERE id=?")
        .bind(size)
        .bind(id)
        .execute(db)
        .await;
}
fn dir_size_except(path: &Path, excluded: &Path) -> u64 {
    if path == excluded {
        return 0;
    }
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| {
            entry
                .metadata()
                .map(|m| {
                    if m.is_dir() {
                        dir_size_except(&entry.path(), excluded)
                    } else {
                        m.len()
                    }
                })
                .unwrap_or(0)
        })
        .sum()
}
