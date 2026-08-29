# HTTP compatibility inventory

The Rust server implements the frontend's complete HTTP contract.

## Application

- `GET /api/health`
- `GET /api/stats`
- `GET /api/activity`
- `GET|PATCH /api/settings`
- `GET|POST|DELETE /api/settings/commit-avatar`

## Namespaces and repositories

- `GET|POST /api/namespaces`
- `GET|PATCH|DELETE /api/namespaces/{name}`
- `GET /api/namespaces/{name}/repos`
- `GET|POST|DELETE /api/namespaces/{name}/image`
- `GET|POST /api/repos`
- `GET|PATCH|DELETE /api/repos/{slug}`
- `GET|POST|DELETE /api/repos/{slug}/image`
- Branch, tag, commit, tree, tree metadata, blob, raw-file, diff, and README routes below `/api/repos/{slug}`

## Collaboration

- Label CRUD below `/api/repos/{slug}/labels`
- Issue and issue-comment CRUD below `/api/repos/{slug}/issues`
- Pull-request and PR-comment CRUD below `/api/repos/{slug}/pulls`
- Pull-request merge and update-branch operations

## Git transports

- Smart HTTP advertisement, upload-pack, and receive-pack below `/git/{slug}.git`
- SSH public-key authentication with upload-pack and receive-pack
- SSH key CRUD below `/api/ssh/keys`
