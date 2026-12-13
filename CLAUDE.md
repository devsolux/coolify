@AGENTS.md

## Claude Code

The project rules are in `AGENTS.md`, imported above; with this file present, Claude Code by default reads
`AGENTS.md` only through that import. This part covers only what is specific to Claude Code.

- **Skills.** Each `.claude/skills/<name>` links to the one copy in `.agents/skills/<name>` (`AGENTS.md`,
  "Skills and agent guides"). A skill loads when a task matches its description, or by name. Open and edit
  skills at their `.agents/skills/` path, not through the links.
- **Subagents** (`.claude/agents/`). Delegate to them with the Agent tool rather than reading them in. Run
  `ui-finish-gate-reviewer` after UI work and before calling the work done; it returns PASS or HOLD and
  cannot edit files.
- **Reviews of a diff.** Use the built-in `/code-review` and `/security-review`.
