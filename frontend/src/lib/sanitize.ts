// Renders stored HTML fragments (`servers.validation_logs`, validation errors)
// that upstream prints with `{!! !!}`. Upstream purifies them before storing;
// this allowlist applies the same rules again in the browser, so rows written
// by anything else cannot inject markup.

const ALLOWED: Record<string, string[]> = {
  a: ['href', 'title', 'target', 'class'],
  br: [],
  div: ['class'],
  pre: ['class'],
  span: ['class'],
  p: ['class'],
};

/** The markup of release notes (`GET /ui/changelog`, `content_html`), which the server renders from Markdown. */
export const RELEASE_NOTES: Record<string, string[]> = {
  ...ALLOWED,
  h1: ['class'],
  h2: ['class'],
  h3: ['class'],
  h4: ['class'],
  ul: ['class'],
  ol: ['class'],
  li: ['class'],
  code: ['class'],
  strong: ['class'],
  em: ['class'],
  blockquote: ['class'],
  hr: ['class'],
  table: ['class'],
  thead: ['class'],
  tbody: ['class'],
  tr: ['class'],
  th: ['class'],
  td: ['class'],
};

function clean(node: Node, doc: Document, allowed: Record<string, string[]>): Node[] {
  if (node.nodeType === Node.TEXT_NODE) return [doc.createTextNode(node.textContent ?? '')];
  if (node.nodeType !== Node.ELEMENT_NODE) return [];
  const el = node as Element;
  const tag = el.tagName.toLowerCase();
  const children = () => Array.from(el.childNodes).flatMap((c) => clean(c, doc, allowed));
  if (tag === 'script' || tag === 'style') return [];
  const attrs = allowed[tag];
  if (!attrs) return children();
  const out = doc.createElement(tag);
  for (const name of attrs) {
    const value = el.getAttribute(name);
    if (value === null) continue;
    if (name === 'href' && !/^(https?:|mailto:|\/|#)/i.test(value.trim())) continue;
    if (name === 'target' && value !== '_blank') continue;
    out.setAttribute(name, value);
  }
  if (out.getAttribute('target') === '_blank') out.setAttribute('rel', 'noreferrer noopener');
  out.append(...children());
  return [out];
}

/** Laravel's `e()` (`htmlspecialchars` with `ENT_QUOTES`): text that upstream escapes before it joins markup. */
export function escapeHtml(text: string | null | undefined): string {
  return (text ?? '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#039;');
}

export function sanitizeHtml(html: string | null | undefined, allowed: Record<string, string[]> = ALLOWED): string {
  if (!html) return '';
  const doc = new DOMParser().parseFromString(`<body>${html}</body>`, 'text/html');
  const box = document.createElement('div');
  box.append(...Array.from(doc.body.childNodes).flatMap((c) => clean(c, document, allowed)));
  return box.innerHTML;
}
