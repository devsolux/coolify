# The plugin registry

coolify-rs's plugin catalogue comes from this folder. [ADR 0010](../docs/decisions/0010-plugins.md), section 7,
explains the design, and [PLUGINS.md](../docs/PLUGINS.md) explains how instances use it.

| Path | What it holds |
|---|---|
| `plugins/<publisher>/<name>.toml` | One file per plugin, listing its published versions. The id `<publisher>/<name>` comes from the path |
| `dist/index.json`, `dist/index.json.sig` | The signed index that instances fetch. Only the registry workflow writes it; never edit it by hand |

Instances fetch `https://raw.githubusercontent.com/devsolux/coolify/main/registry/dist` (the default of
`COOLIFY_RS_PLUGIN_REGISTRY_URL`). They accept the index only if a key compiled into coolify-rs signed it
(`crates/coolify-plugins/src/registry/signing.rs`).

## A plugin file

```toml
[[versions]]
version = "1.0.0"
source = "https://github.com/acme/deploy-stats"          # the publisher owns this repository
commit = "0123456789abcdef0123456789abcdef01234567"      # the exact commit that was reviewed
toolchain = "rust 1.100.1"
builder = "docker.io/library/rust:1.100.1@sha256:<digest>" # pinned by digest
sha256 = "<64 hex digits of the component>"
url = "https://example.com/deploy_stats.wasm"           # HTTPS, answered without a redirect

[versions.build]
dir = "."                                                # relative to the repository
command = "rustup target add wasm32-wasip2 && cargo build --release --locked --target wasm32-wasip2"
artifact = "target/wasm32-wasip2/release/deploy_stats.wasm"

[versions.manifest]                                      # the version's plugin.toml
id = "acme/deploy-stats"
name = "Deploy stats"
version = "1.0.0"
description = "Counts deployments."
license = "MIT"
api = "1"

[versions.manifest.capabilities]
events = ["deployment.succeeded"]
storage = true
```

- **Yanking a version.** Set `yanked = true` on it. New installs skip it, and installed copies keep running.
- **Revoking a plugin.** Add `revoked = { reason = "..." }` at the top of its file. Every instance switches it off at
  its next refresh and shows the reason.
- **Published versions are immutable.** Only `yanked` may change; add a new version instead.
- `coolify-rs/` is reserved for the first-party plugins in [`plugins/official`](../plugins/official).

## Publishing

1. Add or change the plugin file, then run `make registry-review`. It runs the same checks as the workflow, except
   the rebuild: metadata and license, typosquatting, immutability, the capability diff, and the review tier. It needs
   the full git history (`scripts/registry-published.sh` refuses a shallow clone), and refuses:
   - a change that touches `dist/`, which only the workflow writes;
   - a new publisher whose name looks like "coolify" (`coolify-labs`, `c00lify`);
   - a manifest whose `source` is not the repository the version is built from.
2. Get the review the tier asks for (ADR 0010, section 7). For example, any new `http` host or UI panel needs two
   maintainers.
3. Commit and push `main` (`make github-push`).
4. Run `make registry-publish`. It starts `.github/workflows/registry.yml`, which never starts on its own. The
   workflow does the following:
   - It reviews the change again against the index it published last: the newest index in the history of `dist/`
     that a trusted key signed, which `dist/` must still be exactly.
   - It rebuilds every new version from its pinned commit in its pinned builder (`scripts/registry-rebuild.sh`). The
     commit must be on a branch or tag of the source repository, not only on a pull request.
     The rebuilt bytes and the published download must both match `sha256`.
   - It runs `coolify-rs plugin check` on the component.
   - It signs `dist/` with the `registry-signing` key, verifies the result with the keys compiled into coolify-rs,
     and commits it to `main`.
5. Run `make github-pull` to bring the signed index in.

## The signing key

The secret half is the `REGISTRY_SIGNING_KEY` secret of this repository's `registry-signing` environment. Its value
is the JSON file that `coolify-rs plugin keygen` writes. Only the `publish` job of the registry workflow can read
it. The public half, with its `not_after` date, is compiled into coolify-rs as `PRODUCTION_KEYS`. To rotate the
key, ship the successor in a coolify-rs release well before that date, then replace the secret.

The development key, `coolify-rs-dev-insecure`, signs test registries only. Its secret half is committed in
`crates/coolify-plugins/tests/fixtures/`, so no instance trusts it by default.
