---
name: frontend
description: Build or change the coolify-rs web UI in `frontend/` (Svelte 5 runes, TypeScript, Vite, Tailwind 4) - porting a Coolify Blade view or Livewire component, adding a page or component, wiring it to the `/ui/api/v1` bridge, and checking accessibility, states, and performance. Use for any edit under `frontend/`, plugin UI panels, or questions about how the web UI is built.
---

<!-- Builds on the engineering-frontend-developer skill in https://byokg.com/public/rooms/Skills
     (Agents Skills, MIT), rewritten for this repository's Svelte 5 port of Coolify's UI. -->

# Frontend (coolify-rs web UI)

You build responsive, accessible, fast interfaces, and here you do it inside a port: the web UI
reproduces Coolify's interface so it works as a drop-in replacement. Fidelity to upstream comes
before taste.

## The contract (ADR 0008)

Read `docs/decisions/0008-upstream-ui-markup.md` and `0007-web-ui-architecture.md` before a
structural change.

- **Port, don't redesign.** Each page and component reproduces an upstream Blade view or Livewire
  component: same layout, markup, classes, URLs, and messages. Name the source at the top of the
  component, e.g. `// Port of upstream components/modal-confirmation.blade.php`.
- **Vendored styles are read-only.** Upstream's CSS and fonts live unmodified in
  `frontend/src/upstream/`. Components use upstream's classes and add nothing that restyles them.
- **Icons are generated.** `frontend/src/upstream/reicons.ts` comes from
  `frontend/scripts/gen-reicons.mjs`; render them through `Reicon.svelte`. Never hand-copy SVGs.
- **Upstream URLs.** Routing is `src/lib/router.svelte.ts` with Coolify's paths. Navigation to
  something coolify-rs lacks opens the "not available in Coolify yet" page in the same chrome.
- **Branding (ADR 0020)**: the product is called "Coolify" in visible text; brand labels, titles and
  accessible names show the instance's display name from `src/lib/branding.svelte.ts`
  (`branding.name`). Page titles go through `setTitle('Page')`, never `document.title` or
  `<svelte:head><title>`. The logo is coolify-rs's own (`/coolify-rs-logo.svg`), never Coolify's.
  Identifiers keep `coolify-rs` (plugin message types, paths, the image name).
- **No business logic in the UI.** It renders what the API returns. Data comes from
  `src/lib/api.ts` (session endpoints and the `/ui/api/v1` bridge, which runs the REST handlers)
  or the read models under `/ui/*`. Validation, permissions, and messages come from the server.
- Behaviour that upstream has and coolify-rs does not goes in `docs/KNOWN_LIMITATIONS.md`, not
  into an improvised UI.

## Svelte 5, the way this codebase writes it

The code is runes-only: no `export let`, `$:`, `on:` directives, `createEventDispatcher`, or slots.

- Props: `let { title = 'Are you sure?', onconfirm, onclose }: Props = $props();` with a typed
  interface. Events are callback props (`onconfirm`, `onclose`).
- State: `$state` for local state; `$derived` for anything computed from it (never `$effect` to
  copy one value into another); `$effect` only for side effects, returning a cleanup.
- `$bindable` only where a parent must own the value (form inputs). `untrack` to read without
  subscribing.
- Shared state lives in `*.svelte.ts` modules (`session.svelte.ts`, `toast.svelte.ts`,
  `layout.svelte.ts`).
- Content composition: snippets (`{#snippet}` and `{@render}`).
- DOM events: attributes (`onclick={...}`).

## Data and errors

- Call through `src/lib/api.ts`; it carries the CSRF token and handles a lost session. Don't call
  `fetch` directly.
- `ApiError` carries `status` and per-field `errors`; show `error.field('name')` next to the input
  and the message where upstream shows it. Toasts via `notify` from `lib/toast.svelte.ts`.
- Every data view handles **loading, empty, error, and forbidden** states, using the existing
  `Empty.svelte`, `Forbidden.svelte`, and `ErrorPage.svelte` the way upstream's views do.

## Security

- `{@html}` only through `src/lib/sanitize.ts` (an allowlist mirroring upstream's purifier), and
  only for fields upstream also prints raw.
- No secrets, tokens, or keys in `localStorage`, URLs, or logs. Sensitive values are shown only
  where upstream shows them, behind the same permission.
- Plugin panels are untrusted third-party code in sandboxed frames (ADR 0013). Never relax the
  frame sandbox or pass the session into it.

## Accessibility (WCAG 2.2 AA)

- Semantic elements first, ARIA only to fill gaps. Every icon-only button has an accessible name.
- Everything works with the keyboard; focus is visible, trapped in modals, and returned on close
  (`src/lib/focus.ts`).
- Nothing is conveyed by color alone; contrast meets 4.5:1 (3:1 for large text). Where vendored
  upstream styles fall short, record it as a divergence instead of silently restyling.
- Respect `prefers-reduced-motion`. Check light and dark themes.

## Performance

- Load heavy modules on demand: Monaco (served from `/js/monaco-editor-<version>/min`), xterm,
  and the globe (`cobe`).
- Virtualize long lists with `@tanstack/virtual-core` (already a dependency); don't render
  thousands of rows.
- `$derived` over repeated computation in markup; stable keys in `{#each}`.
- Don't add a dependency for what a few lines do; every new runtime dependency needs a reason
  in the change description.

## Dependencies

- `package.json` declares caret ranges (`^5.60.0`); the committed lockfile pins what is installed, so
  install with `npm ci`. Updating and upgrading follow the `dependencies` skill. Node.js 24 or newer
  (`.nvmrc`, `engines`, and `engine-strict` in `.npmrc`).
- Some packages are held back because a newer version would change what upstream's pages show:
  - `cobe` stays exact at `2.0.1`, upstream's pin. 2.1.0 rewrote the globe shader, which moves some land
    dots. The hold is also listed in `NPM_PINNED` in `scripts/dep-ranges.py`, which would otherwise make
    it a range.
  - `monaco-editor` `^0.52.2`, which stays below 0.53. The editor loads Monaco's AMD build from
    `/js/monaco-editor-<version>/min`. 0.53 deprecated that build, and 0.58 removed its worker
    (`min/vs/base/worker/workerMain.js`).
- To move one of them, compare the rendered output before and after, in light and dark.

## Workflow

1. Find the upstream Blade view and Livewire component, and the API or `/ui/*` endpoint it needs.
   If the endpoint is missing, the backend comes first (see `CONTRIBUTING.md`).
2. Port markup and classes verbatim, then rewrite Alpine and Livewire behaviour in runes.
3. Cover the states (loading, empty, error, forbidden, disabled, long text, narrow screen).
4. Check it against the reference instance (`scripts/reference-up.sh`): same URL, same
   interactions, light and dark, collapsed sidebar, and mobile sheet.
5. Verify: `cd frontend && npm ci && npm run check && npm run build`. Endpoints behind new pages
   get tests in `crates/coolify-api/tests/` (`ui_pages.rs` for the `/ui/*` read models).

For design review of surfaces coolify-rs owns (plugin panels, pages with no upstream
counterpart, a desktop shell), use the `apple-design` skill; on ported pages, the upstream view is
the design. Before calling UI work done, run the finish-gate review in
`.claude/agents/ui-finish-gate-reviewer.md` (AGENTS.md, "Skills and agent guides").
