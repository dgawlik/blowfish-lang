"""Build the offline programmer's manual from the adjacent Markdown chapters."""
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

HERE = Path(__file__).resolve().parent
DEST = HERE.parent / "docs"
ASSETS = HERE / "assets"
PARTS = {
    "Getting started": [
        ("index", "Your first program"), ("numbers", "Values and numbers"),
        ("text", "Strings and bytes"), ("control", "Control flow"),
        ("functions", "Functions and inference"),
    ],
    "Working with data": [
        ("records", "Records and rows"), ("variants", "Tagged variants"),
        ("nullable", "Nullability"), ("errors", "Effects and errors"),
        ("collections", "Collections"), ("codecs", "Using codecs"),
    ],
    "Abstraction": [
        ("closures", "Closures and iteration"), ("generics", "Generics"),
        ("interfaces", "Methods and interfaces"),
    ],
    "Runtime": [
        ("memory", "Memory and Perceus"), ("reuse", "FBIP and weak references"),
        ("threads", "Threads and mailboxes"), ("http", "HTTP clients and servers"),
        ("testing", "Testing and debugging"),
    ],
    "Projects": [
        ("modules", "Modules and visibility"), ("metadata", "Documentation and meta"),
        ("packages", "Packages and lockfiles"), ("registry", "Sparse repositories"),
        ("audit", "Capability reports"),
    ],
    "Native code": [
        ("c-abi", "The C ABI"), ("rust", "Rust interop"),
        ("performance", "Performance"), ("reference", "Quick reference"),
    ],
}
PAGES = [(slug, title, part) for part, items in PARTS.items() for slug, title in items]


class Blowfish(RegexLexer):
    tokens = {
        "root": [
            (r"//[^\n]*", Comment.Single), (r"/\*", Comment.Multiline, "comment"),
            (r'b"', String, "bytes"), (r'"', String, "string"),
            (r"'(?:\\.|[^'\\])*'", String.Char),
            (r"#[A-Z]\w*", Name.Tag),
            (words("true false null self".split(), suffix=r"\b"), Keyword.Constant),
            (words("fn let mut if else while for in loop break continue return match and or "
                   "not pub use as type opaque alias interface impl const extern ref dyn "
                   "spawn try_spawn effect".split(), suffix=r"\b"), Keyword),
            (r"(?:[iu](?:8|16|32|64|128|size)|f32|f64)\b", Keyword.Type),
            (r"[A-Z]\w*", Name.Class), (r"\w+(?=\s*\()", Name.Function),
            (r"(?:0x[\da-fA-F_]+|0b[01_]+|\d[\d_]*(?:\.\d+)?(?:[Ee][+-]?\d+)?)", Number),
            (r"\w+", Name), (r"::|->|=>|[?+*/=<>!-]", Operator), (r"\s+|.", Text),
        ],
        "comment": [(r"/\*", Comment.Multiline, "#push"), (r"\*/", Comment.Multiline, "#pop"),
                    (r"[^*/]+|.", Comment.Multiline)],
        "bytes": [(r'\\.', String.Escape), (r'"', String, "#pop"), (r'[^"\\]+', String)],
        "string": [(r'\\.', String.Escape), (r'"', String, "#pop"),
                   (r"\{", String.Interpol, "expr"), (r'[^"\\{]+', String)],
        "expr": [(r"\{", String.Interpol, "#push"), (r"}", String.Interpol, "#pop"),
                 include("root")],
    }


def fence(renderer, tokens, i, options, env):
    tok = tokens[i]
    lang, _, label = tok.info.partition(" ")
    default_captions = {"bash": "Bash", "sh": "Shell", "powershell": "PowerShell"}
    caption = label or default_captions.get(lang, "PowerShell")
    if lang == "text":
        caption = "Expected output"
    elif label == "excerpt":
        caption = "Report excerpt"
    filename = label and label not in ("excerpt", "output")
    download = ""
    if filename:
        url = f'examples/{env["slug"]}/{label}'
        path = env["out"] / url
        if not path.resolve().is_relative_to(env["out"].resolve()):
            raise ValueError(url)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(tok.content, encoding="utf-8", newline="\n")
        download = f'<a download href="{escape(url)}" aria-label="Download {escape(label)}" title="Download file">↓</a>'
    lexer = Blowfish() if lang == "blowfish" else get_lexer_by_name(lang)
    body = highlight(tok.content, lexer, HtmlFormatter(nowrap=True))
    return (f'<figure class="code {lang}"><figcaption><span>{escape(caption)}</span>'
            f'{download}<button class="copy" type="button" hidden>Copy</button></figcaption>'
            f'<pre tabindex="0"><code>{body}</code></pre></figure>\n')


def chapter(md, slug, out, search):
    source = (HERE / f"{slug}.md").read_text(encoding="utf-8")
    env = {"out": out, "slug": slug}
    tokens = md.parse(source, env)
    sections, ids = [], set()
    for i, t in enumerate(tokens):
        if t.type == "heading_open":
            name = tokens[i+1].content
            anchor = re.sub("[^a-z0-9]+", "-", name.lower()).strip("-")
            if anchor in ids:
                raise ValueError(f"{slug} has duplicate heading {name}")
            ids.add(anchor)
            t.attrSet("id", anchor)
            if t.tag == "h1":
                title = name
            else:
                sections.append((anchor, name))
            search.append([slug + ".html#" + anchor, title, name, ""])
        elif t.type == "inline":
            for child in t.children:
                if child.type == "link_open":
                    child.attrSet("href", re.sub(r"\.md(?=#|$)", ".html", child.attrGet("href")))
            search[-1][3] += " " + t.content.replace("`", "")
        elif t.type == "fence":
            search[-1][3] += " " + t.info + " " + t.content
    content = md.renderer.render(tokens, md.options, env)
    content = content.replace("<table>", '<div class="table" tabindex="0"><table>').replace("</table>", "</table></div>")
    toc = "".join(f'<a href="#{key}">{escape(text)}</a>' for key, text in sections)
    return title, content, toc


def sidebar(current):
    links, index = [], 0
    for part, items in PARTS.items():
        links.append(f"<h2>{part}</h2>")
        for slug, label in items:
            index += 1
            active = ' aria-current="page"' if slug == current else ""
            links.append(f'<a href="{slug}.html"{active}><small>{index:02}</small>{label}</a>')
    return "\n".join(links)


def pager(i):
    links = []
    for j, prompt in [(i-1, "← Previous"), (i+1, "Next →")]:
        if 0 <= j < len(PAGES):
            slug, label, _ = PAGES[j]
            links.append(f'<a href="{slug}.html"><small>{prompt}</small>{label}</a>')
    return "".join(links)


class Links(HTMLParser):
    def __init__(self):
        super().__init__()
        self.ids, self.paths = set(), []

    def handle_starttag(self, tag, attrs):
        for k, v in attrs:
            if k == "id":
                if v in self.ids:
                    raise ValueError("Duplicate HTML id " + v)
                self.ids.add(v)
            if k in ("src", "href"):
                self.paths.append(v)


def validate(out, search):
    pages = {}
    for page in out.glob("*.html"):
        parser = Links()
        parser.feed(page.read_text(encoding="utf-8"))
        pages[page.name] = parser
    for page, data in pages.items():
        for link in data.paths:
            if link.startswith(("http://", "https://")):
                continue
            name, _, fragment = unquote(link).partition("#")
            name = name or page
            if not (out / name).is_file() or (fragment and fragment not in pages[name].ids):
                raise ValueError(f"{page} links to missing {link}")
    for url, *_ in search:
        name, fragment = url.split("#")
        if fragment not in pages[name].ids:
            raise ValueError(url)


def build(out):
    chapters = {slug for slug, _, _ in PAGES}
    if chapters != {p.stem for p in HERE.glob("*.md")} or len(chapters) != len(PAGES):
        raise ValueError("Every chapter must occur exactly once in PARTS")
    md = MarkdownIt("commonmark", {"html": False}).enable("table")
    md.add_render_rule("fence", fence)
    template = (ASSETS / "page.html").read_text(encoding="utf-8")
    search = []
    for i, (slug, _, part) in enumerate(PAGES):
        title, content, toc = chapter(md, slug, out, search)
        fields = dict(title=escape(title), part=part, num=f"{i+1:02}", total=len(PAGES),
                      nav=sidebar(slug), toc=toc, article=content, pager=pager(i), slug=slug)
        (out / (slug + ".html")).write_text(template.format(**fields), encoding="utf-8", newline="\n")
    # Ship the same binary codec exercised by the standard library tests.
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
    (out / "search.js").write_text("window.chapters=" + json.dumps(search, ensure_ascii=False) + ";\n",
                                   encoding="utf-8", newline="\n")
    (out / ".nojekyll").touch()
    validate(out, search)
    print(f"Checked {len(PAGES)} pages and {len(search)} search destinations.")


if __name__ == "__main__":
    # Publish only after all pages pass link checks. Track generated files so a
    # removed chapter does not leave a stale copy, and preserve unrelated files.
    with TemporaryDirectory() as tmp:
        out = Path(tmp)
        build(out)
        manifest = DEST / ".generated.json"
        files = sorted(p.relative_to(out).as_posix() for p in out.rglob("*") if p.is_file())
        previous = json.loads(manifest.read_text()) if manifest.exists() else []
        shutil.copytree(out, DEST, dirs_exist_ok=True)
        for old in set(previous) - set(files):
            path = DEST / old
            if path.resolve().is_relative_to(DEST.resolve()) and path.is_file():
                path.unlink()
        manifest.write_text(json.dumps(files, indent=2) + "\n", encoding="utf-8", newline="\n")
