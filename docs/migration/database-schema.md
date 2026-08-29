# Database compatibility

The Rust server opens the existing `app.db` directly with SQLite WAL mode, foreign keys enabled, a five-second busy timeout, and one application connection.

The schema is defined in `apps/server/src/schema.sql`. Startup migrations are additive and idempotent. Existing tables are never dropped, including tables unknown to the current application. The legacy `merge_commit_sha` migration is applied only when that column is absent.

Production-volume verification checks these tables:

- `repos`, `namespaces`, `app_settings`, and `events`
- `ssh_keys`
- `labels`, `issues`, `issue_labels`, and `issue_comments`
- `pull_requests`, `pr_labels`, and `pr_comments`

Repository Git objects, images, namespace images, commit avatars, and the SSH host key remain outside SQLite in their established locations below `GITBASE_DATA`.
