# coolify-rs · checks, commits, pushes and releases, as CONTRIBUTING.md describes them.
#
# `main` is the only branch, here and on GitHub. A change is checked here (make check), committed to
# main and pushed. CI runs on this machine, never on GitHub (ADR 0018): `make ci` and `make security`,
# and the git hooks from `make hooks`. The GitHub workflows release and publish only, and start only
# by hand: a release with `make release VERSION=x.y.z`, the plugin registry with
# `make registry-publish`. A push or a tag starts nothing.
#
# These targets never force push, never rewrite history and never skip a hook. Works with the GNU
# Make 3.81 that macOS ships.
#
#   make help
#   make setup
#   make check
#   make ci && make security
#   make github-push MSG='Keep backups until the retention date' WHY='Upstream keeps them ...'
#   make release VERSION=1.0.1

SHELL := /bin/bash
.DEFAULT_GOAL := help
# Make 3.81 has no .SHELLFLAGS: recipes of more than one command start with this instead.
STRICT := set -euo pipefail

GITHUB_ORG  ?= devsolux
GITHUB_REPO ?= coolify
GITHUB_FULL ?= $(GITHUB_ORG)/$(GITHUB_REPO)
# Used by github-remote-ssh, when origin is added by hand instead of by `gh repo create`.
GIT_REMOTE_SSH ?= git@github.com:$(GITHUB_FULL).git
MAIN ?= main

# Arguments, given on the command line only (`:=`, so a VERSION in the environment is ignored):
#   github-push: the commit's imperative subject (MSG) and the body explaining why (WHY)
#   release*:    the version being released (VERSION=x.y.z)
MSG :=
WHY :=
export MSG WHY
VERSION :=

# The checkout this Makefile is in, wherever make runs from.
ROOT := $(patsubst %/,%,$(dir $(abspath $(firstword $(MAKEFILE_LIST)))))

# The pinned Rust toolchain. A cargo earlier on PATH (Homebrew, a distribution) ignores
# rust-toolchain.toml, so rustup's copy of the pinned toolchain goes first when it is installed.
TOOLCHAIN     := $(shell sed -n 's/^channel *= *"\(.*\)"/\1/p' '$(ROOT)/rust-toolchain.toml')
RUSTUP_DIR    := $(or $(RUSTUP_HOME),$(HOME)/.rustup)
TOOLCHAIN_BIN := $(firstword $(wildcard $(RUSTUP_DIR)/toolchains/$(TOOLCHAIN)-*/bin))
ifneq ($(TOOLCHAIN_BIN),)
export PATH := $(TOOLCHAIN_BIN):$(PATH)
endif

# What github-push and release run first. Nothing checks a push on GitHub, so this is the gate.
CHECKS = $(MAKE) --no-print-directory check
RUN_CHECKS = if ! $(CHECKS); then echo "error: the checks failed; nothing was committed, tagged or pushed"; exit 1; fi

# The tree make check last passed on (scripts/worktree-tree.sh), read by scripts/pre-push.sh.
CHECKED_STAMP := target/.checked-tree

# The image `make image` builds and `make trivy-image` scans. PLATFORM=linux/amd64 builds the other
# architecture the release publishes (slow on Apple silicon: it is emulated).
IMAGE_TAG ?= coolify-rs:local
PLATFORM  ?=

# Paths github-push refuses to commit. Test fixtures are deliberate and excluded.
SECRET_PATHS := '.env' '*/.env' '.env.*' '*/.env.*' '*.pem' '*.p12' '*.p8' '*.key' '*.keystore' '*.jks' \
	'id_rsa' '*/id_rsa' 'id_ed25519' '*/id_ed25519' '.claude/settings.local.json' \
	':!*.env.example' ':!crates/*/tests/fixtures/*'

.PHONY: help setup setup-packages clean clean-all toolchain check check-rust check-plugins check-frontend \
	ci image fmt-check hooks upstream-analysis deps-ranges deps-ranges-check deps-outdated deps-update \
	security secrets secrets-staged audit trivy-fs trivy-image lint-workflows \
	git-check github-check github-auth require-repo require-origin require-clean require-main \
	require-pushed require-version git-init git-main github-initial-commit github-repo-create \
	github-remote-ssh github-verify github-bootstrap github-pull github-push github-runs \
	registry-review registry-publish release-check release release-publish dbhost-agent

help: ## Show the targets
	@awk 'BEGIN { FS = ":.*## " } /^[a-zA-Z0-9_-]+:.*## / { printf "  %-22s %s\n", $$1, $$2 }' $(MAKEFILE_LIST)

# ---------------------------------------------------------------------------------------------
# Setting up and cleaning a checkout. setup installs what building and testing need. clean removes what
# builds leave behind. clean-all removes that and everything setup installs, so make setup can follow it.
#
# They work in the checkout this Makefile is in, wherever make runs from. They remove only the paths named
# here, never a file git tracks. They keep .env files, the throwaway keys and logins in */secrets/, the
# upstream mirror (.upstream) and the migration engine's runs (.migration-runs, which resume). In Docker,
# clean drops the test databases that failed tests left in the dev Postgres (scripts/drop-test-databases.sh),
# and clean-all removes this repository's containers, volumes, networks and images (scripts/clean-docker.sh).
# Both keep what is shared: rustup's toolchains, cargo's and npm's download caches, Docker's build cache, the
# images other projects may use too, and everything of other projects.

# rust-toolchain.toml's components and targets, as rustup's comma-separated lists.
TOOLCHAIN_COMPONENTS := $(shell sed -n 's/^components *= *\[\(.*\)\]/\1/p' '$(ROOT)/rust-toolchain.toml' | tr -d '" ')
TOOLCHAIN_TARGETS    := $(shell sed -n 's/^targets *= *\[\(.*\)\]/\1/p' '$(ROOT)/rust-toolchain.toml' | tr -d '" ')

# What clean removes besides the workspaces' own Rust build output (cargo clean --workspace, which keeps
# the compiled dependencies): the web UI's build and Vite's cache, the agents and musl builds of
# make dbhost-agent, and cargo's scratch folders.
CLEAN_PATHS := frontend/dist frontend/node_modules/.vite target/dbhost-agent target/tmp target/registry-published \
	target/x86_64-unknown-linux-musl target/aarch64-unknown-linux-musl
# What clean-all removes on top: the Rust target folders, the npm packages and the test reports.
CLEAN_ALL_PATHS := target plugins/target frontend/node_modules compat/ui/node_modules \
	compat/ui/shots compat/diff/last-report.json compat/bench/results-quick.json compat/bench/.*.json
# Python's caches, beside the scripts that left them.
CLEAN_PYCACHE := find scripts compat crates -name node_modules -prune -o -type d -name __pycache__ -prune -exec rm -rf -- {} +

setup: ## Install packages fresh: the pinned Rust toolchain with its targets, both workspaces' crates, the npm packages
	@command -v rustup >/dev/null 2>&1 || { echo "error: rustup is required: https://rustup.rs"; exit 1; }
	@command -v npm >/dev/null 2>&1 || { echo "error: Node.js $$(cat '$(ROOT)/.nvmrc') or newer is required (.nvmrc)"; exit 1; }
	rustup toolchain install $(TOOLCHAIN) --profile minimal --component $(TOOLCHAIN_COMPONENTS) --target $(TOOLCHAIN_TARGETS)
	@$(MAKE) --no-print-directory -C '$(ROOT)' setup-packages
	@echo "Next: make hooks (the git hooks; needs pre-commit), then make check (needs Docker)."

# A make of its own, so that it finds the toolchain setup has just installed.
setup-packages: toolchain
	cd '$(ROOT)' && cargo fetch --locked
	cd '$(ROOT)/plugins' && cargo fetch --locked
	cd '$(ROOT)/frontend' && npm ci --no-audit --no-fund
	cd '$(ROOT)/compat/ui' && npm ci --no-audit --no-fund

clean: toolchain ## Remove build output and caches: the workspaces' own Rust builds (not their dependencies), the web UI build, the agents, the test databases
	@$(STRICT); shopt -s nullglob; cd '$(ROOT)'; \
	if [ -d target ]; then cargo clean --workspace --quiet; fi; \
	if [ -d plugins/target ]; then (cd plugins && cargo clean --workspace --quiet); fi; \
	rm -rf -- $(CLEAN_PATHS); \
	$(CLEAN_PYCACHE); \
	./scripts/drop-test-databases.sh || echo "note: the test databases in the dev Postgres could not be dropped" >&2; \
	echo "Removed the build output and caches. The compiled dependencies stay in target/; make clean-all removes them too."

clean-all: ## make clean and everything installed: node_modules, the Rust target folders, dev instances, test reports, this repository's Docker containers, volumes and images. Keeps .env files
	@$(STRICT); shopt -s nullglob; cd '$(ROOT)'; \
	rm -rf -- $(CLEAN_PATHS) $(CLEAN_ALL_PATHS); \
	$(CLEAN_PYCACHE); \
	instances="$${HOME:?}/.cache/coolify-rs-dev"; \
	for dir in "$$instances"/*/; do \
	  dir=$${dir%/}; \
	  if pgrep -f "$$dir/coolify-rs serve" >/dev/null; then \
	    echo "Kept $$dir: its dev instance is running (scripts/dev-server.sh)."; \
	  else \
	    rm -rf -- "$$dir"; \
	  fi; \
	done; \
	if [ -d "$$instances" ]; then rmdir -- "$$instances" 2>/dev/null || true; fi; \
	./scripts/clean-docker.sh; \
	echo "Removed the build output, the installed packages, the dev instances and the test reports. make setup installs the packages again;"; \
	echo "make check starts the dev Postgres, and scripts/reference-up.sh and scripts/reference-seed.sh set up the reference instance."

# ---------------------------------------------------------------------------------------------
# Checks: the gate before every push (AGENTS.md). The pre-push hook runs it too.

toolchain: ## Check that the pinned Rust toolchain and its wasm32-wasip2 target are in use
	@$(STRICT); \
	have=$$(cargo --version | awk '{ print $$2 }'); \
	if [ "$$have" != "$(TOOLCHAIN)" ]; then \
	  echo "error: cargo $$have is first on PATH, but rust-toolchain.toml pins $(TOOLCHAIN). Install it with make setup, or:"; \
	  echo "  rustup toolchain install $(TOOLCHAIN) --profile minimal --component $(TOOLCHAIN_COMPONENTS) --target $(TOOLCHAIN_TARGETS)"; \
	  echo "and this Makefile puts it first on PATH."; \
	  exit 1; \
	fi; \
	if [ ! -d "$$(rustc --print sysroot)/lib/rustlib/wasm32-wasip2" ]; then \
	  echo "error: the wasm32-wasip2 target is missing; plugins/ and the plugin tests need it. Install it with:"; \
	  echo "  rustup target add wasm32-wasip2 --toolchain $(TOOLCHAIN)"; \
	  exit 1; \
	fi; \
	echo "Rust $(TOOLCHAIN) with wasm32-wasip2."

check-rust: toolchain ## fmt, clippy -D warnings and every test, on the dev Postgres (./scripts/test.sh; needs Docker)
	./scripts/test.sh
	@if [ -z "$${COOLIFY_RS_TEST_SSH:-}" ]; then \
	  echo "note: COOLIFY_RS_TEST_SSH is not set, so the live SSH tests returned early (AGENTS.md shows how to run them)."; \
	fi

check-plugins: toolchain ## clippy -D warnings for the plugins workspace (wasm32-wasip2)
	cd plugins && cargo clippy --target wasm32-wasip2 --all-targets --locked -- -D warnings

check-frontend: ## Type-check and build the web UI from a clean install
	cd frontend && npm ci && npm run check && npm run build

# Records the tree it passed on, so the pre-push hook right after it (make github-push, make release)
# does not run it again.
check: ## Every check a change needs before it is pushed: check-rust, check-plugins, check-frontend
	@$(STRICT); \
	tree=$$(scripts/worktree-tree.sh); \
	$(MAKE) --no-print-directory check-rust check-plugins check-frontend; \
	mkdir -p $(dir $(CHECKED_STAMP)); \
	printf '%s\n' "$$tree" > $(CHECKED_STAMP)

fmt-check: toolchain ## rustfmt --check for both Rust workspaces (the pre-commit hook)
	cargo fmt --all --check
	cd plugins && cargo fmt --all --check

# ---------------------------------------------------------------------------------------------
# Local CI (ADR 0018). There is no CI on GitHub: these targets and the git hooks replace it.

ci: toolchain ## The full local CI: make check with the live SSH tests, then the container image
	./scripts/testing-host-up.sh
	COOLIFY_RS_TEST_SSH=127.0.0.1:$${COOLIFY_RS_TEST_SSH_PORT:-2223} \
	COOLIFY_RS_TEST_SSH_KEY="$(CURDIR)/compat/testing-host/secrets/id_ed25519" \
	  $(MAKE) --no-print-directory check
	$(MAKE) --no-print-directory image

# --load puts the image in the local image store whichever buildx builder is current. The release build
# needs about 8 GB in Docker's VM (Docker Desktop: Settings, Resources).
image: ## Build the container image as IMAGE_TAG (default coolify-rs:local), for PLATFORM if given
	docker build --load $(if $(PLATFORM),--platform $(PLATFORM)) -t $(IMAGE_TAG) .

security: secrets audit trivy-fs trivy-image lint-workflows ## Every security scan: secrets, dependencies, image, workflows

secrets: ## gitleaks over the whole git history (reviewed findings: .gitleaks.toml); prints findings redacted
	gitleaks git . --redact --no-banner --verbose --config .gitleaks.toml

secrets-staged: ## gitleaks over the staged changes (the pre-commit hook)
	gitleaks git . --staged --redact --no-banner --verbose --config .gitleaks.toml

audit: ## Known vulnerabilities in the dependencies: cargo audit (both workspaces; .cargo/audit.toml) and npm audit
	cargo audit
	cargo audit --file plugins/Cargo.lock
	cd frontend && npm audit --audit-level=high

trivy-fs: ## trivy over the repository: lockfiles and Dockerfiles (trivy.yaml; reviewed findings: .trivyignore.yaml)
	trivy fs --quiet .

trivy-image: image ## trivy over the image IMAGE_TAG (vulnerabilities that have a fix)
	trivy image --quiet --ignore-unfixed $(IMAGE_TAG)

lint-workflows: ## actionlint and zizmor over .github/workflows (the release workflows)
	actionlint
	zizmor --offline --no-progress .github/workflows

hooks: ## Install the git hooks of .pre-commit-config.yaml: pre-commit (fast) and pre-push (make check, trivy)
	pre-commit install --install-hooks

upstream-analysis: toolchain ## Analyse pending upstream commits (read-only mirror; report in .migration-runs)
	@$(STRICT); \
	if [ ! -d .upstream/coolify.git ]; then \
	  git clone --bare --filter=blob:none --no-single-branch https://github.com/coollabsio/coolify .upstream/coolify.git; \
	fi
	cargo run -q --locked -p coolify-port-cli --bin coolify-port -- sync
	cargo run -q --locked -p coolify-port-cli --bin coolify-port -- run

# ---------------------------------------------------------------------------------------------
# Dependencies (.claude/skills/dependencies/SKILL.md): ranges in the manifests, exact versions in
# the lockfiles. An update moves the lockfiles; an upgrade moves a range, one package at a time.

deps-ranges: ## Rewrite pinned versions in every Cargo.toml and package.json as ranges (scripts/dep-ranges.py)
	python3 -I scripts/dep-ranges.py --write

deps-ranges-check: ## Fail if a Cargo.toml or package.json pins a version (the pre-commit hook)
	python3 -I scripts/dep-ranges.py --check

deps-outdated: toolchain ## List newer releases: within the ranges, and behind a major version (changes nothing)
	cargo update --dry-run --verbose
	cd plugins && cargo update --dry-run --verbose
	cd frontend && npm outdated || true
	cd compat/ui && npm outdated || true

deps-update: toolchain ## Take every update within the ranges into the four lockfiles; then make check && make security
	cargo update
	cd plugins && cargo update
	cd frontend && npm update --ignore-scripts --no-audit --no-fund
	cd compat/ui && npm update --ignore-scripts --no-audit --no-fund
	@echo "Next: read the lockfile diffs (git diff -- '*.lock' '*package-lock.json'), then make check && make security."

dbhost-agent: toolchain ## Build the database host agent for x86_64 and aarch64 Linux into target/dbhost-agent
	./scripts/dbhost-agent.sh

# ---------------------------------------------------------------------------------------------
# Preconditions.

git-check:
	@command -v git >/dev/null 2>&1 || { echo "error: git is required"; exit 1; }

github-check: git-check
	@command -v gh >/dev/null 2>&1 || { echo "error: GitHub CLI (gh) is required: https://cli.github.com"; exit 1; }

require-repo: git-check
	@git rev-parse --git-dir >/dev/null 2>&1 || { echo "error: not a git repository (run: make git-init)"; exit 1; }
	@# A lock is either a running git command or what an interrupted one left behind. Only a
	@# person can tell which, so nothing is removed here.
	@if test -f "$$(git rev-parse --git-dir)/index.lock"; then \
	  echo "error: $$(git rev-parse --git-dir)/index.lock exists. Wait for the other git command, or remove the file if none is running."; \
	  exit 1; \
	fi

require-origin: require-repo
	@git remote get-url origin >/dev/null 2>&1 || { echo "error: no origin remote (run: make github-repo-create or make github-remote-ssh)"; exit 1; }

require-clean: require-repo
	@if [ -n "$$(git status --porcelain)" ]; then echo "error: the worktree has uncommitted changes; commit them first (make github-push)"; exit 1; fi

require-main: require-repo
	@BRANCH=$$(git symbolic-ref --quiet --short HEAD 2>/dev/null || true); \
	if [ "$$BRANCH" != "$(MAIN)" ]; then \
	  echo "error: $(MAIN) is the only branch; refusing on '$${BRANCH:-detached HEAD}'"; \
	  exit 1; \
	fi

# The commit a workflow or a release is about is the one on GitHub.
require-pushed: require-main require-origin
	@$(STRICT); \
	git fetch --quiet origin $(MAIN); \
	if [ "$$(git rev-parse HEAD)" != "$$(git rev-parse refs/remotes/origin/$(MAIN))" ]; then \
	  echo "error: $(MAIN) and origin/$(MAIN) differ; push first (make github-push) or pull (make github-pull)"; \
	  exit 1; \
	fi

require-version:
	@if ! printf '%s' "$(VERSION)" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$$'; then \
	  echo "error: give the release as VERSION=<major>.<minor>.<patch>"; exit 1; \
	fi

# ---------------------------------------------------------------------------------------------
# Repository setup.

github-auth: github-check ## Sign the GitHub CLI in (interactive, once per machine)
	gh auth login

git-init: git-check ## Create the repository with main as its branch, if there is none
	@if git rev-parse --git-dir >/dev/null 2>&1; then \
	  echo "Git repository already initialized."; \
	else \
	  git init -b $(MAIN); \
	fi

git-main: require-repo ## Make sure the current branch is main (renames only a repository without commits)
	@BRANCH=$$(git symbolic-ref --quiet --short HEAD 2>/dev/null || true); \
	if [ "$$BRANCH" = "$(MAIN)" ]; then \
	  echo "Already on $(MAIN)."; \
	elif ! git rev-parse --verify --quiet HEAD >/dev/null; then \
	  git symbolic-ref HEAD refs/heads/$(MAIN); \
	  echo "Branch set to $(MAIN) (no commits yet)."; \
	else \
	  echo "error: on '$${BRANCH:-detached HEAD}', and the repository has commits. Bring the work to $(MAIN) with a fast-forward or a merge; a branch is not renamed over $(MAIN)."; \
	  exit 1; \
	fi

github-initial-commit: require-main ## First commit, only when there is no history yet
	@if git rev-parse --verify --quiet HEAD >/dev/null; then \
	  echo "Repository already has commits; skipping the initial commit."; \
	else \
	  $(STRICT); \
	  git add -A; \
	  if git diff --cached --quiet; then \
	    echo "error: nothing to commit"; exit 1; \
	  fi; \
	  git commit -m "Initial commit"; \
	fi

github-repo-create: github-check require-main ## Create the private repository on GitHub and push main
	@if git remote get-url origin >/dev/null 2>&1; then \
	  echo "Remote origin already exists:"; \
	  git remote -v; \
	  echo "Skipping gh repo create. Run: make github-push"; \
	else \
	  gh repo create "$(GITHUB_FULL)" --private --source=. --remote=origin --push; \
	fi

github-remote-ssh: require-repo ## Add origin over SSH by hand (only if origin is missing)
	@if git remote get-url origin >/dev/null 2>&1; then \
	  echo "error: origin is already set:"; git remote -v; exit 1; \
	fi
	git remote add origin "$(GIT_REMOTE_SSH)"
	@echo "Added origin $(GIT_REMOTE_SSH). Next: make github-push"

github-verify: require-repo ## Show remotes and branches; fail if any branch but main exists
	@echo "=== remotes ==="; git remote -v
	@echo "=== branches ==="; git branch -a
	@if git remote get-url origin >/dev/null 2>&1; then git fetch --prune --quiet origin; fi
	@EXTRA=$$(git for-each-ref --format='%(refname:short)' refs/heads refs/remotes \
	  | grep -v -e '^$(MAIN)$$' -e '^origin/$(MAIN)$$' -e '^origin/HEAD$$' -e '^origin$$' || true); \
	if [ -n "$$EXTRA" ]; then \
	  echo "error: $(MAIN) is the only branch, but these exist:"; echo "$$EXTRA" | sed 's/^/  /'; \
	  exit 1; \
	fi
	@echo "$(MAIN) is the only branch."

# Sequential on purpose (safe with make -j): init, main, first commit, create on GitHub, verify.
github-bootstrap: ## New machine or new repository: init, first commit, create on GitHub, verify
	@$(MAKE) github-check
	@$(MAKE) git-init
	@$(MAKE) git-main
	@$(MAKE) github-initial-commit
	@$(MAKE) github-repo-create
	@$(MAKE) github-verify

# ---------------------------------------------------------------------------------------------
# Day to day.

# Brings origin/main into the local main.
# - Same commit, or local commits ahead: nothing to do.
# - GitHub is ahead: fast-forward.
# - Both have commits the other lacks: a normal merge. Never a rebase, never a reset.
# - The worktree must be clean before anything is changed.
github-pull: require-main require-origin ## Bring origin/main into main (fast-forward, else a normal merge)
	@$(STRICT); \
	git fetch --quiet origin $(MAIN) 2>/dev/null || { echo "origin has no $(MAIN) yet; nothing to pull."; exit 0; }; \
	LOCAL=$$(git rev-parse --verify --quiet HEAD || true); \
	REMOTE=$$(git rev-parse --verify --quiet refs/remotes/origin/$(MAIN) || true); \
	if [ -z "$$REMOTE" ]; then \
	  echo "origin has no $(MAIN) yet; nothing to pull."; \
	elif [ "$$LOCAL" = "$$REMOTE" ]; then \
	  echo "Already up to date ($$LOCAL)."; \
	elif [ -n "$$LOCAL" ] && git merge-base --is-ancestor "$$REMOTE" "$$LOCAL"; then \
	  echo "$(MAIN) already contains origin/$(MAIN); nothing to pull."; \
	elif [ -n "$$(git status --porcelain)" ]; then \
	  echo "error: origin/$(MAIN) has new commits, but the worktree is not clean. Commit first (make github-push does both)."; \
	  exit 1; \
	elif [ -z "$$LOCAL" ] || git merge-base --is-ancestor "$$LOCAL" "$$REMOTE"; then \
	  git merge --ff-only refs/remotes/origin/$(MAIN); \
	  echo "Fast-forwarded $(MAIN) to $$REMOTE."; \
	else \
	  git merge --no-edit refs/remotes/origin/$(MAIN); \
	  echo "Merged origin/$(MAIN) into $(MAIN). Run make check before pushing."; \
	fi

# Runs every check, commits everything that changed, and pushes main.
# - Refuses on any branch but main, and without MSG and WHY when there is something to commit.
# - Refuses to commit files that look like secrets. Hooks run; nothing is skipped.
# - A rejected push is integrated with a fast-forward or a normal merge, checked again and pushed
#   again. It is never forced.
# - The push starts no workflow. The pre-push hook, when installed (make hooks), finds make check
#   already passed on this tree and runs only trivy.
github-push: require-main require-origin ## Check, commit and push main: MSG='<imperative subject>' WHY='<why>'
	@if [ -n "$$(git status --porcelain)" ] && { [ -z "$$MSG" ] || [ -z "$$WHY" ]; }; then \
	  echo "error: there are changes to commit. Usage: make github-push MSG='<imperative subject>' WHY='<why the change is needed>'"; \
	  exit 1; \
	fi
	@$(STRICT); $(RUN_CHECKS)
	@$(STRICT); \
	if [ -n "$$(git status --porcelain)" ]; then \
	  git add -A; \
	  SECRETS=$$(git diff --cached --name-only -- $(SECRET_PATHS)); \
	  if [ -n "$$SECRETS" ]; then \
	    git reset --quiet; \
	    echo "error: refusing to commit files that hold secrets:"; echo "$$SECRETS" | sed 's/^/  /'; \
	    exit 1; \
	  fi; \
	  git diff --cached --stat; \
	  git commit -m "$$MSG" -m "$$WHY"; \
	else \
	  echo "Nothing to commit."; \
	fi
	@$(STRICT); \
	if git push -u origin $(MAIN); then \
	  exit 0; \
	fi; \
	echo "Push rejected. Integrating origin/$(MAIN) (fast-forward or a normal merge)."; \
	git fetch origin $(MAIN); \
	if git merge-base --is-ancestor HEAD refs/remotes/origin/$(MAIN); then \
	  git merge --ff-only refs/remotes/origin/$(MAIN); \
	else \
	  git merge --no-edit refs/remotes/origin/$(MAIN); \
	fi; \
	$(RUN_CHECKS); \
	git push -u origin $(MAIN)

github-runs: github-check require-repo ## Show the latest release and registry workflow runs on GitHub
	gh run list --limit 10

# ---------------------------------------------------------------------------------------------
# The plugin registry (registry/README.md). Commit and push the change to registry/plugins first.
# The registry workflow reviews it, rebuilds every new version, signs registry/dist and commits it
# to main; make github-pull then brings the signed index in.

registry-review: toolchain require-repo ## Review registry/ against the signed index the registry workflow published last, as the workflow does (no rebuild)
	@$(STRICT); \
	rm -rf target/registry-published; mkdir -p target; \
	scripts/registry-published.sh target/registry-published; \
	cargo run -q --locked -p coolify-rs -- plugin review registry --published target/registry-published

registry-publish: github-check require-pushed ## Start the registry workflow: review, rebuild, sign and publish registry/dist on main
	@$(STRICT); \
	gh workflow run registry.yml --ref $(MAIN); \
	echo "Started the registry workflow for $$(git rev-parse --short HEAD). Follow it with: make github-runs, then make github-pull"

# ---------------------------------------------------------------------------------------------
# Releases (CONTRIBUTING.md, "Branches and releases"). Before `make release`, set VERSION in
# Cargo.toml (then build, so Cargo.lock follows), frontend/package.json
# (`npm version <version> --no-git-tag-version`) and scripts/install/versions.json, write
# docs/releases/v<version>.md, and commit and push main.

release-check: require-version ## Check that the version files and release notes all say VERSION
	@$(STRICT); \
	v="$(VERSION)"; fail=0; \
	agree() { if [ "$$2" != "$$v" ]; then echo "  $$1 says '$$2'"; fail=1; fi; }; \
	agree "Cargo.toml [workspace.package]" "$$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)"; \
	agree "Cargo.lock (coolify-rs)" "$$(awk '/^name = "coolify-rs"$$/ { getline; gsub(/version = |"/, ""); print }' Cargo.lock)"; \
	agree "frontend/package.json" "$$(node -p "require('./frontend/package.json').version")"; \
	agree "scripts/install/versions.json coolify.v4" "$$(node -p "require('./scripts/install/versions.json').coolify.v4.version")"; \
	if [ ! -s "docs/releases/v$$v.md" ]; then echo "  docs/releases/v$$v.md is missing or empty"; fail=1; fi; \
	if ! grep -E '^## \[[^]]+\] - [0-9]{4}-[0-9]{2}-[0-9]{2}$$' CHANGELOG.md | cut -d' ' -f2 | grep -Fx -- "[$$v]" >/dev/null; then \
	  echo "  CHANGELOG.md has no section '## [$$v] - <yyyy-mm-dd>'"; fail=1; \
	fi; \
	if [ "$$fail" -ne 0 ]; then echo "error: the release files do not all say $$v (see above)"; exit 1; fi; \
	echo "The version files and release notes all say $$v."

release: github-check require-version require-clean require-pushed release-check ## Check, tag main as vVERSION, push the tag and start the release workflow
	@$(STRICT); \
	if git rev-parse --verify --quiet "refs/tags/v$(VERSION)" >/dev/null || git ls-remote --exit-code --tags origin "refs/tags/v$(VERSION)" >/dev/null; then \
	  echo "error: v$(VERSION) is already tagged (make release-publish VERSION=$(VERSION) starts its workflow again)"; exit 1; \
	fi
	@$(STRICT); $(RUN_CHECKS)
	@$(STRICT); \
	git tag -a "v$(VERSION)" -m "coolify-rs $(VERSION)"; \
	git push origin "refs/tags/v$(VERSION)"; \
	$(MAKE) --no-print-directory release-publish VERSION=$(VERSION)

release-publish: github-check require-version require-origin ## Start the release workflow for the pushed tag vVERSION (again)
	@$(STRICT); \
	git ls-remote --exit-code --tags origin "refs/tags/v$(VERSION)" >/dev/null || { echo "error: origin has no tag v$(VERSION); run make release VERSION=$(VERSION)"; exit 1; }; \
	gh workflow run release.yml --ref "v$(VERSION)"; \
	echo "Started the release workflow for v$(VERSION). Follow it with: make github-runs, or gh run watch"
