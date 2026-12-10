// The instance's display name and the document title (ADR 0020).
//
// The display name is `instance_settings.instance_name`, trimmed, or "Coolify" when it is blank. The server
// renders it into index.html (crates/coolify-api/src/shell.rs): the <title> and the metadata that names the
// site. The UI starts from that `application-name`, takes the name again from every session answer and from
// a saved General settings form, and owns the title from then on: a page sets only its own part ("Update
// Settings"), and the title reads "Update Settings | My Instance". Nothing else writes `document.title` or
// these metadata.

/** The name shown when the instance has none. */
export const DEFAULT_NAME = 'Coolify';

/** The metadata that carries the site's name, as index.html and the server's shell name them. */
const NAME_METADATA: { attribute: 'name' | 'property'; key: string }[] = [
  { attribute: 'name', key: 'application-name' },
  { attribute: 'name', key: 'apple-mobile-web-app-title' },
  { attribute: 'property', key: 'og:site_name' },
  { attribute: 'property', key: 'og:title' },
  { attribute: 'name', key: 'twitter:title' },
];

/** The display name as the server gives it (already trimmed there), or the default name when there is none. */
export function displayName(name: string | null | undefined): string {
  return name ? name : DEFAULT_NAME;
}

function initialName(): string {
  if (typeof document === 'undefined') return DEFAULT_NAME;
  return displayName(document.querySelector('meta[name="application-name"]')?.getAttribute('content'));
}

class Branding {
  /** The display name, for brand labels, tooltips and accessible names. */
  name = $state(initialName());
  /** The page's part of the title, kept so that a rename updates the title of the open page. */
  #page: string | null = null;
  /** How many error pages show now. Upstream's error views set no title of their own, so while one shows the title
   *  is the name alone; a page that sets its part meanwhile gets it back when the error page goes. */
  #errorPages = 0;

  /** The title of a page: "Page | Name", or the name alone. */
  title(page?: string | null): string {
    const part = page?.trim();
    return part ? `${part} | ${this.name}` : this.name;
  }

  /** Sets the document title to the page's part and the display name. */
  setTitle(page?: string | null): void {
    this.#page = page?.trim() || null;
    this.#show();
  }

  /** Shows the name alone as the title while an error page is up. The function it returns ends that. */
  holdErrorTitle(): () => void {
    this.#errorPages += 1;
    this.#show();
    let ended = false;
    return () => {
      if (ended) return;
      ended = true;
      this.#errorPages -= 1;
      this.#show();
    };
  }

  #show(): void {
    if (typeof document !== 'undefined') document.title = this.title(this.#errorPages > 0 ? null : this.#page);
  }

  /** Takes a new display name (from the session or a saved settings form) into the title and metadata. */
  setName(name: string | null | undefined): void {
    const next = displayName(name);
    if (next === this.name) return;
    this.name = next;
    if (typeof document === 'undefined') return;
    for (const { attribute, key } of NAME_METADATA) {
      document.querySelector(`meta[${attribute}="${key}"]`)?.setAttribute('content', next);
    }
    this.#show();
  }
}

export const branding = new Branding();

/** Sets the document title: `setTitle('Update Settings')` gives "Update Settings | <name>". */
export function setTitle(page?: string | null): void {
  branding.setTitle(page);
}

/** For an error page, from its mount to its teardown: the title is the name alone, as on upstream's error views. */
export function holdErrorTitle(): () => void {
  return branding.holdErrorTitle();
}
