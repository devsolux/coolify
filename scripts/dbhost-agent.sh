#!/bin/sh
# Builds the database host agent (apps/coolify-dbhost, ADR 0016) for x86_64 and aarch64 Linux (musl) and writes
# what COOLIFY_RS_DBHOST_AGENTS reads: coolify-dbhost-x86_64, coolify-dbhost-aarch64 and their SHA256SUMS.
#   scripts/dbhost-agent.sh [out-dir]      default target/dbhost-agent
# The release image runs it too (Dockerfile), so every image carries both builds.
set -eu
OUT="${1:-target/dbhost-agent}"
TARGET_DIR="${CARGO_TARGET_DIR:-target}"
cargo build --locked --profile dbhost-agent -p coolify-dbhost-agent \
  --target x86_64-unknown-linux-musl --target aarch64-unknown-linux-musl
mkdir -p "$OUT"
for arch in x86_64 aarch64; do
  cp "$TARGET_DIR/$arch-unknown-linux-musl/dbhost-agent/coolify-dbhost" "$OUT/coolify-dbhost-$arch"
  chmod 0755 "$OUT/coolify-dbhost-$arch"
done
cd "$OUT"
if command -v sha256sum >/dev/null 2>&1; then
  sha256sum coolify-dbhost-x86_64 coolify-dbhost-aarch64 > SHA256SUMS
else
  shasum -a 256 coolify-dbhost-x86_64 coolify-dbhost-aarch64 > SHA256SUMS
fi
cat SHA256SUMS
