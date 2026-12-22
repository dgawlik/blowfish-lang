"""Build the offline Blowfish Language Manual from adjacent Markdown chapters.

Renders every Markdown chapter listed in ``PARTS`` through
``docs-template/assets/page.html`` into a self-contained static site under
``docs/``. The build pipeline handles:

- Custom syntax highlighting for Blowfish code fences via the ``Blowfish``
  Pygments lexer, plus extraction of labeled code blocks into downloadable
  files under ``examples/<slug>/``.
- Heading anchor generation, per-page table-of-contents extraction, relative
  ``.md``-to-``.html`` link rewriting, and search index emission
  (``search.js`` exposing ``window.chapters`` for ``file://`` browsing).
- Static asset copying (including ``tests/stdlib/framed.bf`` and LF-normalized
  ``install.sh``) and a ``.nojekyll`` marker for GitHub Pages.
- Post-build HTML validation checking for duplicate element IDs, broken local
  links/anchors, and dangling search destinations.
- Staged generation in a temporary directory followed by manifest-tracked
  synchronization (``.generated.json``) into ``docs/`` so stale outputs are
  pruned without risking a half-built site on failure.
"""
import json
import re
import shutil
from html import escape
from html.parser import HTMLParser
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.parse import unquote

from markdown_it import MarkdownIt
from pygments import highlight
from pygments.formatters import HtmlFormatter
from pygments.lexer import RegexLexer, include, words
from pygments.lexers import get_lexer_by_name
from pygments.token import Comment, Keyword, Name, Number, Operator, String, Text

# Directory layout relative to this build script inside `docs-template/`.
HERE = Path(__file__).resolve().parent
DEST = HERE.parent / "docs"
ASSETS = HERE / "assets"

# Canonical sidebar grouping and chapter reading order: part heading -> (slug, label) pairs.
# Every `<slug>.md` file in `HERE` must appear exactly once here.
PARTS = {
    "Getting started": [
        ("index", "Overview & install"),
        ("syntax", "Syntax, bindings & operators"),
        ("types", "Numbers, strings & bytes"),
        ("control", "Control flow & matching"),
    ],
    "Data modeling": [
        ("records", "Records, nominals & rows"),
        ("variants", "Tagged variants & ADTs"),
        ("nullable", "Nullability & narrowing"),
        ("collections", "Arrays, vectors & maps"),
    ],
    "Functions & abstraction": [
        ("functions", "Functions, mut & closures"),
        ("effects", "Effects & error handling"),
        ("generics", "Generics & interfaces"),
        ("metadata", "Metadata & reflection"),
        ("codecs", "JSON & custom codecs"),
    ],
    "Runtime & standard library": [
        ("memory", "Perceus RC, FBIP & Weak"),
        ("concurrency", "Threads & mailboxes"),
        ("io-and-os", "Files, paths, proc & time"),
        ("http", "Networking, TLS & HTTP"),
    ],
    "Projects & verification": [
        ("modules", "Modules, packages & registries"),
        ("testing", "Testing, leaks & auditing"),
    ],
    "Native interop & reference": [
        ("c-abi", "Direct C ABI"),
        ("rust", "Rust crate interop"),
        ("performance", "Performance & IR dumps"),
        ("reference", "Quick reference"),
    ],
}
# Flat ordered chapter list `(slug, title, part)` derived from `PARTS` for numbering and paging.
PAGES = [(slug, title, part) for part, items in PARTS.items() for slug, title in items]


class Blowfish(RegexLexer):
    """Pygments lexer for highlighting Blowfish source code in manual fences.

    Recognizes Blowfish's doc and nested block comments, byte and interpolated
    string literals, character literals, ``#Tag`` variant tags, keywords,
    primitive numeric types, capitalized type/module names, call-site function
    names, radix/exponent numeric literals, and core operators.

    Lexer states track nesting for ``/* ... */`` block comments and ``{ ... }``
    interpolation expressions inside double-quoted strings.
    """

    tokens = {
        "root": [
            (r"//[!\/][^\n]*", Comment.Special),
            (r"//[^\n]*", Comment.Single),
            (r"/\*", Comment.Multiline, "comment"),
            (r'b"', String, "bytes"),
            (r'"', String, "string"),
            (r"'(?:\\.|[^'\\])*'", String.Char),
            (r"#[A-Z]\w*", Name.Tag),
            (words("true false null self".split(), suffix=r"\b"), Keyword.Constant),
            (words("fn let mut if else while for in loop break continue return match and or "
                   "not pub use as type opaque alias interface impl const extern ref dyn "
                   "spawn try_spawn effect".split(), suffix=r"\b"), Keyword),
            (r"(?:[iu](?:8|16|32|64|128|size)|f32|f64)\b", Keyword.Type),
            (r"[A-Z]\w*", Name.Class),
            # Match identifiers followed by `(` as calls before falling back to plain names.
            (r"\w+(?=\s*\()", Name.Function),
            (r"(?:0[xX][\da-fA-F_]+|0[oO][0-7_]+|0[bB][01_]+|\d[\d_]*(?:\.\d[\d_]*)?(?:[Ee][+-]?\d[\d_]*)?)", Number),
            (r"\w+", Name),
            (r"::|->|=>|\.\.=|\.\.|\?\?|\?\.|[?+*/=<>!-]", Operator),
            (r"\s+|.", Text),
        ],
        "comment": [
            # Blowfish block comments nest, so push/pop to stay aligned with inner pairs.
            (r"/\*", Comment.Multiline, "#push"),
            (r"\*/", Comment.Multiline, "#pop"),
            (r"[^*/]+|.", Comment.Multiline),
        ],
        "bytes": [
            (r'\\.', String.Escape),
            (r'"', String, "#pop"),
            (r'[^"\\]+', String),
        ],
        "string": [
            (r'\\.', String.Escape),
            (r'"', String, "#pop"),
            (r"\{", String.Interpol, "expr"),
            (r'[^"\\{]+', String),
        ],
        "expr": [
            # Track nested braces so record or block literals inside interpolations do not exit early.
            (r"\{", String.Interpol, "#push"),
            (r"}", String.Interpol, "#pop"),
            include("root"),
        ],
    }


def fence(renderer, tokens, i, options, env):
    """Render a fenced code block as a highlighted ``<figure>`` element.

    Used as the custom ``markdown-it-py`` render rule for ``fence`` tokens.
    Interprets the fence info string as ``"<lang> [label]"``:

    - ``text`` fences are captioned ``"Expected output"``; ``excerpt`` labels
      are captioned ``"Excerpt"``; shell languages use friendly casing.
    - Any other non-empty label (excluding ``"excerpt"`` and ``"output"``) is
      treated as a downloadable filename, written under
      ``env["out"] / "examples" / env["slug"] / label``, and linked from the
      figure caption.

    Args:
        renderer: The active ``markdown-it-py`` renderer instance (unused).
        tokens: Sequence of parsed tokens for the current document.
        i: Index of the ``fence`` token within ``tokens``.
        options: Renderer option mapping (unused).
        env: Per-chapter render environment containing ``"out"`` (``Path``)
            and ``"slug"`` (``str``).

    Returns:
        An HTML ``<figure class="code ...">`` string containing caption
        controls and syntax-highlighted markup.

    Raises:
        ValueError: If a fence filename label resolves outside ``env["out"]``.
        pygments.util.ClassNotFound: If ``lang`` is neither ``"blowfish"`` nor
            a lexer name known to Pygments.
    """
    tok = tokens[i]
    lang, _, label = tok.info.partition(" ")
    default_captions = {"bash": "Bash", "sh": "Shell", "powershell": "PowerShell"}
    caption = label or default_captions.get(lang, lang.upper() if lang else "Code")
    if lang == "text":
        caption = "Expected output"
    elif label == "excerpt":
        caption = "Excerpt"
    # Only real filenames emit downloadable files; annotation labels stay inline-only.
    filename = label and label not in ("excerpt", "output")
    download = ""
    if filename:
        url = f'examples/{env["slug"]}/{label}'
        path = env["out"] / url
        # Guard against `../` or absolute paths escaping the staging output directory.
        if not path.resolve().is_relative_to(env["out"].resolve()):
            raise ValueError(url)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(tok.content, encoding="utf-8", newline="\n")
        download = f'<a download href="{escape(url)}" aria-label="Download {escape(label)}" title="Download file">↓</a>'
    lexer = Blowfish() if lang == "blowfish" else get_lexer_by_name(lang)
    # Emit bare spans because the enclosing <pre><code> wrapper is rendered below.
    body = highlight(tok.content, lexer, HtmlFormatter(nowrap=True))
    return (f'<figure class="code {lang}"><figcaption><span>{escape(caption)}</span>'
            f'{download}<button class="copy" type="button" hidden>Copy</button></figcaption>'
            f'<pre tabindex="0"><code>{body}</code></pre></figure>\n')


def chapter(md, slug, out, search):
    """Parse, enrich, and render a single Markdown chapter.

    Assigns unique slugified ``id`` attributes to headings, collects ``h2``
    entries for the right-hand table of contents, rewrites relative ``.md``
    links to ``.html``, wraps tables in focusable scroll containers, and
    appends ``[url, chapter_title, heading, text]`` entries to ``search`` for
    client-side search (matching the schema consumed by ``assets/site.js``).

    Args:
        md: Configured ``MarkdownIt`` instance with the ``fence`` rule installed.
        slug: Chapter identifier matching ``<slug>.md`` in ``HERE`` and ``PARTS``.
        out: Staging output directory passed through to ``fence`` for examples.
        search: Mutable list accumulating search index entries across chapters.

    Returns:
        A ``(title, content, toc)`` tuple containing the chapter display title,
        rendered article HTML, and table-of-contents anchor markup.

    Raises:
        ValueError: If two headings in the chapter produce the same anchor ID.
    """
    source = (HERE / f"{slug}.md").read_text(encoding="utf-8")
    env = {"out": out, "slug": slug}
    tokens = md.parse(source, env)
    sections, ids = [], set()
    title = None
    for i, t in enumerate(tokens):
        if t.type == "heading_open":
            name = tokens[i + 1].content
            anchor = re.sub("[^a-z0-9]+", "-", name.lower()).strip("-")
            if anchor in ids:
                raise ValueError(f"{slug} has duplicate heading {name}")
            ids.add(anchor)
            t.attrSet("id", anchor)
            if t.tag == "h1":
                title = name
            elif t.tag == "h2":
                sections.append((anchor, name))
            search.append([slug + ".html#" + anchor, title or name, name, ""])
        elif t.type == "inline":
            for child in t.children or []:
                if child.type == "link_open":
                    href = child.attrGet("href") or ""
                    # Rewrite internal chapter references while preserving external URLs.
                    if not href.startswith(("http://", "https://")):
                        child.attrSet("href", re.sub(r"\.md(?=#|$)", ".html", href))
            if search:
                # Strip inline backticks so search queries match identifier text cleanly.
                search[-1][3] += " " + t.content.replace("`", "")
        elif t.type == "fence":
            if search:
                search[-1][3] += " " + t.info + " " + t.content
    if title is None:
        # Allow hero HTML on index.md to supply its own <h1>; fall back to PARTS title.
        title = next(label for s, label, _ in PAGES if s == slug)
        if not search or search[0][0].split("#")[0] != slug + ".html":
            search.insert(0, [slug + ".html#main", title, title, ""])
    content = md.renderer.render(tokens, md.options, env)
    # Wrap tables in a keyboard-focusable container so wide tables scroll horizontally.
    content = content.replace("<table>", '<div class="table" tabindex="0"><table>').replace("</table>", "</table></div>")
    toc = "".join(f'<a href="#{key}">{escape(text)}</a>' for key, text in sections)
    return title, content, toc


def sidebar(current):
    """Build the grouped chapter navigation HTML for the left sidebar.

    Chapters are numbered continuously across all groups in ``PARTS``. The
    active chapter link receives ``aria-current="page"`` for accessibility and
    client-side scroll positioning.

    Args:
        current: Slug of the chapter currently being rendered.

    Returns:
        Newline-joined HTML containing part headings and numbered chapter links.
    """
    links, index = [], 0
    for part, items in PARTS.items():
        links.append(f"<h2>{part}</h2>")
        for slug, label in items:
            index += 1
            active = ' aria-current="page"' if slug == current else ""
            links.append(f'<a href="{slug}.html"{active}><small>{index:02}</small>{label}</a>')
    return "\n".join(links)


def pager(i):
    """Build previous/next chapter links for the bottom pager bar.

    Args:
        i: Zero-based index of the current chapter in ``PAGES``.

    Returns:
        HTML string containing zero, one, or two anchor elements for adjacent
        chapters, omitting out-of-range ends.
    """
    links = []
    for j, prompt in [(i - 1, "← Previous"), (i + 1, "Next →")]:
        if 0 <= j < len(PAGES):
            slug, label, _ = PAGES[j]
            links.append(f'<a href="{slug}.html"><small>{prompt}</small>{label}</a>')
    return "".join(links)


class Links(HTMLParser):
    """Single-pass HTML parser that records element IDs and local asset/link targets.

    Used by :func:`validate` to verify ID uniqueness within each generated page
    and to collect ``src``/``href`` values for link checking.

    Attributes:
        ids: Set of all ``id`` attribute values encountered in the parsed page.
        paths: List of all ``src`` and ``href`` attribute values encountered.
    """

    def __init__(self):
        """Initialize empty ID and link collections."""
        super().__init__()
        self.ids, self.paths = set(), []

    def handle_starttag(self, tag, attrs):
        """Record ``id``, ``src``, and ``href`` attributes from an opening tag.

        Args:
            tag: Lowercased HTML tag name (unused).
            attrs: List of ``(name, value)`` attribute pairs from the parser.

        Raises:
            ValueError: If an ``id`` attribute duplicates one already seen in
                the same HTML document.
        """
        for k, v in attrs:
            if k == "id":
                if v in self.ids:
                    raise ValueError("Duplicate HTML id " + v)
                self.ids.add(v)
            if k in ("src", "href"):
                self.paths.append(v)


def validate(out, search):
    """Validate internal links, fragment anchors, IDs, and search destinations.

    Parses every top-level ``*.html`` file in ``out`` with :class:`Links`,
    checks that every non-``http(s)`` ``src``/``href`` points to an existing file
    and (if a fragment is present) an existing ID in the target page, and
    confirms that every entry in ``search`` resolves to a valid page ID.

    Args:
        out: Staging directory containing the generated site files.
        search: Search index list built by :func:`chapter`.

    Raises:
        ValueError: If a duplicate HTML ID, missing target file/fragment, or
            dangling search destination is found.
    """
    pages = {}
    for page in out.glob("*.html"):
        parser = Links()
        parser.feed(page.read_text(encoding="utf-8"))
        pages[page.name] = parser
    for page, data in pages.items():
        for link in data.paths:
            if link.startswith(("http://", "https://")):
                continue
            # Decode percent-escapes before filesystem lookup; empty name targets the current page.
            name, _, fragment = unquote(link).partition("#")
            name = name or page
            if not (out / name).is_file() or (fragment and fragment not in pages[name].ids):
                raise ValueError(f"{page} links to missing {link}")
    for url, *_ in search:
        name, fragment = url.split("#")
        if fragment not in pages[name].ids:
            raise ValueError(url)


def build(out):
    """Build and validate the complete static manual inside ``out``.

    Verifies that ``PARTS`` matches the set of ``*.md`` files in ``HERE`` with
    no missing, extra, or duplicate slugs; renders each chapter through
    ``assets/page.html``; copies ``tests/stdlib/framed.bf`` and static assets;
    writes LF-normalized ``install.sh``, ``search.js``, and ``.nojekyll``; and
    runs :func:`validate` before printing a build summary.

    Args:
        out: Empty staging directory to populate with generated site files.

    Raises:
        ValueError: If ``PARTS`` is out of sync with Markdown files in ``HERE``
            or if chapter rendering/validation fails.
    """
    chapters = {slug for slug, _, _ in PAGES}
    present = {p.stem for p in HERE.glob("*.md")}
    if chapters != present or len(chapters) != len(PAGES):
        missing = sorted(chapters - present)
        extra = sorted(present - chapters)
        raise ValueError(f"PARTS mismatch: missing={missing}, extra={extra}")
    md = MarkdownIt("commonmark", {"html": True}).enable("table")
    md.add_render_rule("fence", fence)
    template = (ASSETS / "page.html").read_text(encoding="utf-8")
    search = []
    for i, (slug, _, part) in enumerate(PAGES):
        title, content, toc = chapter(md, slug, out, search)
        fields = dict(
            title=escape(title),
            part=part,
            num=f"{i + 1:02}",
            total=len(PAGES),
            nav=sidebar(slug),
            toc=toc,
            article=content,
            pager=pager(i),
            slug=slug,
        )
        (out / (slug + ".html")).write_text(template.format(**fields), encoding="utf-8", newline="\n")
    # Ship the same binary codec exercised by the standard library tests.
    (out / "examples/codecs").mkdir(parents=True, exist_ok=True)
    shutil.copyfile(HERE.parent / "tests/stdlib/framed.bf", out / "examples/codecs/framed.bf")
    for item in ("style.css", "site.js", "fish.svg", "install.ps1"):
        shutil.copyfile(ASSETS / item, out / item)
    # Keep Unix LF line endings on install.sh so `curl ... | bash` always works cleanly.
    (out / "install.sh").write_text(
        (ASSETS / "install.sh").read_text(encoding="utf-8"),
        encoding="utf-8",
        newline="\n",
    )
    # A local script works even when the manual is opened via file://.
    (out / "search.js").write_text(
        "window.chapters=" + json.dumps(search, ensure_ascii=False) + ";\n",
        encoding="utf-8",
        newline="\n",
    )
    (out / ".nojekyll").touch()
    validate(out, search)
    print(f"Checked {len(PAGES)} pages and {len(search)} search destinations.")


if __name__ == "__main__":
    # Build in a temporary directory first so validation failures leave `docs/` untouched.
    with TemporaryDirectory() as tmp:
        out = Path(tmp)
        build(out)
        manifest = DEST / ".generated.json"
        files = sorted(p.relative_to(out).as_posix() for p in out.rglob("*") if p.is_file())
        previous = json.loads(manifest.read_text()) if manifest.exists() else []
        shutil.copytree(out, DEST, dirs_exist_ok=True)
        # Remove only files tracked by the previous manifest, leaving unrelated files intact.
        for old in set(previous) - set(files):
            path = DEST / old
            if path.resolve().is_relative_to(DEST.resolve()) and path.is_file():
                path.unlink()
        manifest.write_text(json.dumps(files, indent=2) + "\n", encoding="utf-8", newline="\n")
