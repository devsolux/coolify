@AGENTS.md

## Claude Code

The project rules are in `AGENTS.md`, imported above. This part covers only how Claude Code uses
`.claude/`.

**Skills** (`.claude/skills/`) load when a task matches their description; you can also invoke them by
name.

- `frontend`: any change under `frontend/`.
- `apple-design`: design review of plugin panels, pages with no upstream counterpart, or a desktop
  shell. On ported pages, upstream is the design (ADR 0008).
- `tauri-2`: a Tauri 2 app. There is none yet; adding one starts with an ADR.
- `dependencies`: updating or upgrading crates, npm packages, toolchains, images or pinned actions, and
  adding a dependency.

**Subagents** (`.claude/agents/`). Delegate to them with the Agent tool:

- `rust-refactoring-specialist`: behaviour-preserving refactors. It inventories first and reports what
  it verified.
- `webassembly-engineer`: the plugin sandbox, the WIT interface, and plugins.
- `ui-finish-gate-reviewer`: run it after UI work and before calling the work done. It returns PASS or
  HOLD and edits nothing.

For reviews of a diff, use the built-in `/code-review` and `/security-review`.

Before you report a change as done:

- Run `./scripts/test.sh` with the pinned toolchain (see Commands in `AGENTS.md`) and give the real
  counts.
- Say whether the live SSH tests ran.
