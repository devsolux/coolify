import { tick } from 'svelte';

/** Focuses an element when it mounts (`autofocus` does not fire for elements
 *  Svelte inserts after the initial page load). */
export function focusOnMount(node: HTMLElement) {
  queueMicrotask(() => node.focus());
}

const TABBABLE =
  'a[href], area[href], button:not([disabled]), input:not([disabled]):not([type="hidden"]), select:not([disabled]), textarea:not([disabled]), summary, [tabindex]:not([tabindex="-1"]), [contenteditable="true"]';

/** The elements of `node` that Tab reaches, in order. */
export function tabbables(node: HTMLElement): HTMLElement[] {
  return [...node.querySelectorAll<HTMLElement>(TABBABLE)].filter((e) => e.getClientRects().length > 0);
}

/** `x-trap` of upstream's modals: focus moves into `node` when it mounts (to its first field when `field` is
 *  set and it has one, otherwise to `node` itself, which needs `tabindex="-1"`), Tab and Shift+Tab stay inside
 *  it, and focus goes back to where it was when `node` goes away. */
export function trapFocus(node: HTMLElement, field: boolean = true) {
  const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
  queueMicrotask(() => {
    if (node.contains(document.activeElement)) return;
    if (field) node.querySelector<HTMLElement>('input:not([type="hidden"]), textarea, select')?.focus();
    if (!node.contains(document.activeElement)) node.focus();
  });
  function onkeydown(e: KeyboardEvent) {
    // A dialog opened inside this one keeps the keys to itself.
    if (e.key !== 'Tab' || (e.target as Element | null)?.closest('[aria-modal="true"]') !== node) return;
    const all = tabbables(node);
    if (all.length === 0) {
      e.preventDefault();
      node.focus();
      return;
    }
    const first = all[0];
    const last = all[all.length - 1];
    const active = document.activeElement;
    if (e.shiftKey && (active === first || active === node)) {
      e.preventDefault();
      last.focus();
    } else if (!e.shiftKey && (active === last || !node.contains(active))) {
      e.preventDefault();
      first.focus();
    }
  }
  node.addEventListener('keydown', onkeydown);
  return {
    destroy() {
      node.removeEventListener('keydown', onkeydown);
      if (previous?.isConnected) previous.focus();
    },
  };
}

/** Puts focus back on `el` once Svelte has applied the pending update: a button disabled while a sheet was open is
 *  enabled only then. When `el` is gone or still disabled, focus goes to `fallback` (made focusable by script). */
export async function focusAfterUpdate(el: HTMLElement | null, fallback?: () => HTMLElement | null | undefined) {
  await tick();
  if (el && el.isConnected && !(el as HTMLButtonElement).disabled) {
    el.focus();
    return;
  }
  const f = fallback?.();
  if (!f || !f.isConnected) return;
  if (!f.hasAttribute('tabindex') && f.tabIndex < 0) f.setAttribute('tabindex', '-1');
  f.focus();
}

/** The nodes mounted with `inertOutside`, oldest first (the newest is the one in use), and the children of `<body>`
 *  it made inert. */
const kept = new Set<HTMLElement>();
const madeInert = new Set<HTMLElement>();
let bodyWatcher: MutationObserver | null = null;

/** The child of `<body>` that holds `node`. */
function bodyChild(node: HTMLElement): HTMLElement {
  let n = node;
  while (n.parentElement && n.parentElement !== document.body) n = n.parentElement;
  return n;
}

function syncInert() {
  const top = [...kept].at(-1);
  const keep = top ? bodyChild(top) : null;
  for (const el of document.body.children) {
    if (!(el instanceof HTMLElement) || el.tagName === 'SCRIPT' || el.tagName === 'STYLE') continue;
    const block = keep !== null && el !== keep;
    if (block && !el.inert) {
      el.inert = true;
      madeInert.add(el);
    } else if (!block && madeInert.has(el)) {
      el.inert = false;
      madeInert.delete(el);
    }
  }
  for (const el of madeInert) {
    if (el.parentElement === document.body) continue;
    el.inert = false;
    madeInert.delete(el);
  }
}

/** For a page drawn above the app, such as upstream's error pages: while `node` is mounted, every other child of
 *  `<body>` is inert, so Tab and screen readers reach only `node`, as on upstream, where the error page is the
 *  whole document. Elements added to `<body>` later are covered too. When several such pages are mounted, only the
 *  newest is usable, and the one under it comes back when it goes. A child that was inert already is left as it was.
 *  It owns the `inert` of `<body>`'s children while a page is up: a body-level portal must not set its own. */
export function inertOutside(node: HTMLElement) {
  kept.add(node);
  bodyWatcher ??= new MutationObserver(syncInert);
  if (kept.size === 1) bodyWatcher.observe(document.body, { childList: true });
  syncInert();
  return {
    destroy() {
      kept.delete(node);
      if (kept.size === 0) bodyWatcher?.disconnect();
      syncInert();
    },
  };
}

/** Whether `node` sits in an inert part of the page, such as the app under an error page (`inertOutside`). A
 *  shortcut that a component there listens for on `window` then does nothing: on upstream, the error page is the
 *  whole document and has no such shortcuts. */
export const isInert = (node: Element | null | undefined): boolean => !!node?.closest('[inert]');
