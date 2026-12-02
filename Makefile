# coolify · git and GitHub helpers. Everything else is a pnpm script (see AGENTS.md).
#
# `main` is the only branch, here and on GitHub. These targets never force push, never rewrite
# history and never skip a hook. Works with the GNU Make 3.81 that macOS ships.
#
#   make help
#   make github-push GITHUB_COMMIT_MSG='<scope>: <what changed>'

SHELL := /bin/bash
.DEFAULT_GOAL := help
# Make 3.81 has no .SHELLFLAGS: recipes of more than one command start with this instead.
STRICT := set -euo pipefail

GITHUB_ORG  ?= devsolux
GITHUB_REPO ?= coolify
GITHUB_FULL ?= $(GITHUB_ORG)/$(GITHUB_REPO)
# Used by github-remote-ssh, when origin is added by hand instead of by `gh repo create`.
GIT_REMOTE_SSH ?= git@github.com:$(GITHUB_FULL).git

# Commit subject for github-push: `<scope>: <what changed>`, where the scope is one of the
# types the commit-msg hook accepts (scripts/check-commit-msg.ts).
GITHUB_COMMIT_MSG ?=
export GITHUB_COMMIT_MSG

# What `check` and `github-push` run. Both must pass before anything is committed or pushed.
CHECKS ?= pnpm check && pnpm check:workflows
CHECKS_PASSED ?= pnpm check, pnpm check:workflows
RUN_CHECKS = if ! ( $(CHECKS) ); then echo "error: the checks failed; nothing was committed or pushed"; exit 1; fi

.PHONY: help check git-check github-check github-auth git-init git-main require-repo \
	require-main require-origin github-initial-commit github-repo-create github-remote-ssh \
	github-verify github-pull github-push github-bootstrap github-workflow

help: ## Show the targets
	@awk 'BEGIN { FS = ":.*## " } /^[a-zA-Z0-9_-]+:.*## / { printf "  %-24s %s\n", $$1, $$2 }' $(MAKEFILE_LIST)

check: ## Run every check a commit needs (pnpm check and the workflow secret allow-list)
	@$(STRICT); $(RUN_CHECKS)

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

require-main: require-repo
	@BRANCH=$$(git symbolic-ref --quiet --short HEAD 2>/dev/null || true); \
	if [ "$$BRANCH" != "main" ]; then \
		echo "error: main is the only branch; refusing on '$${BRANCH:-detached HEAD}'"; \
		exit 1; \
	fi

require-origin: require-repo
	@git remote get-url origin >/dev/null 2>&1 || { echo "error: no origin remote (run: make github-repo-create or make github-remote-ssh)"; exit 1; }

github-auth: github-check ## Sign the GitHub CLI in (interactive, once per machine)
	gh auth login

git-init: git-check ## Create the repository with main as its branch, if there is none
	@if git rev-parse --git-dir >/dev/null 2>&1; then \
		echo "Git repository already initialized."; \
	else \
		git init -b main; \
	fi

git-main: require-repo ## Make sure the current branch is main (renames only a repository without commits)
	@BRANCH=$$(git symbolic-ref --quiet --short HEAD 2>/dev/null || true); \
	if [ "$$BRANCH" = "main" ]; then \
		echo "Already on main."; \
	elif ! git rev-parse --verify --quiet HEAD >/dev/null; then \
		git symbolic-ref HEAD refs/heads/main; \
		echo "Branch set to main (no commits yet)."; \
	else \
		echo "error: on '$${BRANCH:-detached HEAD}', and the repository has commits. Bring the work to main with a fast-forward or a merge; a branch is not renamed over main."; \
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
		git commit -m "chore: initial commit"; \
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
	@if git remote get-url origin >/dev/null 2>&1; then git fetch --prune origin; fi
	@EXTRA=$$(git for-each-ref --format='%(refname:short)' refs/heads refs/remotes \
		| grep -v -e '^main$$' -e '^origin/main$$' -e '^origin/HEAD$$' -e '^origin$$' || true); \
	if [ -n "$$EXTRA" ]; then \
		echo "error: main is the only branch, but these exist:"; echo "$$EXTRA" | sed 's/^/  /'; \
		exit 1; \
	fi
	@echo "main is the only branch."

# Brings origin/main into the local main.
# - Same commit, or local commits ahead: nothing to do.
# - GitHub is ahead: fast-forward.
# - Both have commits the other lacks: a normal merge. Never a rebase, never a reset.
# - The worktree must be clean before anything is changed.
github-pull: require-main require-origin ## Bring origin/main into main (fast-forward, else a normal merge)
	@$(STRICT); \
	git fetch origin main 2>/dev/null || { echo "origin has no main yet; nothing to pull."; exit 0; }; \
	LOCAL=$$(git rev-parse --verify --quiet HEAD || true); \
	REMOTE=$$(git rev-parse --verify --quiet refs/remotes/origin/main || true); \
	if [ -z "$$REMOTE" ]; then \
		echo "origin has no main yet; nothing to pull."; \
	elif [ "$$LOCAL" = "$$REMOTE" ]; then \
		echo "Already up to date ($$LOCAL)."; \
	elif [ -n "$$LOCAL" ] && git merge-base --is-ancestor "$$REMOTE" "$$LOCAL"; then \
		echo "main already contains origin/main; nothing to pull."; \
	elif [ -n "$$(git status --porcelain)" ]; then \
		echo "error: origin/main has new commits, but the worktree is not clean. Commit first (make github-push does both)."; \
		exit 1; \
	elif [ -z "$$LOCAL" ] || git merge-base --is-ancestor "$$LOCAL" "$$REMOTE"; then \
		git merge --ff-only refs/remotes/origin/main; \
		echo "Fast-forwarded main to $$REMOTE."; \
	else \
		git merge --no-edit refs/remotes/origin/main; \
		echo "Merged origin/main into main. Run the checks before pushing."; \
	fi

# Runs every check, commits everything that changed, and pushes main.
# - Refuses on any branch but main, and without a commit message when there is something to
#   commit.
# - The hooks run (format, lint, secrets scan, commit message). Nothing is skipped.
# - A rejected push is integrated with a fast-forward or a normal merge, checked again and
#   pushed again. It is never forced.
github-push: github-check require-main require-origin ## Check, commit and push main: GITHUB_COMMIT_MSG='<scope>: <what changed>'
	@if [ -n "$$(git status --porcelain)" ] && [ -z "$$GITHUB_COMMIT_MSG" ]; then \
		echo "error: there are changes to commit. Usage: make github-push GITHUB_COMMIT_MSG='<scope>: <what changed>'"; \
		exit 1; \
	fi
	@$(STRICT); $(RUN_CHECKS)
	@$(STRICT); \
	if [ -n "$$(git status --porcelain)" ]; then \
		git add -A; \
		SECRETS=$$(git diff --cached --name-only -- '.env' '.env.*' '*.pem' '*.p12' '*.p8' '*.key' '*.keystore' '*.jks' ':!.env.example'); \
		if [ -n "$$SECRETS" ]; then \
			git reset --quiet; \
			echo "error: refusing to commit files that hold secrets:"; echo "$$SECRETS" | sed 's/^/  /'; \
			exit 1; \
		fi; \
		git commit -m "$$GITHUB_COMMIT_MSG" -m "Checks passed: $(CHECKS_PASSED)"; \
	else \
		echo "Nothing to commit."; \
	fi
	@$(STRICT); \
	if git push -u origin main; then \
		exit 0; \
	fi; \
	echo "Push rejected. Integrating origin/main (fast-forward or a normal merge)."; \
	git fetch origin main; \
	if git merge-base --is-ancestor HEAD refs/remotes/origin/main; then \
		git merge --ff-only refs/remotes/origin/main; \
	else \
		git merge --no-edit refs/remotes/origin/main; \
	fi; \
	$(RUN_CHECKS); \
	git push -u origin main

# Sequential on purpose (safe with make -j): init, main, first commit, create on GitHub, verify.
github-bootstrap: ## New machine or new repository: init, first commit, create on GitHub, verify
	@$(MAKE) github-check
	@$(MAKE) git-init
	@$(MAKE) git-main
	@$(MAKE) github-initial-commit
	@$(MAKE) github-repo-create
	@$(MAKE) github-verify

# CI and Security start on every push to main (ADR 0121). This starts one again on GitHub for the
# pushed main:
#   make github-workflow                        (CI)
#   make github-workflow WORKFLOW=security.yml
WORKFLOW ?= ci.yml

github-workflow: github-check require-main require-origin ## Start a workflow on GitHub for the pushed main: WORKFLOW=ci.yml|security.yml
	@$(STRICT); \
	git fetch --quiet origin main; \
	if [ "$$(git rev-parse HEAD)" != "$$(git rev-parse refs/remotes/origin/main)" ]; then \
		echo "error: main and origin/main differ; the workflow would not check this commit. Run: make github-push"; \
		exit 1; \
	fi; \
	gh workflow run "$(WORKFLOW)" --ref main; \
	echo "Started $(WORKFLOW) for $$(git rev-parse --short HEAD). Watch it with: gh run watch"
