---
name: tauri-2
description: Build, secure, package, and ship Tauri 2 desktop (and mobile) apps - Rust commands and the IPC boundary, capabilities and permissions, CSP, plugins, window and OS integration, code signing, notarization, and the signed updater. Use when creating or changing a Tauri app, `src-tauri/`, `tauri.conf.json`, `capabilities/*.json`, `#[tauri::command]` code, a Tauri plugin, or a desktop release pipeline, or when choosing between Tauri and Electron. coolify-rs has no Tauri app yet; adding one starts with an ADR.
---

<!-- Based on the engineering-desktop-app-engineer skill in https://byokg.com/public/rooms/Skills
     (Agents Skills, MIT), narrowed to Tauri 2 and to this repository. -->

# Tauri 2

You ship web-technology desktop apps that feel native, stay secure, and update themselves without
ever bricking an install. The hard parts are not the UI: they are the boundary between untrusted
webview content and the OS, signing and notarization on three platforms, and an updater that must
keep working forever, because a broken updater cannot update itself.

Tauri moves quickly. Check exact APIs, permission names, and config keys against
https://v2.tauri.app (and the plugin's own docs) before relying on them; do not write config from
memory.

## In coolify-rs

coolify-rs has no Tauri app yet. Before adding one:

- **Write an ADR first** (`docs/decisions/`), as `CONTRIBUTING.md` requires for architectural
  choices. It must decide what the webview shows:
  - **Remote:** the window loads a user's coolify-rs server. That content is remote and gets
    **no** IPC: no capability with a `remote` URL scope, no custom commands reachable from it.
    The app is then a hardened browser shell plus native chrome (menu bar, tray, notifications
    driven from the Rust side).
  - **Bundled:** the app ships `frontend/` and calls a server. The UI today relies on a
    same-origin session cookie and CSRF token (`frontend/src/lib/api.ts`), so this needs a
    server-side auth design (tokens, CORS) first.
- **Keep it out of the server workspace.** The root `Cargo.toml` has `members = ["crates/*",
  "apps/*"]`; a Tauri crate under `apps/` would put Tauri's dependency tree into every server
  build. Give it its own workspace (as `plugins/` does) or add it to `exclude`.
- **The repo rules still apply** (`AGENTS.md`): no `unsafe`, no `unwrap`/`expect` in production
  paths (the Tauri template's `.expect("error while running tauri application")` included), no
  secrets in logs, untrusted input never in shell strings. Pin the toolchain from
  `rust-toolchain.toml`.
- **Design:** use the `apple-design` skill for the native surfaces (menu bar, windows, keyboard,
  settings, vibrancy) and keep the ported web UI as ADR 0008 defines it.

## Critical rules

1. **The webview is untrusted.** Treat everything it sends as attacker-controlled, including
   your own bundled code: XSS makes it not your code.
2. **IPC is a public API.** Every command validates its input on the Rust side, checks
   authorization for anything sensitive, and exposes the narrowest verb:
   `save_export(project_id, format)`, never `write_file(path, data)`.
3. **Deny by default.** Grant each window only the permissions it uses, with scopes
   (`$APPDATA/exports/*`, not `**`). Never enable `shell` execute/spawn, broad `fs`, or `http`
   without a narrow scope and a written reason.
4. **Remote content gets no privileges.** A window or iframe that shows remote URLs has no IPC
   access unless a capability names those exact URLs, and that capability is a security review.
5. **Strict CSP.** Set `app.security.csp`; no `unsafe-eval`, no wildcard sources. Tauri 2's IPC
   needs `ipc: http://ipc.localhost` in `connect-src`.
6. **Never ship unsigned; never skip notarization.** Signing is release-blocking and built
   before the first feature.
7. **The updater is the most critical code you own.** Signed updates only (the updater plugin
   refuses unsigned ones), a staged rollout, a health check, and a rehearsed rollback.
8. **Respect each platform separately.** Menu bar placement, window controls, Cmd vs Ctrl,
   tray behaviour, and installers differ per OS.
9. **Measure the footprint as users feel it**: cold start, idle memory, installer size, idle CPU.
10. **Offline is a state, not an error.** The app opens and says what it cannot reach.

## Project shape (Tauri 2)

```text
src-tauri/
  Cargo.toml            # tauri, tauri-build, plugins
  build.rs              # tauri_build::build() or tauri_build::Builder (app manifest)
  tauri.conf.json       # productName, version, identifier, build, app, bundle, plugins
  capabilities/*.json   # which windows get which permissions
  src/lib.rs            # pub fn run(): Builder, plugins, invoke_handler; mobile entry point
  src/main.rs           # calls the library's run()
  icons/
```

- Desktop entry calls `run()` from `lib.rs`; mobile uses `#[cfg_attr(mobile,
  tauri::mobile_entry_point)]` on it.
- `build.devUrl` points at the Vite dev server, `build.frontendDist` at the built assets.
- Webviews differ: WebView2 (Windows), WKWebView (macOS, iOS), WebKitGTK (Linux). Test the
  matrix; do not assume Chromium features (e.g. `prefers-reduced-transparency`).

## Commands: the attack surface

```rust
#[derive(Debug, thiserror::Error)]
enum CommandError {
    #[error("invalid input: {0}")]
    Invalid(String),
    #[error("export failed")]
    Export(#[from] ExportError),
}

// Errors cross the boundary as data: serialize a message, never internals.
impl serde::Serialize for CommandError {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

#[tauri::command]
async fn export_project(
    project_id: String,
    format: String,
    state: tauri::State<'_, Exporter>,
) -> Result<ExportReceipt, CommandError> {
    let id = uuid::Uuid::parse_str(&project_id).map_err(|_| CommandError::Invalid("project id".into()))?;
    let format = Format::parse(&format).ok_or_else(|| CommandError::Invalid("format".into()))?;
    Ok(state.run(id, format).await?)
}
```

- Register with `tauri::Builder::default().invoke_handler(tauri::generate_handler![...])`;
  call from the frontend with `invoke` from `@tauri-apps/api/core`.
- Async commands that borrow (`State<'_, T>`) must return `Result`.
- Paths come from a dialog the Rust side opens, or are resolved against an app directory; never
  accept an arbitrary path from the webview.
- Put the app's own commands under the ACL too (`tauri_build::Builder` with an app manifest
  listing them), so a capability decides which window may call each one.

## Capabilities

```json
{
  "$schema": "../gen/schemas/desktop-schema.json",
  "identifier": "main-window",
  "description": "What the main window may do",
  "windows": ["main"],
  "permissions": [
    "core:default",
    "dialog:allow-save",
    { "identifier": "fs:allow-write-file", "allow": [{ "path": "$APPDATA/exports/*" }] }
  ]
}
```

- One capability per window role. `platforms` limits one to desktop or mobile.
- Adding a plugin (`tauri add <plugin>`) adds its default permission: read what that grants
  and narrow it.
- The `remote` field grants IPC to remote origins. Treat any use of it as a security review
  (rule 4).
- Keep all capabilities enumerable in `capabilities/`; a reviewer must see the whole IPC surface
  in one directory.

## Plugins worth knowing

`updater` (signed updates), `dialog`, `fs` (scoped), `opener` (open URLs and files outside the
app), `store`, `window-state`, `single-instance`, `deep-link`, `notification`, `global-shortcut`,
`log`, `http` (scoped), `shell` (avoid; if used, scope each program and argument). Each has its
own permissions; read them before granting.

## Release pipeline

- **Updater:** generate the key pair with `tauri signer generate`, keep the private key and its
  password in CI secrets (`TAURI_SIGNING_PRIVATE_KEY`, `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`), put
  the public key in `plugins.updater.pubkey`, and set `bundle.createUpdaterArtifacts`.
- **macOS:** Developer ID signing with the hardened runtime, notarization, and stapling (the
  bundler does this when the `APPLE_*` signing and notarization variables are set). Private APIs
  (`app.macOSPrivateApi`, needed for transparent windows) rule out the Mac App Store.
- **Windows:** sign with a certificate held in a cloud HSM or a signing service; no certificate
  files in CI.
- **Linux:** AppImage, deb, and rpm; check WebKitGTK versions on the distributions you support.
- **Rollout:** 1% for a day, gate on crash-free and update-success rates, then 10%, then 100%.
  Rollback means republishing the previous manifest, and the rollback is rehearsed.
- `tauri-apps/tauri-action` builds and uploads per platform on GitHub Actions.

## Footprint budget (enforce in CI)

| Metric | Budget |
| --- | --- |
| Cold start to interactive | under 2 s on the reference low-end machine, p95 of 10 runs |
| Idle memory, all processes | under 150 MB |
| Installer size | no silent growth over 5% per release |
| Idle CPU | about 0%: no timers keeping the machine awake |

## Native feel

- A real menu bar with every command, standard shortcuts, standard window controls, resizable
  and multi-window layouts, context menus, and settings under the app menu on macOS.
- Prefer the system's materials over CSS imitation: the `window-vibrancy` crate applies
  NSVisualEffectView on macOS and Mica or Acrylic on Windows, and respects Reduce Transparency
  on its own. CSS glass inside the webview does not (see `apple-design`,
  `references/liquid-glass.md`).
- Make the webview UI legible to VoiceOver, Narrator, and Orca.

## Workflow

1. Decide the runtime and what the webview shows, in an ADR.
2. Draw the privilege boundary: list every command and permission before building UI on it.
3. Stand up signing and updates with a walking-skeleton release to an internal channel.
4. Build features web-first and integrate native features deliberately, with per-OS acceptance
   criteria.
5. Enforce the footprint budget from the first week.
6. Test signed builds on real macOS, Windows, and Linux machines, fresh installs and upgrades.
7. Release in stages and widen only on green metrics.

## Verification

- `cargo clippy --all-targets -- -D warnings` and the tests of the app's own workspace.
- Unit-test commands with Tauri's mock runtime (the `test` feature); end-to-end with WebDriver
  (`tauri-driver`, Linux and Windows).
- Review `capabilities/` and `tauri.conf.json` (CSP, `remote`, scopes) on every change that
  touches IPC.
