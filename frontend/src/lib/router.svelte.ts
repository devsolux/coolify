// Minimal history-API router using upstream Coolify's URLs, so bookmarks and
// links work the same against either server.

export interface Match {
  name: string;
  params: Record<string, string>;
}

const routes: { name: string; pattern: string }[] = [
  { name: 'login', pattern: '/login' },
  { name: 'register', pattern: '/register' },
  { name: 'forgot-password', pattern: '/forgot-password' },
  { name: 'reset-password', pattern: '/reset-password/:token' },
  { name: 'two-factor-challenge', pattern: '/two-factor-challenge' },
  { name: 'force-password-reset', pattern: '/force-password-reset' },
  { name: 'two-factor-required', pattern: '/two-factor-required' },
  { name: 'verify', pattern: '/verify' },
  { name: 'email-verify', pattern: '/email/verify/:id/:hash' },
  { name: 'oauth-denied', pattern: '/auth/:provider/redirect' },
  // Answered by the server (`OauthController::callback`); this only keeps the route on the list.
  { name: 'oauth-denied', pattern: '/auth/:provider/callback' },
  { name: 'onboarding', pattern: '/onboarding' },
  { name: 'settings-general', pattern: '/settings' },
  { name: 'settings-advanced', pattern: '/settings/advanced' },
  { name: 'settings-updates', pattern: '/settings/updates' },
  { name: 'settings-email', pattern: '/settings/email' },
  { name: 'settings-backup', pattern: '/settings/backup' },
  { name: 'settings-plugins', pattern: '/settings/plugins' },
  { name: 'settings-image-scanning', pattern: '/settings/image-scanning' },
  { name: 'settings-oauth', pattern: '/settings/oauth' },
  { name: 'settings-oauth', pattern: '/settings/oauth/:provider' },
  { name: 'dashboard', pattern: '/' },
  { name: 'analytics', pattern: '/analytics' },
  { name: 'metrics', pattern: '/metrics' },
  { name: 'vulnerabilities', pattern: '/vulnerabilities' },
  { name: 'projects', pattern: '/projects' },
  { name: 'project', pattern: '/project/:uuid' },
  { name: 'project-edit', pattern: '/project/:uuid/edit' },
  { name: 'environment', pattern: '/project/:uuid/environment/:env' },
  { name: 'environment-edit', pattern: '/project/:uuid/environment/:env/edit' },
  { name: 'environment-clone', pattern: '/project/:uuid/environment/:env/clone' },
  { name: 'resource-new', pattern: '/project/:uuid/environment/:env/new' },
  { name: 'application', pattern: '/project/:uuid/environment/:env/application/:app' },
  { name: 'application-deployment', pattern: '/project/:uuid/environment/:env/application/:app/deployment/:dep' },
  { name: 'application-backup', pattern: '/project/:uuid/environment/:env/application/:app/backups/:backup' },
  { name: 'application-backup', pattern: '/project/:uuid/environment/:env/application/:app/backups/:backup/:backupSection' },
  { name: 'application-task', pattern: '/project/:uuid/environment/:env/application/:app/tasks/:taskUuid' },
  { name: 'application-section', pattern: '/project/:uuid/environment/:env/application/:app/:section' },
  { name: 'database', pattern: '/project/:uuid/environment/:env/database/:db' },
  { name: 'database-backup', pattern: '/project/:uuid/environment/:env/database/:db/backups/:backup' },
  { name: 'database-backup', pattern: '/project/:uuid/environment/:env/database/:db/backups/:backup/:backupSection' },
  { name: 'database-section', pattern: '/project/:uuid/environment/:env/database/:db/:section' },
  { name: 'service', pattern: '/project/:uuid/environment/:env/service/:service' },
  { name: 'service-task', pattern: '/project/:uuid/environment/:env/service/:service/tasks/:taskUuid' },
  { name: 'service-section', pattern: '/project/:uuid/environment/:env/service/:service/:section' },
  { name: 'service-import-backup', pattern: '/project/:uuid/environment/:env/service/:service/import-backup/:stack' },
  { name: 'service-volume-backup', pattern: '/project/:uuid/environment/:env/service/:service/storage-backups/:backup' },
  { name: 'service-volume-backup', pattern: '/project/:uuid/environment/:env/service/:service/storage-backups/:backup/:backupSection' },
  { name: 'service-database-backups', pattern: '/project/:uuid/environment/:env/service/:service/:stack/backups' },
  { name: 'service-database-backups', pattern: '/project/:uuid/environment/:env/service/:service/:stack/backups/:backup' },
  { name: 'service-database-backups', pattern: '/project/:uuid/environment/:env/service/:service/:stack/backups/:backup/:backupSection' },
  { name: 'service-database-import', pattern: '/project/:uuid/environment/:env/service/:service/:stack/import' },
  { name: 'service-index-advanced', pattern: '/project/:uuid/environment/:env/service/:service/:stack/advanced' },
  { name: 'realtime', pattern: '/realtime' },
  { name: 'admin', pattern: '/admin' },
  { name: 'subscription', pattern: '/subscription' },
  { name: 'subscription-new', pattern: '/subscription/new' },
  { name: 'dev-error', pattern: '/__error/:code' },
  { name: 'dev-exception', pattern: '/__exception' },
  { name: 'canvas-deploy', pattern: '/canvas' },
  { name: 'canvas-tags', pattern: '/canvas/tags' },
  { name: 'canvas-dashboard', pattern: '/dashboard/canvas' },
  { name: 'canvas-projects', pattern: '/projects/canvas' },
  { name: 'canvas-project', pattern: '/project/:uuid/canvas' },
  { name: 'canvas-environment', pattern: '/project/:uuid/environment/:env/canvas' },
  { name: 'canvas-servers', pattern: '/servers/canvas' },
  { name: 'canvas-server', pattern: '/server/:uuid/canvas' },
  { name: 'canvas-team-variables', pattern: '/shared-variables/team/canvas' },
  { name: 'canvas-project-variables', pattern: '/shared-variables/project/:uuid/canvas' },
  { name: 'canvas-environment-variables', pattern: '/shared-variables/environments/project/:uuid/environment/:env/canvas' },
  { name: 'canvas-server-variables', pattern: '/shared-variables/server/:uuid/canvas' },
  { name: 'keys', pattern: '/security/private-key' },
  { name: 'key', pattern: '/security/private-key/:uuid' },
  { name: 'team', pattern: '/team' },
  { name: 'members', pattern: '/team/members' },
  { name: 'team-danger', pattern: '/team/danger' },
  { name: 'team-audit', pattern: '/team/audit-log' },
  { name: 'team-admin', pattern: '/team/admin' },
  { name: 'team-plugins', pattern: '/team/plugins' },
  { name: 'team-image-scanning', pattern: '/team/image-scanning' },
  { name: 'select-team', pattern: '/select-team' },
  { name: 'invitation', pattern: '/invitations/:uuid' },
  { name: 'auth-link', pattern: '/auth/link' },
  { name: 'confirm-password', pattern: '/user/confirm-password' },
  { name: 'profile', pattern: '/profile' },
  { name: 'profile-passkey-confirm', pattern: '/profile/passkeys/confirm' },
  { name: 'appearance', pattern: '/profile/appearance' },
  { name: 'registries', pattern: '/registries' },
  { name: 'destinations', pattern: '/destinations' },
  { name: 'destination', pattern: '/destination/:uuid' },
  { name: 'destination', pattern: '/destination/:uuid/:section' },
  { name: 'sources', pattern: '/sources' },
  { name: 'source-github', pattern: '/source/github/:uuid' },
  { name: 'source-github', pattern: '/source/github/:uuid/:tab' },
  { name: 'source-gitlab', pattern: '/source/gitlab/:uuid' },
  { name: 'source-gitea', pattern: '/source/gitea/:uuid' },
  { name: 'notification-email', pattern: '/notifications/email' },
  { name: 'notification-channel', pattern: '/notifications/:channel' },
  { name: 'terminal', pattern: '/terminal' },
  { name: 'tags', pattern: '/tags' },
  { name: 'tags', pattern: '/tags/:tagName' },
  { name: 'shared-overview', pattern: '/shared-variables' },
  { name: 'shared-team', pattern: '/shared-variables/team' },
  { name: 'shared-projects', pattern: '/shared-variables/projects' },
  { name: 'project-shared-variables', pattern: '/shared-variables/project/:uuid' },
  { name: 'shared-environments', pattern: '/shared-variables/environments' },
  { name: 'environment-shared-variables', pattern: '/shared-variables/environments/project/:uuid/environment/:env' },
  { name: 'shared-servers', pattern: '/shared-variables/servers' },
  { name: 'shared-server', pattern: '/shared-variables/server/:uuid' },
  { name: 'storages', pattern: '/storages' },
  { name: 'storage', pattern: '/storages/:uuid' },
  { name: 'storage', pattern: '/storages/:uuid/:section' },
  { name: 'api-tokens', pattern: '/security/api-tokens' },
  { name: 'cloud-tokens', pattern: '/security/cloud-tokens' },
  { name: 'cloud-token', pattern: '/security/cloud-tokens/:uuid' },
  { name: 'cloud-init-scripts', pattern: '/security/cloud-init-scripts' },
  { name: 'cloud-init-script', pattern: '/security/cloud-init-scripts/:uuid' },
  { name: 'integration-tokens', pattern: '/security/integration-tokens' },
  { name: 'servers', pattern: '/servers' },
  // coolify-rs database hosts (ADR 0016).
  { name: 'database-hosts', pattern: '/database-hosts' },
  { name: 'database-hosts-new', pattern: '/database-hosts/new' },
  { name: 'database-hosts-recover', pattern: '/database-hosts/recover' },
  { name: 'server-new', pattern: '/servers/new' },
  { name: 'server-new-type', pattern: '/servers/new/:type' },
  { name: 'server-new-type', pattern: '/servers/new/:type/:token' },
  { name: 'server', pattern: '/server/:uuid' },
  { name: 'server-section', pattern: '/server/:uuid/:section' },
  { name: 'server-section', pattern: '/server/:uuid/:section/:sub' },
];

function match(path: string): Match {
  const parts = path.replace(/\/+$/, '').split('/').filter(Boolean);
  for (const r of routes) {
    const pat = r.pattern.split('/').filter(Boolean);
    if (pat.length !== parts.length) continue;
    const params: Record<string, string> = {};
    const ok = pat.every((seg, i) => {
      if (seg.startsWith(':')) {
        params[seg.slice(1)] = decodeURIComponent(parts[i]);
        return true;
      }
      return seg === parts[i];
    });
    if (ok) return { name: r.name, params };
  }
  return { name: 'unported', params: {} };
}

class Router {
  path = $state(window.location.pathname);
  /** The query string (`?type=docker-image&…`), or ''. */
  search = $state(window.location.search);
  /** The fragment (`#dbh-backup-key`), or ''. Never part of the route: a page reveals its target once it has loaded. */
  hash = $state(window.location.hash);
  current = $derived(match(this.path));

  constructor() {
    window.addEventListener('popstate', () => {
      this.path = window.location.pathname;
      this.search = window.location.search;
      this.hash = window.location.hash;
    });
    window.addEventListener('hashchange', () => {
      this.hash = window.location.hash;
    });
    if (this.hash) reveal(this.hash);
  }

  /** Asked before a page is left inside the app; one that answers `false` keeps the page (unsaved input). */
  private guards = new Set<() => boolean>();

  /** Adds a guard; the returned function removes it. */
  leaveGuard(guard: () => boolean): () => void {
    this.guards.add(guard);
    return () => this.guards.delete(guard);
  }

  go(to: string, replace = false): void {
    const h = to.indexOf('#');
    const hash = h === -1 ? '' : to.slice(h);
    const rest = h === -1 ? to : to.slice(0, h);
    const q = rest.indexOf('?');
    const path = q === -1 ? rest : rest.slice(0, q);
    const search = q === -1 ? '' : rest.slice(q);
    if (path === this.path && search === this.search && hash === this.hash) {
      // The same link again: show its target again, it may have been scrolled away.
      if (hash) reveal(hash);
      return;
    }
    if (path !== this.path) for (const guard of this.guards) if (!guard()) return;
    if (replace) history.replaceState(null, '', to);
    else history.pushState(null, '', to);
    const moved = path !== this.path || search !== this.search;
    this.path = path;
    this.search = search;
    this.hash = hash;
    if (moved) window.scrollTo(0, 0);
    if (hash) reveal(hash);
  }

  query(key: string): string | null {
    return new URLSearchParams(this.search).get(key);
  }
}

/**
 * Scrolls to the element a fragment names and moves focus to its heading. Pages render after their data arrives, so
 * this waits for the element, up to `timeout` ms; the browser's own jump happens before it exists.
 */
export function reveal(hash: string, timeout = 5000): void {
  let id = hash.replace(/^#/, '');
  try {
    id = decodeURIComponent(id);
  } catch {
    // Not percent-encoded as it should be: look for it as written.
  }
  if (!id) return;
  const until = Date.now() + timeout;
  const tick = () => {
    const el = document.getElementById(id);
    if (!el) {
      if (Date.now() < until) requestAnimationFrame(tick);
      return;
    }
    el.scrollIntoView({ block: 'start' });
    const target = el.querySelector<HTMLElement>('h1, h2, h3') ?? el;
    if (!target.hasAttribute('tabindex')) target.setAttribute('tabindex', '-1');
    target.focus({ preventScroll: true });
  };
  requestAnimationFrame(tick);
}

export const router = new Router();

/** Click handler for `<a href>` that keeps navigation client-side. */
export function link(node: HTMLAnchorElement) {
  const onClick = (e: MouseEvent) => {
    if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    const href = node.getAttribute('href');
    if (!href || !href.startsWith('/') || node.target) return;
    e.preventDefault();
    router.go(href);
  };
  node.addEventListener('click', onClick);
  return { destroy: () => node.removeEventListener('click', onClick) };
}
