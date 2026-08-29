use crate::{
    app::{ApiError, State},
    git, store,
};
use axum::{
    Json,
    body::Bytes,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;

pub async fn handle(
    state: &State,
    repo: &store::Repo,
    action: &str,
    tail: &[&str],
    method: Method,
    body: Bytes,
    filter_state: Option<&str>,
) -> Result<Response, ApiError> {
    match action {
        "labels" => labels(state, repo, tail, method, &body).await,
        "issues" => {
            issues(
                state,
                repo,
                tail,
                method,
                &body,
                filter_state.unwrap_or("open"),
            )
            .await
        }
        "pulls" => {
            pulls(
                state,
                repo,
                tail,
                method,
                &body,
                filter_state.unwrap_or("open"),
            )
            .await
        }
        _ => Err(ApiError::not_found("route not found")),
    }
}

async fn labels(
    state: &State,
    repo: &store::Repo,
    tail: &[&str],
    method: Method,
    body: &[u8],
) -> Result<Response, ApiError> {
    if tail.is_empty() && method == Method::GET {
        return Ok(Json(label_values(&state.db, repo.id, None).await?).into_response());
    }
    let request: LabelRequest = if method == Method::POST || method == Method::PATCH {
        parse(body)?
    } else {
        LabelRequest::default()
    };
    if tail.is_empty() && method == Method::POST {
        let name = request
            .name
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| ApiError::bad_request("name required"))?;
        let result =
            sqlx::query("INSERT INTO labels(repo_id,name,color,description) VALUES(?,?,?,?)")
                .bind(repo.id)
                .bind(name)
                .bind(request.color.unwrap_or_else(|| "6b7280".into()))
                .bind(request.description.unwrap_or_default())
                .execute(&state.db)
                .await?;
        return Ok((
            StatusCode::CREATED,
            Json(
                label_values(&state.db, repo.id, Some(result.last_insert_rowid()))
                    .await?
                    .pop()
                    .unwrap(),
            ),
        )
            .into_response());
    }
    let id: i64 = tail
        .first()
        .ok_or_else(|| ApiError::not_found("label not found"))?
        .parse()
        .map_err(|_| ApiError::bad_request("invalid label id"))?;
    if method == Method::DELETE {
        sqlx::query("DELETE FROM labels WHERE id=? AND repo_id=?")
            .bind(id)
            .bind(repo.id)
            .execute(&state.db)
            .await?;
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    if method == Method::PATCH {
        sqlx::query("UPDATE labels SET name=COALESCE(?,name),color=COALESCE(?,color),description=COALESCE(?,description) WHERE id=? AND repo_id=?")
            .bind(request.name).bind(request.color).bind(request.description).bind(id).bind(repo.id).execute(&state.db).await?;
        let value = label_values(&state.db, repo.id, Some(id))
            .await?
            .pop()
            .ok_or_else(|| ApiError::not_found("label not found"))?;
        return Ok(Json(value).into_response());
    }
    Err(ApiError::method_not_allowed())
}

#[derive(Default, Deserialize)]
struct LabelRequest {
    name: Option<String>,
    color: Option<String>,
    description: Option<String>,
}

async fn issues(
    state: &State,
    repo: &store::Repo,
    tail: &[&str],
    method: Method,
    body: &[u8],
    state_filter: &str,
) -> Result<Response, ApiError> {
    if tail.is_empty() && method == Method::GET {
        let issues = issue_values(&state.db, repo.id, None, state_filter).await?;
        let (open_count, closed_count): (i64, i64) = sqlx::query_as(
            "SELECT SUM(state='open'), SUM(state='closed') FROM issues WHERE repo_id=?",
        )
        .bind(repo.id)
        .fetch_one(&state.db)
        .await?;
        return Ok(Json(
            json!({"issues":issues,"open_count":open_count,"closed_count":closed_count}),
        )
        .into_response());
    }
    if tail.is_empty() && method == Method::POST {
        let request: IssueRequest = parse(body)?;
        let title = request
            .title
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| ApiError::bad_request("title required"))?;
        let number: i64 =
            sqlx::query_scalar("SELECT COALESCE(MAX(number),0)+1 FROM issues WHERE repo_id=?")
                .bind(repo.id)
                .fetch_one(&state.db)
                .await?;
        let result = sqlx::query("INSERT INTO issues(repo_id,number,title,body) VALUES(?,?,?,?)")
            .bind(repo.id)
            .bind(number)
            .bind(title)
            .bind(request.body.unwrap_or_default())
            .execute(&state.db)
            .await?;
        set_links(
            &state.db,
            "issue_labels",
            "issue_id",
            result.last_insert_rowid(),
            request.label_ids.unwrap_or_default(),
        )
        .await?;
        return Ok((
            StatusCode::CREATED,
            Json(
                issue_values(&state.db, repo.id, Some(number), "all")
                    .await?
                    .pop()
                    .unwrap(),
            ),
        )
            .into_response());
    }
    let number: i64 = tail
        .first()
        .ok_or_else(|| ApiError::not_found("issue not found"))?
        .parse()
        .map_err(|_| ApiError::bad_request("invalid issue number"))?;
    let issue = issue_row(&state.db, repo.id, number)
        .await?
        .ok_or_else(|| ApiError::not_found("issue not found"))?;
    if tail.len() >= 2 && tail[1] == "comments" {
        return comments(
            state,
            "issue_comments",
            "issue_id",
            issue.0,
            &tail[2..],
            method,
            body,
        )
        .await;
    }
    match method {
        Method::GET => {
            let issue = issue_values(&state.db, repo.id, Some(number), "all")
                .await?
                .pop()
                .unwrap();
            let comments = comment_values(
                &state.db,
                "issue_comments",
                "issue_id",
                issue["id"].as_i64().unwrap(),
            )
            .await?;
            Ok(Json(json!({"issue":issue,"comments":comments})).into_response())
        }
        Method::PATCH => {
            let request: IssueRequest = parse(body)?;
            let state_reason = request
                .state_reason
                .clone()
                .unwrap_or_else(|| "completed".into());
            sqlx::query("UPDATE issues SET title=COALESCE(?,title),body=COALESCE(?,body),state=COALESCE(?,state),state_reason=CASE WHEN ?='open' THEN '' WHEN ?='closed' THEN ? ELSE state_reason END,closed_at=CASE WHEN ?='closed' THEN CURRENT_TIMESTAMP WHEN ?='open' THEN NULL ELSE closed_at END,updated_at=CURRENT_TIMESTAMP WHERE repo_id=? AND number=?")
                .bind(request.title).bind(request.body).bind(&request.state).bind(&request.state).bind(&request.state).bind(state_reason).bind(&request.state).bind(&request.state).bind(repo.id).bind(number).execute(&state.db).await?;
            if let Some(ids) = request.label_ids {
                set_links(&state.db, "issue_labels", "issue_id", issue.0, ids).await?;
            }
            Ok(Json(
                issue_values(&state.db, repo.id, Some(number), "all")
                    .await?
                    .pop()
                    .unwrap(),
            )
            .into_response())
        }
        Method::DELETE => {
            sqlx::query("DELETE FROM issues WHERE repo_id=? AND number=?")
                .bind(repo.id)
                .bind(number)
                .execute(&state.db)
                .await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        _ => Err(ApiError::method_not_allowed()),
    }
}

#[derive(Default, Deserialize)]
struct IssueRequest {
    title: Option<String>,
    body: Option<String>,
    state: Option<String>,
    state_reason: Option<String>,
    label_ids: Option<Vec<i64>>,
}

async fn pulls(
    state: &State,
    repo: &store::Repo,
    tail: &[&str],
    method: Method,
    body: &[u8],
    state_filter: &str,
) -> Result<Response, ApiError> {
    if tail.is_empty() && method == Method::GET {
        let pulls = pr_values(&state.db, repo.id, None, state_filter).await?;
        let rows = sqlx::query(
            "SELECT state,COUNT(*) count FROM pull_requests WHERE repo_id=? GROUP BY state",
        )
        .bind(repo.id)
        .fetch_all(&state.db)
        .await?;
        let mut open = 0;
        let mut merged = 0;
        let mut closed = 0;
        for row in rows {
            match row.get::<String, _>("state").as_str() {
                "open" => open = row.get("count"),
                "merged" => merged = row.get("count"),
                "closed" => closed = row.get("count"),
                _ => {}
            }
        }
        return Ok(Json(json!({"pull_requests":pulls,"open_count":open,"merged_count":merged,"closed_count":closed})).into_response());
    }
    if tail.is_empty() && method == Method::POST {
        let request: PrRequest = parse(body)?;
        let title = request
            .title
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| ApiError::bad_request("title required"))?;
        let head = request
            .head_branch
            .ok_or_else(|| ApiError::bad_request("head_branch required"))?;
        let base = request
            .base_branch
            .ok_or_else(|| ApiError::bad_request("base_branch required"))?;
        if head == base {
            return Err(ApiError::bad_request("head and base branches must differ"));
        }
        let repo_dir = state.config.repo_dir.join(format!("{}.git", repo.slug));
        for branch in [&head, &base] {
            git::run(
                &repo_dir,
                &["rev-parse", "--verify", &format!("refs/heads/{branch}")],
            )
            .await
            .map_err(|_| ApiError::bad_request(format!("branch not found: {branch}")))?;
        }
        let range = format!("{base}..{head}");
        if git::commit_count(&repo_dir, &range).await.unwrap_or(0) == 0 {
            return Err(ApiError::bad_request(
                "head branch has no commits ahead of base",
            ));
        }
        let number: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(number),0)+1 FROM pull_requests WHERE repo_id=?",
        )
        .bind(repo.id)
        .fetch_one(&state.db)
        .await?;
        let result=sqlx::query("INSERT INTO pull_requests(repo_id,number,title,body,head_branch,base_branch,is_draft) VALUES(?,?,?,?,?,?,?)").bind(repo.id).bind(number).bind(title).bind(request.body.unwrap_or_default()).bind(head).bind(base).bind(request.is_draft.unwrap_or(false)).execute(&state.db).await?;
        set_links(
            &state.db,
            "pr_labels",
            "pr_id",
            result.last_insert_rowid(),
            request.label_ids.unwrap_or_default(),
        )
        .await?;
        return Ok((
            StatusCode::CREATED,
            Json(
                pr_values(&state.db, repo.id, Some(number), "all")
                    .await?
                    .pop()
                    .unwrap(),
            ),
        )
            .into_response());
    }
    let number: i64 = tail
        .first()
        .ok_or_else(|| ApiError::not_found("pull request not found"))?
        .parse()
        .map_err(|_| ApiError::bad_request("invalid pull request number"))?;
    let pr = pr_row(&state.db, repo.id, number)
        .await?
        .ok_or_else(|| ApiError::not_found("pull request not found"))?;
    if tail.len() >= 2 && tail[1] == "comments" {
        return comments(
            state,
            "pr_comments",
            "pr_id",
            pr.0,
            &tail[2..],
            method,
            body,
        )
        .await;
    }
    if tail.len() >= 2 && tail[1] == "merge" && method == Method::POST {
        #[derive(Deserialize)]
        struct MergeRequest {
            message: Option<String>,
            strategy: Option<String>,
        }
        let request: MergeRequest = if body.is_empty() {
            MergeRequest {
                message: None,
                strategy: None,
            }
        } else {
            parse(body)?
        };
        let repo_dir = state.config.repo_dir.join(format!("{}.git", repo.slug));
        let message = request
            .message
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| format!("Merge pull request #{number}"));
        let sha = match request.strategy.as_deref() {
            Some("rebase") => {
                git::rebase_merge(&repo_dir, &pr.2, &pr.1, &state.config.tmp_dir).await?
            }
            Some("squash") => git::merge_refs(&repo_dir, &pr.2, &pr.1, &message, true).await?,
            _ => git::merge_refs(&repo_dir, &pr.2, &pr.1, &message, false).await?,
        };
        sqlx::query("UPDATE pull_requests SET state='merged',merge_commit_sha=?,merged_at=CURRENT_TIMESTAMP,updated_at=CURRENT_TIMESTAMP WHERE id=?").bind(&sha).bind(pr.0).execute(&state.db).await?;
        let value = pr_values(&state.db, repo.id, Some(number), "all")
            .await?
            .pop()
            .unwrap();
        return Ok(Json(json!({"pull_request":value,"merge_sha":sha})).into_response());
    }
    if tail.len() >= 2 && tail[1] == "update-branch" && method == Method::POST {
        let repo_dir = state.config.repo_dir.join(format!("{}.git", repo.slug));
        git::merge_refs(
            &repo_dir,
            &pr.1,
            &pr.2,
            &format!("Merge branch '{}' into {}", pr.2, pr.1),
            false,
        )
        .await?;
        return Ok(Json(json!({"ok":true})).into_response());
    }
    match method {
        Method::GET => {
            let value = pr_values(&state.db, repo.id, Some(number), "all")
                .await?
                .pop()
                .unwrap();
            let comments = comment_values(&state.db, "pr_comments", "pr_id", pr.0).await?;
            let repo_dir = state.config.repo_dir.join(format!("{}.git", repo.slug));
            let (head_exists, base_exists) = (
                git::run(
                    &repo_dir,
                    &["rev-parse", "--verify", &format!("refs/heads/{}", pr.1)],
                )
                .await
                .is_ok(),
                git::run(
                    &repo_dir,
                    &["rev-parse", "--verify", &format!("refs/heads/{}", pr.2)],
                )
                .await
                .is_ok(),
            );
            let mut response = json!({"pull_request":value,"comments":comments,"head_exists":head_exists,"base_exists":base_exists});
            if head_exists
                && base_exists
                && let Ok((ahead, behind, diff, additions, deletions, changed_files, can_merge)) =
                    git::branch_stats(&repo_dir, &pr.2, &pr.1).await
            {
                response["ahead"] = json!(ahead);
                response["behind"] = json!(behind);
                response["diff"] = json!(diff);
                response["additions"] = json!(additions);
                response["deletions"] = json!(deletions);
                response["changed_files"] = json!(changed_files);
                response["can_merge"] = json!(can_merge);
                response["commits"] = json!(
                    git::commits(&repo_dir, &format!("{}..{}", pr.2, pr.1), 100, "")
                        .await
                        .unwrap_or_default()
                );
            }
            Ok(Json(response).into_response())
        }
        Method::PATCH => {
            let request: PrRequest = parse(body)?;
            sqlx::query("UPDATE pull_requests SET title=COALESCE(?,title),body=COALESCE(?,body),state=COALESCE(?,state),is_draft=COALESCE(?,is_draft),closed_at=CASE WHEN ?='closed' THEN CURRENT_TIMESTAMP WHEN ?='open' THEN NULL ELSE closed_at END,updated_at=CURRENT_TIMESTAMP WHERE id=?").bind(request.title).bind(request.body).bind(&request.state).bind(request.is_draft).bind(&request.state).bind(&request.state).bind(pr.0).execute(&state.db).await?;
            if let Some(ids) = request.label_ids {
                set_links(&state.db, "pr_labels", "pr_id", pr.0, ids).await?;
            }
            Ok(Json(
                pr_values(&state.db, repo.id, Some(number), "all")
                    .await?
                    .pop()
                    .unwrap(),
            )
            .into_response())
        }
        Method::DELETE => {
            sqlx::query("DELETE FROM pull_requests WHERE id=?")
                .bind(pr.0)
                .execute(&state.db)
                .await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        _ => Err(ApiError::method_not_allowed()),
    }
}

#[derive(Default, Deserialize)]
struct PrRequest {
    title: Option<String>,
    body: Option<String>,
    state: Option<String>,
    is_draft: Option<bool>,
    head_branch: Option<String>,
    base_branch: Option<String>,
    label_ids: Option<Vec<i64>>,
}
#[derive(Deserialize)]
struct CommentRequest {
    body: String,
}
async fn comments(
    state: &State,
    table: &str,
    parent_col: &str,
    parent: i64,
    tail: &[&str],
    method: Method,
    body: &[u8],
) -> Result<Response, ApiError> {
    let request: CommentRequest = if method == Method::POST || method == Method::PATCH {
        parse(body)?
    } else {
        CommentRequest {
            body: String::new(),
        }
    };
    if tail.is_empty() && method == Method::POST {
        if request.body.trim().is_empty() {
            return Err(ApiError::bad_request("body required"));
        }
        let query = format!("INSERT INTO {table}({parent_col},body) VALUES(?,?)");
        let result = sqlx::query(&query)
            .bind(parent)
            .bind(request.body)
            .execute(&state.db)
            .await?;
        let value = comment_by_id(&state.db, table, result.last_insert_rowid()).await?;
        return Ok((StatusCode::CREATED, Json(value)).into_response());
    }
    let id: i64 = tail
        .first()
        .ok_or_else(|| ApiError::not_found("comment not found"))?
        .parse()
        .map_err(|_| ApiError::bad_request("invalid comment id"))?;
    match method {
        Method::PATCH => {
            let query = format!(
                "UPDATE {table} SET body=?,updated_at=CURRENT_TIMESTAMP WHERE id=? AND {parent_col}=?"
            );
            sqlx::query(&query)
                .bind(request.body)
                .bind(id)
                .bind(parent)
                .execute(&state.db)
                .await?;
            Ok(Json(comment_by_id(&state.db, table, id).await?).into_response())
        }
        Method::DELETE => {
            sqlx::query(&format!(
                "DELETE FROM {table} WHERE id=? AND {parent_col}=?"
            ))
            .bind(id)
            .bind(parent)
            .execute(&state.db)
            .await?;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        _ => Err(ApiError::method_not_allowed()),
    }
}

fn parse<T: for<'a> Deserialize<'a>>(body: &[u8]) -> Result<T, ApiError> {
    serde_json::from_slice(body).map_err(|e| ApiError::bad_request(e.to_string()))
}
async fn set_links(
    db: &sqlx::SqlitePool,
    table: &str,
    parent_col: &str,
    parent: i64,
    ids: Vec<i64>,
) -> Result<(), ApiError> {
    sqlx::query(&format!("DELETE FROM {table} WHERE {parent_col}=?"))
        .bind(parent)
        .execute(db)
        .await?;
    for id in ids {
        sqlx::query(&format!(
            "INSERT OR IGNORE INTO {table}({parent_col},label_id) VALUES(?,?)"
        ))
        .bind(parent)
        .bind(id)
        .execute(db)
        .await?;
    }
    Ok(())
}
async fn label_values(
    db: &sqlx::SqlitePool,
    repo: i64,
    id: Option<i64>,
) -> Result<Vec<Value>, ApiError> {
    let rows=sqlx::query("SELECT id,repo_id,name,color,description,created_at FROM labels WHERE repo_id=? AND (? IS NULL OR id=?) ORDER BY name").bind(repo).bind(id).bind(id).fetch_all(db).await?;
    Ok(rows.into_iter().map(|r|json!({"id":r.get::<i64,_>(0),"repo_id":r.get::<i64,_>(1),"name":r.get::<String,_>(2),"color":r.get::<String,_>(3),"description":r.get::<String,_>(4),"created_at":r.get::<String,_>(5)})).collect())
}
async fn labels_for(
    db: &sqlx::SqlitePool,
    join: &str,
    parent_col: &str,
    parent: i64,
) -> Result<Vec<Value>, ApiError> {
    let q = format!(
        "SELECT l.id,l.repo_id,l.name,l.color,l.description,l.created_at FROM labels l JOIN {join} x ON l.id=x.label_id WHERE x.{parent_col}=? ORDER BY l.name"
    );
    let rows = sqlx::query(&q).bind(parent).fetch_all(db).await?;
    Ok(rows.into_iter().map(|r|json!({"id":r.get::<i64,_>(0),"repo_id":r.get::<i64,_>(1),"name":r.get::<String,_>(2),"color":r.get::<String,_>(3),"description":r.get::<String,_>(4),"created_at":r.get::<String,_>(5)})).collect())
}
async fn issue_row(db: &sqlx::SqlitePool, repo: i64, num: i64) -> Result<Option<(i64,)>, ApiError> {
    Ok(
        sqlx::query_as("SELECT id FROM issues WHERE repo_id=? AND number=?")
            .bind(repo)
            .bind(num)
            .fetch_optional(db)
            .await?,
    )
}
async fn issue_values(
    db: &sqlx::SqlitePool,
    repo: i64,
    num: Option<i64>,
    filter: &str,
) -> Result<Vec<Value>, ApiError> {
    let rows=sqlx::query("SELECT id,repo_id,number,title,body,state,state_reason,created_at,updated_at,closed_at,(SELECT COUNT(*) FROM issue_comments c WHERE c.issue_id=i.id) FROM issues i WHERE repo_id=? AND (? IS NULL OR number=?) AND (?='all' OR state=?) ORDER BY number DESC").bind(repo).bind(num).bind(num).bind(filter).bind(filter).fetch_all(db).await?;
    let mut out = Vec::new();
    for r in rows {
        let id = r.get::<i64, _>(0);
        out.push(json!({"id":id,"repo_id":r.get::<i64,_>(1),"number":r.get::<i64,_>(2),"title":r.get::<String,_>(3),"body":r.get::<String,_>(4),"state":r.get::<String,_>(5),"state_reason":r.get::<String,_>(6),"labels":labels_for(db,"issue_labels","issue_id",id).await?,"comment_count":r.get::<i64,_>(10),"created_at":r.get::<String,_>(7),"updated_at":r.get::<String,_>(8),"closed_at":r.try_get::<String,_>(9).ok()}));
    }
    Ok(out)
}
async fn pr_row(
    db: &sqlx::SqlitePool,
    repo: i64,
    num: i64,
) -> Result<Option<(i64, String, String)>, ApiError> {
    Ok(sqlx::query_as(
        "SELECT id,head_branch,base_branch FROM pull_requests WHERE repo_id=? AND number=?",
    )
    .bind(repo)
    .bind(num)
    .fetch_optional(db)
    .await?)
}
async fn pr_values(
    db: &sqlx::SqlitePool,
    repo: i64,
    num: Option<i64>,
    filter: &str,
) -> Result<Vec<Value>, ApiError> {
    let rows=sqlx::query("SELECT id,repo_id,number,title,body,state,is_draft,head_branch,base_branch,merge_commit_sha,created_at,updated_at,merged_at,closed_at,(SELECT COUNT(*) FROM pr_comments c WHERE c.pr_id=p.id) FROM pull_requests p WHERE repo_id=? AND (? IS NULL OR number=?) AND (?='all' OR state=?) ORDER BY number DESC").bind(repo).bind(num).bind(num).bind(filter).bind(filter).fetch_all(db).await?;
    let mut out = Vec::new();
    for r in rows {
        let id = r.get::<i64, _>(0);
        out.push(json!({"id":id,"repo_id":r.get::<i64,_>(1),"number":r.get::<i64,_>(2),"title":r.get::<String,_>(3),"body":r.get::<String,_>(4),"state":r.get::<String,_>(5),"is_draft":r.get::<bool,_>(6),"head_branch":r.get::<String,_>(7),"base_branch":r.get::<String,_>(8),"merge_commit_sha":r.get::<String,_>(9),"labels":labels_for(db,"pr_labels","pr_id",id).await?,"comment_count":r.get::<i64,_>(14),"created_at":r.get::<String,_>(10),"updated_at":r.get::<String,_>(11),"merged_at":r.try_get::<String,_>(12).ok(),"closed_at":r.try_get::<String,_>(13).ok()}));
    }
    Ok(out)
}
async fn comment_values(
    db: &sqlx::SqlitePool,
    table: &str,
    parent_col: &str,
    parent: i64,
) -> Result<Vec<Value>, ApiError> {
    let query = format!(
        "SELECT id,{parent_col},body,created_at,updated_at FROM {table} WHERE {parent_col}=? ORDER BY created_at"
    );
    let rows = sqlx::query(&query).bind(parent).fetch_all(db).await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            comment_json(
                parent_col,
                row.get(0),
                row.get(1),
                row.get(2),
                row.get(3),
                row.get(4),
            )
        })
        .collect())
}
async fn comment_by_id(db: &sqlx::SqlitePool, table: &str, id: i64) -> Result<Value, ApiError> {
    let parent_col = if table == "issue_comments" {
        "issue_id"
    } else {
        "pr_id"
    };
    let query =
        format!("SELECT id,{parent_col},body,created_at,updated_at FROM {table} WHERE id=?");
    let row = sqlx::query(&query).bind(id).fetch_one(db).await?;
    Ok(comment_json(
        parent_col,
        row.get(0),
        row.get(1),
        row.get(2),
        row.get(3),
        row.get(4),
    ))
}
fn comment_json(
    parent_col: &str,
    id: i64,
    parent: i64,
    body: String,
    created: String,
    updated: String,
) -> Value {
    let mut value = serde_json::Map::new();
    value.insert("id".into(), json!(id));
    value.insert(parent_col.into(), json!(parent));
    value.insert("body".into(), json!(body));
    value.insert("created_at".into(), json!(created));
    value.insert("updated_at".into(), json!(updated));
    Value::Object(value)
}
