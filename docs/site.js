const get = id => document.getElementById(id);
const theme = get('theme');
const menu = get('menu');
const nav = get('chapters');
const modal = get('search');
const query = get('query');
const results = get('results');

function setTheme(dark) {
  document.documentElement.classList.toggle('dark', dark);
  theme.textContent = dark ? '☀' : '☾';
  theme.setAttribute('aria-pressed', String(dark));
}
let mode;
try { mode = localStorage.getItem('blowfish-theme'); } catch {}
setTheme(mode ? mode === 'dark' : matchMedia('(prefers-color-scheme: dark)').matches);
theme.hidden = false;
theme.onclick = () => {
  const dark = !document.documentElement.classList.contains('dark');
  setTheme(dark);
  try { localStorage.setItem('blowfish-theme', dark ? 'dark' : 'light'); } catch {}
};

const current = nav.querySelector('[aria-current]');
function showMenu(open) {
  nav.classList.toggle('open', open);
  menu.setAttribute('aria-expanded', String(open));
  if (open) current.scrollIntoView({block: 'nearest'});
}
menu.onclick = () => showMenu(!nav.classList.contains('open'));
document.addEventListener('click', event => {
  if (!nav.contains(event.target) && !menu.contains(event.target)) showMenu(false);
});
if (current.offsetTop > nav.clientHeight) nav.scrollTop = current.offsetTop - nav.clientHeight / 2;

const headings = [...document.querySelectorAll('article h2')];
const links = [...document.querySelectorAll('aside nav a')];
function outline() {
  let index = 0;
  headings.forEach((h, i) => { if (h.getBoundingClientRect().top < 140) index = i; });
  if (innerHeight + scrollY >= document.documentElement.scrollHeight - 3) index = headings.length - 1;
  links.forEach((a, i) => a.classList.toggle('active', index === i));
}
window.addEventListener('scroll', outline, {passive: true});
outline();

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

// Rank headings ahead of code and prose. Only plain text goes into results.
function search() {
  const terms = query.value.toLowerCase().trim().split(/\s+/).filter(Boolean);
  const hits = [];
  for (const [url, chapter, heading, body] of window.chapters) {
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
if (/Mac/.test(navigator.platform)) document.querySelector('kbd').textContent = '⌘ K';
query.oninput = search;
modal.onclick = event => { if (event.target === modal) modal.close(); };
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
