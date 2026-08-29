# Rust compatibility contract

The Rust server replaces the Go backend without requiring changes to the existing React client or production volume.

## Stable interfaces

- Environment variables: `GITBASE_ADDR`, `GITBASE_DATA`, `GITBASE_PUBLIC_URL`, `GITBASE_MAX_BLOB_BYTES`, `SSH_ENABLED`, `SSH_PORT`, and `SSH_HOST`.
- Data paths: `app.db`, `repos/`, `tmp/`, `images/`, `namespace-images/`, and `commit-avatar/` below `GITBASE_DATA`.
- Existing SQLite tables and columns are preserved. Unknown tables must never be dropped.
- Bare repositories retain their existing on-disk Git format.
- Existing `/api`, `/git`, HTTP clone/push, and SSH clone/push behavior remains compatible.
- The frontend remains a Vite-built React application embedded in the server binary.

## Migration rules

1. Never test writes against `experiment/_data`; use a temporary copy.
2. Never run the Go and Rust servers against the same writable volume concurrently.
3. Schema migrations must be additive and idempotent.
4. Continue using the system `git` executable during the initial port.
5. A release is not production-ready until HTTP and SSH clone/fetch/push tests pass.
