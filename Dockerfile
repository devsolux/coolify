# coolify-rs server image: the API, the web UI and the database host agent.
#   docker build -t coolify-rs:local .        (make image; make trivy-image scans the result)
# The build context is an allowlist (.dockerignore). The toolchains are pinned, and the runtime runs as uid 9999.
# BuildKit's own Dockerfile frontend (Docker 23 or later) reads it; no frontend image is pulled.

# The web UI is static files, the same for every platform, so it is built once, on the build machine's platform.
FROM --platform=$BUILDPLATFORM node:24.23.0-alpine AS ui
WORKDIR /ui
# .npmrc refuses a Node.js older than "engines". No dependency needs its install script on Linux, so none runs.
COPY frontend/package.json frontend/package-lock.json frontend/.npmrc ./
RUN --mount=type=cache,target=/root/.npm npm ci --ignore-scripts --no-audit --no-fund
COPY frontend/ ./
RUN npm run check && npm run build

FROM rust:1.100.1-slim-bookworm AS build
ARG TARGETPLATFORM
WORKDIR /src
# The image's own toolchain, the release rust-toolchain.toml pins. Naming it keeps rustup from installing what only
# development needs (clippy, rustfmt, wasm32-wasip2). The agent is built for both Linux architectures (ADR 0016).
ENV RUSTUP_TOOLCHAIN=1.100.1
RUN rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl
# CHANGELOG.md is compiled into the server: What's New shows the release notes of the build (ADR 0020).
COPY Cargo.toml Cargo.lock rust-toolchain.toml CHANGELOG.md ./
COPY .cargo/config.toml .cargo/
COPY apps apps
COPY crates crates
COPY compat/api/upstream-routes.json compat/api/
COPY compat/baseline compat/baseline
COPY templates/service-templates-latest.json templates/
COPY scripts/dbhost-agent.sh scripts/
# target/ and cargo's downloads are cache mounts (one target/ per platform), so the binaries are copied out in the
# same step.
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=coolify-rs-target-$TARGETPLATFORM,target=/src/target,sharing=locked \
    cargo build --release --locked -p coolify-rs \
 && cp target/release/coolify-rs /coolify-rs \
 && ./scripts/dbhost-agent.sh /dbhost

FROM debian:bookworm-slim
ARG TARGETARCH
# cloudflared is the SSH ProxyCommand of servers behind a Cloudflare tunnel. The version is the one Coolify's image
# ships; the checksums are those of its GitHub release.
ARG CLOUDFLARED_VERSION=2026.11.2
ARG CLOUDFLARED_SHA256_AMD64=56f13335143ec0e22772963290683a84a04114a35ec64cbc794a4d39ff9bb8cf
ARG CLOUDFLARED_SHA256_ARM64=04a7b7f08bce85d56b26ffe1fdbfbb21a074495a363d16f0783c40e25b5c5281
# openssh-client: remote execution runs the system ssh (ADR 0009). curl: the public IP lookup and S3 checks.
# tini is process 1: it forwards the stop signal and reaps the processes that ssh's ProxyCommand leaves behind.
# The upgrade takes Debian's security fixes that the base image tag does not have yet (`make trivy-image`).
# Uid and gid 9999 own /data/coolify on the host, as for Coolify's image; the server needs no setuid program.
RUN set -eux; \
    apt-get update; \
    DEBIAN_FRONTEND=noninteractive apt-get upgrade -y --no-install-recommends; \
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends ca-certificates curl openssh-client tini; \
    rm -rf /var/lib/apt/lists/*; \
    case "$TARGETARCH" in \
      amd64) sum="$CLOUDFLARED_SHA256_AMD64" ;; \
      arm64) sum="$CLOUDFLARED_SHA256_ARM64" ;; \
      *) echo "no cloudflared for architecture '$TARGETARCH'" >&2; exit 1 ;; \
    esac; \
    curl -fsSL --proto '=https' --proto-redir '=https' --tlsv1.2 -o /usr/local/bin/cloudflared \
      "https://github.com/cloudflare/cloudflared/releases/download/${CLOUDFLARED_VERSION}/cloudflared-linux-${TARGETARCH}"; \
    echo "${sum}  /usr/local/bin/cloudflared" | sha256sum -c -; \
    chmod 0755 /usr/local/bin/cloudflared; \
    groupadd --system --gid 9999 coolify-rs; \
    useradd --system --uid 9999 --gid 9999 --home-dir /data/coolify-rs --no-create-home coolify-rs; \
    install -d -o 9999 -g 9999 -m 0700 /data/coolify-rs; \
    find / -xdev -perm /6000 -type f -exec chmod a-s {} +
COPY --from=build /coolify-rs /usr/local/bin/coolify-rs
COPY --from=ui /ui/dist /usr/share/coolify-rs/ui
COPY --from=build /dbhost /usr/share/coolify-rs/dbhost
COPY templates/service-templates-latest.json /usr/share/coolify-rs/templates/service-templates-latest.json
LABEL org.opencontainers.image.title="coolify-rs" \
      org.opencontainers.image.description="Coolify's API, web UI and server automation in one Rust binary." \
      org.opencontainers.image.source="https://github.com/devsolux/coolify" \
      org.opencontainers.image.documentation="https://github.com/devsolux/coolify/blob/main/docs/INSTALL.md" \
      org.opencontainers.image.licenses="Apache-2.0" \
      org.opencontainers.image.base.name="docker.io/library/debian:bookworm-slim" \
      io.coolify-rs.cloudflared.version="${CLOUDFLARED_VERSION}"
USER 9999:9999
# MIMALLOC_PURGE_DELAY=0: hand freed memory back at once, so a burst of large responses doesn't hold the peak.
ENV MIMALLOC_PURGE_DELAY=0 \
    COOLIFY_RS_LISTEN=0.0.0.0:8080 \
    COOLIFY_RS_UI_DIR=/usr/share/coolify-rs/ui \
    COOLIFY_RS_TEMPLATES_DIR=/usr/share/coolify-rs/templates \
    COOLIFY_RS_DBHOST_AGENTS=/usr/share/coolify-rs/dbhost \
    COOLIFY_RS_DATA_DIR=/data/coolify-rs
WORKDIR /data/coolify-rs
EXPOSE 8080 6002
HEALTHCHECK --interval=10s --timeout=3s --start-period=1m --retries=3 CMD ["/usr/local/bin/coolify-rs", "healthcheck"]
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/coolify-rs"]
CMD ["serve"]
