# ADR 0018: CI runs on the developer's machine; GitHub only releases and publishes

Status: accepted (2026-12-03)

## Context

`.github/workflows/ci.yml` ran fmt, clippy, every test with the live SSH tests, the web UI build, `npm audit`,
`cargo audit`, gitleaks, the container build and the upstream analysis. It already started only by hand
(`make github-ci`), so `make check` before a push was the real gate, and every hosted run cost GitHub Actions
minutes for checks the developer's machine (macOS on Apple silicon, with Docker) runs as well.

Two workflows have to stay on GitHub because a laptop should not do their work: `release.yml` pushes the amd64
and arm64 image to GHCR and publishes the GitHub release, and `registry.yml` signs the plugin registry with a key
that exists only in the `registry-signing` environment (ADR 0015).

## Decision

1. **No CI on GitHub.** `ci.yml` and `make github-ci` are removed. No workflow runs on `push`, `pull_request`,
   `pull_request_target` or `schedule`, and there is no Dependabot. `release.yml` and `registry.yml` start only on
   `workflow_dispatch`, from `make release` and `make registry-publish`, as before.
2. **The Makefile is the CI.** Each job of the removed workflow has a target:

   | Removed job | Local target |
   | --- | --- |
   | rust (fmt, clippy, plugins clippy, tests with the SSH host) | `make ci` (`make check` with the live SSH tests) |
   | frontend (type check, build) | `make check` (`check-frontend`) |
   | frontend `npm audit`, audit (`cargo audit`) | `make audit`, which also audits `plugins/Cargo.lock` |
   | secrets (gitleaks) | `make secrets` |
   | image (`docker build`) | `make image` (in `make ci`) |
   | upstream-analysis | `make upstream-analysis` |

   `make security` adds trivy over the repository (`make trivy-fs`: lockfiles and Dockerfiles) and over the image
   (`make trivy-image`), and actionlint and zizmor over the remaining workflows (`make lint-workflows`).
   Reviewed exceptions keep their reasons next to them: `.gitleaks.toml`, `.cargo/audit.toml`, `.trivyignore.yaml`.
3. **Git hooks are the automatic gates** (`.pre-commit-config.yaml`, installed by `make hooks`). Every hook is
   local and calls a Makefile target, so pre-commit downloads no hook code.
   - pre-commit: rustfmt, gitleaks on the staged changes, actionlint and zizmor when a workflow changes.
   - pre-push: `make check`, then trivy (`scripts/pre-push.sh`). `make check` records the working tree it passed
     on (`scripts/worktree-tree.sh`), so the push that `make github-push` and `make release` make right after their
     own `make check` does not run it a second time.
4. **The remaining workflows are hardened.** Top-level `permissions: contents: read`, write permissions only on
   the jobs that need them, every action pinned to a full commit SHA (the version in a comment), a `concurrency`
   group, `persist-credentials: false` on every checkout (the registry's push step gets the token for that one
   push only), and step outputs passed to scripts through `env`, never expanded into them. `make lint-workflows`
   must report nothing.

## Consequences

- Hosted CI minutes drop to the release and registry runs.
- The gates hold only where they run. A clone without `make hooks`, or a push with `--no-verify`, is unchecked,
  and nothing on GitHub catches it. AGENTS.md and CONTRIBUTING.md make `make check` before a push a rule.
- The checks run on arm64 macOS; CI ran on amd64 Linux. The release still builds and pushes both architectures
  on GitHub's native runners. `make image PLATFORM=linux/amd64` builds the amd64 image locally, under emulation.
  The release build (thin LTO, one codegen unit) needs about 8 GB in Docker's VM; with the dev Postgres and other
  containers running beside it, 8 GB ran out.
- Nothing scans on a schedule. A new advisory against a locked dependency shows up at the next `make security` or
  push (the pre-push hook runs trivy every time). A scheduled scan, if wanted, is a local `launchd` job, never a
  workflow `schedule`.
- Pinned actions do not update themselves. Moving one to a newer release means resolving the new tag's commit
  and updating the SHA and its comment; `make lint-workflows` checks the result.
- The rules of ADR 0001 (warnings denied, `cargo audit` and gitleaks) still hold; they run here instead.
