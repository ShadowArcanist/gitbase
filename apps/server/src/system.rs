use sqlx::SqlitePool;
use std::path::{Path, PathBuf};

pub async fn usage(data: PathBuf, repo: PathBuf, stored_repo_bytes: i64) -> (i64, i64, i64, i64) {
    tokio::task::spawn_blocking(move || {
        let non_repo = dir_size_except(&data, &repo);
        let total = fs2::total_space(&data).unwrap_or(0) as i64;
        let (ram_used, ram_total) = memory_usage();
        (
            non_repo as i64 + stored_repo_bytes,
            total,
            ram_used,
            ram_total,
        )
    })
    .await
    .unwrap_or((stored_repo_bytes, 0, 0, 0))
}

fn memory_usage() -> (i64, i64) {
    let cgroup_v2 = (
        working_set(
            read_number("/sys/fs/cgroup/memory.current"),
            read_stat("/sys/fs/cgroup/memory.stat", "inactive_file"),
        ),
        read_number("/sys/fs/cgroup/memory.max"),
    );
    let cgroup_v1 = (
        working_set(
            read_number("/sys/fs/cgroup/memory/memory.usage_in_bytes"),
            read_stat("/sys/fs/cgroup/memory/memory.stat", "total_inactive_file"),
        ),
        read_number("/sys/fs/cgroup/memory/memory.limit_in_bytes"),
    );
    let (used, total) = if cgroup_v2.0 > 0 {
        cgroup_v2
    } else {
        cgroup_v1
    };
    let mut system = sysinfo::System::new();
    if total <= 0 || total >= (1_i64 << 50) {
        system.refresh_memory();
    }
    if used <= 0
        && let Ok(pid) = sysinfo::get_current_pid()
    {
        system.refresh_processes_specifics(
            sysinfo::ProcessesToUpdate::Some(&[pid]),
            true,
            sysinfo::ProcessRefreshKind::nothing().with_memory(),
        );
    }
    let process_used = sysinfo::get_current_pid()
        .ok()
        .and_then(|pid| system.process(pid))
        .map(|process| process.memory() as i64)
        .unwrap_or(0);
    let used = if used > 0 { used } else { process_used };
    let total = if total > 0 && total < (1_i64 << 50) {
        total
    } else {
        system.total_memory() as i64
    };
    (used, total)
}

fn read_number(path: &str) -> i64 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(0)
}

fn read_stat(path: &str, key: &str) -> i64 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|contents| {
            contents.lines().find_map(|line| {
                let (name, value) = line.split_once(' ')?;
                (name == key).then(|| value.parse().ok()).flatten()
            })
        })
        .unwrap_or(0)
}

fn working_set(usage: i64, inactive_file: i64) -> i64 {
    usage.saturating_sub(inactive_file)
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
