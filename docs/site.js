/**
 * @fileoverview Client-side enhancements for the Blowfish Language Manual static
 * HTML pages.
 *
 * Loaded via `<script defer src="site.js"></script>` immediately after
 * `docs/search.js` (which defines `window.chapters`). Interactive controls
 * (`#theme`, `#find`, and `.copy` buttons) start `hidden` in the static markup
 * so pages degrade gracefully without JavaScript; this script progressively
 * enables them and wires up five independent features:
 * 1. Light/dark theme toggle persisted in `localStorage` with OS fallback.
 * 2. Responsive chapter navigation drawer (`#chapters` / `#menu`).
 * 3. Scroll-spy highlighter synchronizing the right-hand outline (`aside nav`).
 * 4. Copy-to-clipboard buttons on code `<figure>` blocks with selection fallback.
 * 5. Full-text modal search (`#search`) over the precomputed `window.chapters` index.
 *
 * Expects the standard manual page DOM IDs and landmarks produced for each
 * chapter HTML file (`#theme`, `#menu`, `#chapters`, `#search`, `#query`,
 * `#results`, `#find`, `article h2`, `aside nav a`, and `figure .copy`).
 */

/**
 * Scored match produced by {@link search} from a `window.chapters` tuple
 * (`[url, chapter, heading, body]`).
 *
 * @typedef {object} SearchHit
 * @property {string} url - Relative page URL and section fragment for the result link.
 * @property {string} chapter - Display title of the enclosing manual chapter.
 * @property {string} heading - Display title of the matched section heading.
 * @property {number} score - Sum of lowest matching field indexes across query terms
 *   (lower is better: heading = 0, chapter = 1, body = 2).
 */

/**
 * Shorthand lookup for required page-level DOM elements by `id`.
 *
 * @param {string} id - Element identifier to retrieve from `document`.
 * @returns {HTMLElement | null} The matching element, or `null` if absent.
 */
const get = id => document.getElementById(id);
const theme = get('theme');
const menu = get('menu');
const nav = get('chapters');
const modal = get('search');
const query = get('query');
const results = get('results');

// --- Theme switching ---

/**
 * Applies the selected color theme to the document root and updates the toggle
 * button's icon glyph and pressed state for assistive technology.
 *
 * @param {boolean} dark - `true` to enable dark mode, `false` for light mode.
 * @returns {void}
 */
function setTheme(dark) {
  document.documentElement.classList.toggle('dark', dark);
  theme.textContent = dark ? '☀' : '☾';
  theme.setAttribute('aria-pressed', String(dark));
}
let mode;
// Guard storage access for private browsing or restricted `file://` origins.
try { mode = localStorage.getItem('blowfish-theme'); } catch {}
setTheme(mode ? mode === 'dark' : matchMedia('(prefers-color-scheme: dark)').matches);
theme.hidden = false;
theme.onclick = () => {
  const dark = !document.documentElement.classList.contains('dark');
  setTheme(dark);
  try { localStorage.setItem('blowfish-theme', dark ? 'dark' : 'light'); } catch {}
};

// --- Chapter navigation drawer ---

const current = nav.querySelector('[aria-current]');

/**
 * Opens or closes the responsive chapter sidebar drawer, synchronizing its
 * `aria-expanded` state and scrolling the active chapter entry into view when
 * opened.
 *
 * @param {boolean} open - `true` to display the drawer, `false` to collapse it.
 * @returns {void}
 */
function showMenu(open) {
  nav.classList.toggle('open', open);
  menu.setAttribute('aria-expanded', String(open));
  if (open) current.scrollIntoView({block: 'nearest'});
}
menu.onclick = () => showMenu(!nav.classList.contains('open'));
document.addEventListener('click', event => {
  if (!nav.contains(event.target) && !menu.contains(event.target)) showMenu(false);
});
// Center the active chapter link on initial load when it starts below the fold.
if (current.offsetTop > nav.clientHeight) nav.scrollTop = current.offsetTop - nav.clientHeight / 2;

// --- Scroll-spy page outline ---

const headings = [...document.querySelectorAll('article h2')];
const links = [...document.querySelectorAll('aside nav a')];

/**
 * Highlights the right-hand "On this page" link corresponding to the section
 * currently in view.
 *
 * Tracks the last `article h2` whose top edge has scrolled within 140px of the
 * viewport top so the active indicator accounts for the sticky header height.
 * Assumes `headings` and `links` appear in matching document order.
 *
 * @returns {void}
 */
function outline() {
  let index = 0;
  headings.forEach((h, i) => { if (h.getBoundingClientRect().top < 140) index = i; });
  // Allow a 3px rounding margin for sub-pixel layouts and browser zoom so the final section activates at page bottom.
  if (innerHeight + scrollY >= document.documentElement.scrollHeight - 3) index = headings.length - 1;
  links.forEach((a, i) => a.classList.toggle('active', index === i));
}
// Mark the listener passive so the browser can scroll without waiting for JS execution.
window.addEventListener('scroll', outline, {passive: true});
outline();

// --- Code-block copy buttons ---

for (const button of document.querySelectorAll('.copy')) {
  button.hidden = false;
  button.onclick = async () => {
    const code = button.closest('figure').querySelector('code');
    try {
      await navigator.clipboard.writeText(code.textContent);
      button.textContent = 'Copied';
    } catch {
      // Fallback for insecure or restricted contexts where the Clipboard API is denied.
      const selection = getSelection();
      selection.selectAllChildren(code);
      button.textContent = 'Selected';
    }
    setTimeout(() => { button.textContent = 'Copy'; }, 1600);
  };
}

// --- Full-text manual search modal ---

/**
 * Filters and renders `window.chapters` entries matching the current search
 * input inside `#results`.
 *
 * Every whitespace-delimited query term must match at least one tuple field
 * (`heading`, `chapter`, or `body`, case-insensitive). Hits are ranked by the
 * sum of each term's best (lowest) matching field index, placing headings ahead
 * of chapter titles and body prose. When the query is empty, only top-level
 * chapter overview entries (`chapter === heading`) are listed. At most 30
 * results are rendered, exclusively via `textContent` to prevent HTML injection
 * from index strings.
 *
 * @returns {void}
 */
// Rank headings ahead of code and prose. Only plain text goes into results.
function search() {
  const terms = query.value.toLowerCase().trim().split(/\s+/).filter(Boolean);
  /** @type {SearchHit[]} */
  const hits = [];
  for (const [url, chapter, heading, body] of window.chapters) {
    // Empty queries double as a quick chapter directory.
    if (!terms.length && chapter !== heading) continue;
    const fields = [heading, chapter, body].map(s => s.toLowerCase());
    const ranks = terms.map(t => fields.findIndex(s => s.includes(t)));
    if (!ranks.includes(-1)) hits.push({url, chapter, heading, score: ranks.reduce((a,b) => a+b, 0)});
  }
  hits.sort((a,b) => a.score - b.score);
  results.replaceChildren();
  for (const hit of hits.slice(0, 30)) {
    const a = document.createElement('a');
    a.href = hit.url;
    a.textContent = hit.heading;
    if (hit.heading !== hit.chapter) {
      const label = document.createElement('small');
      label.textContent = hit.chapter;
      a.append(label);
    }
    a.onclick = () => modal.close();
    results.append(a);
  }
  if (!hits.length) results.textContent = 'No matches. Try a type name or a shorter phrase.';
  results.scrollTop = 0;
}
get('find').hidden = false;
get('find').onclick = () => {
  showMenu(false);
  modal.showModal();
  query.value = '';
  search();
  query.focus();
};
// Reflect the native macOS modifier label in the search button shortcut hint.
if (/Mac/.test(navigator.platform)) document.querySelector('kbd').textContent = '⌘ K';
query.oninput = search;
// Dismiss the dialog when clicking the backdrop outside the modal box itself.
modal.onclick = event => { if (event.target === modal) modal.close(); };
// Global keyboard shortcuts for the drawer and search modal (Escape, Ctrl/Cmd+K, Enter, and Arrow navigation).
document.addEventListener('keydown', event => {
  if (event.key === 'Escape') showMenu(false);
  if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'k') {
    event.preventDefault();
    if (!modal.open) get('find').click();
    else query.select();
  }
  if (!modal.open) return;
  if (event.target === query && event.key === 'Enter') {
    event.preventDefault();
    results.firstElementChild?.click();
  }
  if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
    event.preventDefault();
    const down = event.key === 'ArrowDown';
    // Cycle focus seamlessly between the search input and result links.
    const target = event.target === query ? (down ? results.firstElementChild : results.lastElementChild)
      : (down ? event.target.nextElementSibling : event.target.previousElementSibling);
    (target || query).focus();
  }
});
