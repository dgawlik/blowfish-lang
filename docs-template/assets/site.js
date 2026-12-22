/**
 * Client-side progressive-enhancement script for the Blowfish documentation site.
 *
 * Expects the generated HTML template to provide the navigation, search modal,
 * and theme toggle elements by ID (`#theme`, `#menu`, `#chapters`, `#search`,
 * `#query`, `#results`, `#find`), section headings/links (`article h2`,
 * `aside nav a`), code copy buttons (`.copy` inside `figure` containing `code`),
 * a shortcut `<kbd>` label, and a global search index:
 *
 *   window.chapters: Array<[url: string, chapter: string, heading: string, body: string]>
 *
 * Controls that require JavaScript start `hidden` in markup and are revealed
 * here so pages remain usable without scripting.
 */

/**
 * Shorthand wrapper around `document.getElementById`.
 *
 * @param {string} id - Element ID to look up.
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
 * Applies the selected color theme to the document and updates the toggle UI.
 *
 * @param {boolean} dark - `true` to enable dark mode, `false` for light mode.
 */
function setTheme(dark) {
  document.documentElement.classList.toggle('dark', dark);
  theme.textContent = dark ? '☀' : '☾';
  theme.setAttribute('aria-pressed', String(dark));
}
let mode;
// Guard localStorage access for restricted environments (e.g., private mode or file://).
try { mode = localStorage.getItem('blowfish-theme'); } catch {}
// Fall back to the OS color-scheme preference when no explicit choice is stored.
setTheme(mode ? mode === 'dark' : matchMedia('(prefers-color-scheme: dark)').matches);
theme.hidden = false;
theme.onclick = () => {
  const dark = !document.documentElement.classList.contains('dark');
  setTheme(dark);
  try { localStorage.setItem('blowfish-theme', dark ? 'dark' : 'light'); } catch {}
};

// --- Responsive chapter drawer ---

const current = nav.querySelector('[aria-current]');

/**
 * Opens or closes the collapsible chapter navigation drawer and updates ARIA state.
 *
 * When opening, scrolls the active chapter entry into view if it is clipped.
 *
 * @param {boolean} open - `true` to show the drawer, `false` to hide it.
 */
function showMenu(open) {
  nav.classList.toggle('open', open);
  menu.setAttribute('aria-expanded', String(open));
  if (open) current.scrollIntoView({block: 'nearest'});
}
menu.onclick = () => showMenu(!nav.classList.contains('open'));
// Dismiss the drawer when clicking outside both the nav panel and its trigger button.
document.addEventListener('click', event => {
  if (!nav.contains(event.target) && !menu.contains(event.target)) showMenu(false);
});
// Center the active chapter in the sidebar scroll container on initial load if below the fold.
if (current.offsetTop > nav.clientHeight) nav.scrollTop = current.offsetTop - nav.clientHeight / 2;

// --- Page outline scroll-spy ---

const headings = [...document.querySelectorAll('article h2')];
const links = [...document.querySelectorAll('aside nav a')];

/**
 * Highlights the table-of-contents link matching the section currently in view.
 *
 * Tracks the last `article h2` that has scrolled above the sticky-header threshold,
 * and forces the final entry active at the bottom of the document so short trailing
 * sections remain selectable.
 */
function outline() {
  let index = 0;
  // 140px offset clears the sticky header so the active section switches as headings arrive.
  headings.forEach((h, i) => { if (h.getBoundingClientRect().top < 140) index = i; });
  // 3px tolerance absorbs sub-pixel scroll rounding when pinned at the bottom of the page.
  if (innerHeight + scrollY >= document.documentElement.scrollHeight - 3) index = headings.length - 1;
  links.forEach((a, i) => a.classList.toggle('active', index === i));
}
// Passive listener prevents scroll blocking since outline() never calls preventDefault().
window.addEventListener('scroll', outline, {passive: true});
outline();

// --- Code-block copy buttons ---

// Reveal copy controls and attach clipboard handlers with a selection fallback for
// insecure origins or environments where Clipboard API permissions are denied.
for (const button of document.querySelectorAll('.copy')) {
  button.hidden = false;
  button.onclick = async () => {
    const code = button.closest('figure').querySelector('code');
    try {
      await navigator.clipboard.writeText(code.textContent);
      button.textContent = 'Copied';
    } catch {
      const selection = getSelection();
      selection.selectAllChildren(code);
      button.textContent = 'Selected';
    }
    setTimeout(() => { button.textContent = 'Copy'; }, 1600);
  };
}

// --- Client-side documentation search ---

/**
 * Filters `window.chapters` against the current `#query` input and renders results.
 *
 * Uses case-insensitive AND matching across whitespace-separated terms. An empty
 * query lists top-level chapter entries (`chapter === heading`) as a quick index.
 * Ranking prioritizes heading hits (0) over chapter titles (1) over body text (2);
 * entries missing any term are excluded. Results are capped at 30 items and
 * inserted strictly as plain text via DOM APIs to avoid HTML injection.
 *
 * Side effects: mutates `#results` children, text content, and scroll position.
 */
function search() {
  const terms = query.value.toLowerCase().trim().split(/\s+/).filter(Boolean);
  const hits = [];
  for (const [url, chapter, heading, body] of window.chapters) {
    if (!terms.length && chapter !== heading) continue;
    // Lower index means a higher-signal match: heading (0) < chapter (1) < body (2).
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
    // Show the parent chapter label only for sub-section hits to reduce visual clutter.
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
// Advertise the platform-native shortcut label on macOS.
if (/Mac/.test(navigator.platform)) document.querySelector('kbd').textContent = '⌘ K';
query.oninput = search;
// Clicking the native <dialog> backdrop delivers the event with target === modal.
modal.onclick = event => { if (event.target === modal) modal.close(); };

// Global keyboard shortcuts for the drawer and search modal:
// - Escape closes the chapter drawer (native <dialog> handles Escape for the modal).
// - Ctrl/Cmd+K opens search, or highlights the current query if already open.
// - Enter inside #query jumps to the top result; ArrowUp/ArrowDown move focus
//   cyclically between #query and the rendered result links.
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
    const target = event.target === query ? (down ? results.firstElementChild : results.lastElementChild)
      : (down ? event.target.nextElementSibling : event.target.previousElementSibling);
    (target || query).focus();
  }
});
