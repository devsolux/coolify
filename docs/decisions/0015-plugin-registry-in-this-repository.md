# ADR 0015: The plugin registry lives in this repository

Status: accepted (2026-12-02), amended (2026-12-09)

## Context

[ADR 0010](0010-plugins.md), section 7, chose a curated, signed index in a Git repository as the plugin
registry. Three things have to agree for that index to be trustworthy:

- the registry entries;
- the coolify-rs that reviews and signs them, which must understand the newest plugin interface;
- the signing key.

A separate repository would split them across two projects, two review flows and two sets of workflow
permissions. The first-party plugins are already built from this repository (`plugins/official`).

## Decision

1. **Where it lives.** The registry is the `registry/` folder of this repository (`devsolux/coolify` on GitHub).
   - `registry/plugins/<publisher>/<name>.toml` holds the entries.
   - `registry/dist/` holds the signed `index.json` and `index.json.sig`.
   - Instances fetch `https://raw.githubusercontent.com/devsolux/coolify/main/registry/dist` by
     default (`coolify_plugins::registry::DEFAULT_URL`).
2. **How it is published.** `.github/workflows/registry.yml` publishes the index, and it starts only by
   hand (`make registry-publish`), like CI and releases. It runs from `main` only, in two jobs:
   - **`review`**
     - It builds coolify-rs from the same commit.
     - It runs `coolify-rs plugin review` against the index the workflow published last: the newest index
       in the history of `registry/dist` that a compiled-in key signed (`scripts/registry-published.sh`).
       `registry/dist` at the reviewed commit must be exactly that index. The base therefore never comes
       from the change under review: we first took the tree of the commit that last changed
       `registry/dist/index.json`, and a change that also touched the index became its own base and
       showed no plugin changes.
     - It rebuilds every new version with `scripts/registry-rebuild.sh`: from the pinned commit, which a
       branch or tag of the source repository must contain (GitHub serves fork and pull-request commits
       through the parent's URL too), in the pinned builder, with the rebuilt bytes and the published
       download both checked against `sha256`, then `coolify-rs plugin check`.
     - This job runs the publishers' build commands, so it has no secret and read-only permissions.
   - **`publish`**
     - It runs only after `review` passes, in the `registry-signing` environment, and builds its own
       coolify-rs rather than trusting a binary from `review`.
     - It signs with `REGISTRY_SIGNING_KEY`, verifies the result with the keys compiled into coolify-rs,
       and commits `registry/dist` to `main`.
3. **First-party publisher.** `coolify-rs/` is reserved for the first-party plugins. Their versions must
   come from `https://github.com/devsolux/coolify` (`review::FIRST_PARTY_SOURCE`). Every other
   publisher must own its source repository, as ADR 0010 says. A GitHub account named `coolify-rs`
   therefore publishes nothing as first party.
4. **Keys.** The production key `coolify-rs-registry-2026-12` stays compiled in (`signing::PRODUCTION_KEYS`).
   Its secret half is the `REGISTRY_SIGNING_KEY` secret of this repository's `registry-signing`
   environment. Its first key, `coolify-rs-registry-2026`, was replaced in 1.0.1 (see the amendment).

## Consequences

- One review covers a registry change, the host code that reads it and the key that signs it. A change to
  the plugin interface and the registry entries that need it can land in one commit.
- `registry/dist` is a generated folder in this repository, written only by the workflow's commit.
  `make github-pull` brings that commit in.
- Publishing is a deliberate act: a push changes nothing that instances fetch until a maintainer runs
  `make registry-publish`.
- Third-party submissions arrive as patches or pull requests against `registry/plugins`. Before they land,
  a maintainer runs `make registry-review`. The workflow repeats every check before it signs.
- The registry is empty until the first versions are built, published and recorded with their real
  `sha256`. Until then the catalogue lists nothing.

## Amendment (2026-12-09): the first key was replaced

The secret half of `coolify-rs-registry-2026`, the key 1.0.0 trusts, was lost before it was stored in the
`registry-signing` environment, so no index was ever signed with it, and the first `make registry-publish` stopped
at its signing step. A coolify-rs trusts only its compiled-in keys, so the only way out was a release: 1.0.1 trusts
`coolify-rs-registry-2026-12` (valid until 2028-12-31) instead. The old key is removed rather than kept beside it:
nobody can sign with it now, and whoever finds its secret half later must not be able to either. An instance on 1.0.0
cannot verify any index; it needs 1.0.1.

The secret half of a registry key exists in two places: the `REGISTRY_SIGNING_KEY` secret, which GitHub never
shows again, and an offline copy kept by the maintainer. A key is rotated as before: ship the successor in a
release well before the current key's `not_after`, then switch the secret.
