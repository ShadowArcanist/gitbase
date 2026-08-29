# ---- Stage 1: Build frontend ----
FROM oven/bun:1 AS web
WORKDIR /src
COPY apps/web/package.json apps/web/bun.lock* ./
RUN bun install --frozen-lockfile
COPY apps/web/ ./
RUN bun run build

# ---- Stage 2: Build Rust server with the frontend embedded ----
FROM rust:1.98-alpine AS server
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY apps/server/Cargo.toml apps/server/Cargo.lock ./
COPY apps/server/src ./src
COPY apps/server/tests ./tests
COPY --from=web /src/dist ./web/dist
RUN cargo build --release --locked

# ---- Stage 3: Runtime ----
FROM alpine:3.22
RUN apk add --no-cache git ca-certificates tini
WORKDIR /app
COPY --from=server /src/target/release/gitbase /app/gitbase
RUN addgroup -S gitbase && adduser -S -G gitbase gitbase && \
    mkdir -p /data && chown -R gitbase:gitbase /data
USER gitbase
ENTRYPOINT ["/sbin/tini", "--"]
CMD ["/app/gitbase"]
