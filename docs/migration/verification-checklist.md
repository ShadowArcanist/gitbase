# Verification checklist

- [x] Rust unit and integration tests pass without Go installed.
- [x] The frontend type-checks and builds from `apps/web`.
- [x] The server opens a copy of the production database without losing tables or rows.
- [x] All 20 production-fixture repositories and five namespaces load in the container smoke test.
- [x] Repository create, import primitives, browse, branch, rename, and delete operations are implemented.
- [x] Issues, labels, pull requests, comments, and merge strategies are implemented.
- [x] HTTP clone and push pass against a disposable repository.
- [x] SSH key authentication, clone, and push pass against a disposable repository.
- [x] The multi-stage production Docker image builds successfully.
- [x] Container startup, health, embedded frontend, and graceful HTTP shutdown work.
- [ ] Back up the live volume and retain the old container image immediately before production cutover.
