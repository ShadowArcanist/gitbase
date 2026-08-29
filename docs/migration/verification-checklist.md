# Verification checklist

- [ ] Rust unit and integration tests pass without Go installed.
- [ ] The frontend type-checks and builds from `apps/web`.
- [ ] The server opens a copy of the production database without losing tables or rows.
- [ ] All repositories and namespaces render correctly.
- [ ] Repository create, import, browse, branch, and delete flows work.
- [ ] Issues, labels, pull requests, comments, and merges work.
- [ ] HTTP clone, fetch, and push work against a disposable repository.
- [ ] SSH key authentication plus clone, fetch, and push work.
- [ ] Container shutdown is graceful and restart preserves state.
- [ ] A pre-cutover volume backup and old container image are available for rollback.
