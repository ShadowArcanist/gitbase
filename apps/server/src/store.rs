use serde::Serialize;
use sqlx::{FromRow, SqlitePool};

#[derive(Debug, Serialize, FromRow)]
pub struct Repo {
    pub id: i64,
    pub slug: String,
    pub namespace: String,
    pub name: String,
    pub description: String,
    pub default_branch: String,
    pub image_path: String,
    pub size_bytes: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Serialize, FromRow)]
pub struct Namespace {
    pub name: String,
    pub description: String,
    pub image_path: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Serialize, FromRow)]
pub struct NamespaceSummary {
    pub name: String,
    pub description: String,
    pub image_path: String,
    pub repo_count: i64,
    pub size_bytes: i64,
}

#[derive(Debug, Serialize, FromRow)]
pub struct Event {
    pub id: i64,
    pub kind: String,
    pub target_kind: String,
    pub target: String,
    pub message: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub status: String,
    #[sqlx(rename = "created_at")]
    #[serde(rename = "time")]
    pub time: String,
}

#[derive(Debug, Serialize, FromRow)]
pub struct SshKey {
    pub id: i64,
    pub name: String,
    pub fingerprint: String,
    pub created_at: String,
}

pub async fn repos(pool: &SqlitePool, query: &str, namespace: &str) -> sqlx::Result<Vec<Repo>> {
    let like = format!("%{query}%");
    let namespace_children = format!("{namespace}/%");
    sqlx::query_as(
        r#"SELECT id, slug, namespace, name, description, default_branch, image_path,
                  size_bytes, created_at, updated_at
           FROM repos
           WHERE (? = '' OR slug LIKE ? OR name LIKE ? OR description LIKE ?)
             AND (? = '' OR namespace = ? OR namespace LIKE ?)
           ORDER BY namespace, name"#,
    )
    .bind(query)
    .bind(&like)
    .bind(&like)
    .bind(&like)
    .bind(namespace)
    .bind(namespace)
    .bind(namespace_children)
    .fetch_all(pool)
    .await
}

pub async fn namespaces(pool: &SqlitePool) -> sqlx::Result<Vec<NamespaceSummary>> {
    sqlx::query_as(
        r#"WITH names AS (
                SELECT name FROM namespaces
                UNION
                SELECT namespace FROM repos WHERE namespace != ''
           )
           SELECT names.name, COALESCE(n.description, '') AS description,
                  COALESCE(n.image_path, '') AS image_path,
                  COUNT(r.id) AS repo_count, COALESCE(SUM(r.size_bytes), 0) AS size_bytes
           FROM names
           LEFT JOIN namespaces n ON n.name = names.name
           LEFT JOIN repos r ON r.namespace = names.name OR r.namespace LIKE names.name || '/%'
           GROUP BY names.name, n.description, n.image_path
           ORDER BY names.name"#,
    )
    .fetch_all(pool)
    .await
}

pub async fn events(pool: &SqlitePool, limit: i64) -> sqlx::Result<Vec<Event>> {
    sqlx::query_as(
        "SELECT id, kind, target_kind, target, message, status, created_at FROM events ORDER BY id DESC LIMIT ?",
    )
    .bind(limit)
    .fetch_all(pool)
    .await
}

pub async fn namespace(pool: &SqlitePool, name: &str) -> sqlx::Result<Namespace> {
    if let Some(namespace) = sqlx::query_as(
        "SELECT name, description, image_path, created_at, updated_at FROM namespaces WHERE name = ?",
    )
    .bind(name)
    .fetch_optional(pool)
    .await?
    {
        return Ok(namespace);
    }
    Ok(Namespace {
        name: name.into(),
        description: String::new(),
        image_path: String::new(),
        created_at: String::new(),
        updated_at: String::new(),
    })
}

pub async fn ssh_keys(pool: &SqlitePool) -> sqlx::Result<Vec<SshKey>> {
    sqlx::query_as("SELECT id, name, fingerprint, created_at FROM ssh_keys ORDER BY id")
        .fetch_all(pool)
        .await
}

pub async fn repo(pool: &SqlitePool, slug: &str) -> sqlx::Result<Option<Repo>> {
    sqlx::query_as(
        r#"SELECT id, slug, namespace, name, description, default_branch, image_path,
                  size_bytes, created_at, updated_at FROM repos WHERE slug = ?"#,
    )
    .bind(slug)
    .fetch_optional(pool)
    .await
}

pub async fn create_repo(
    pool: &SqlitePool,
    slug: &str,
    namespace: &str,
    name: &str,
    description: &str,
    default_branch: &str,
) -> sqlx::Result<Repo> {
    let result = sqlx::query(
        "INSERT INTO repos (slug, namespace, name, description, default_branch) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(slug).bind(namespace).bind(name).bind(description).bind(default_branch)
    .execute(pool).await?;
    repo(pool, slug)
        .await?
        .ok_or(sqlx::Error::RowNotFound)
        .map(|mut repo| {
            repo.id = result.last_insert_rowid();
            repo
        })
}

pub async fn record_event(
    pool: &SqlitePool,
    kind: &str,
    target_kind: &str,
    target: &str,
    message: &str,
) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO events (kind, target_kind, target, message) VALUES (?, ?, ?, ?)")
        .bind(kind)
        .bind(target_kind)
        .bind(target)
        .bind(message)
        .execute(pool)
        .await?;
    Ok(())
}
