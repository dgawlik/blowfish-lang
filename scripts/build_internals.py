"""Build the Blowfish Compiler Internals HTML site under ``docs/internals/``.

Runs ``cargo doc --workspace --no-deps --document-private-items`` across all
Rust workspace crates to render every ``//!`` and ``///`` comment (including
private and ``pub(crate)`` internals, intra-doc links, trait implementations,
client-side search, and syntax-highlighted sources), injects a compact
Blowfish navigation bar into every generated rustdoc page, and generates a
Blowfish-themed architectural landing page at ``docs/internals/index.html``
whose crate summaries and module links are extracted directly from the
workspace sources and rustdoc output.

Usage::

    python scripts/build_internals.py
    python scripts/build_internals.py --out docs/internals
    python scripts/build_internals.py --skip-cargo   # reuse existing target/doc
"""

from __future__ import annotations

import argparse
import os
import platform
import re
import shutil
import subprocess
import sys
import tomllib
from html import escape
from html.parser import HTMLParser
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.parse import unquote

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_OUT = ROOT / "docs" / "internals"
FISH_SVG = ROOT / "docs-template" / "assets" / "fish.svg"

# Architectural grouping for the landing page. Every member in Cargo.toml
# should appear here; any newly added crate falls into an "Other crates" group.
CRATE_GROUPS: list[tuple[str, str, list[str]]] = [
    (
        "Frontend & Diagnostics",
        "Source storage, spans, diagnostics, lexing, and Stage 1 AST parsing.",
        ["bf-diagnostics", "bf-syntax"],
    ),
    (
        "Type Inference & Typed HIR",
        "Hindley-Milner type/effect inference, row polymorphism, monomorphization, and concrete memory layouts.",
        ["bf-types", "bf-hir"],
    ),
    (
        "Perceus IR & Cranelift Codegen",
        "SSA block-parameter IR, borrow inference, Perceus RC/FBIP reuse, and Cranelift JIT/AOT code generation.",
        ["bf-ir", "bf-codegen"],
    ),
    (
        "Runtime & Native Targets",
        "mimalloc-backed runtime library, biased RC primitives, OS/TLS/concurrency hooks, and standalone/staticlib shims.",
        ["bf-rt", "bf-standalone", "bf-staticlib"],
    ),
    (
        "Standard Library & Packages",
        "Embedded Blowfish-written stdlib sources and source-only bundle resolution, auditing, locking, and packing.",
        ["bf-stdlib", "bf-bundle"],
    ),
    (
        "CLI & Editor Tooling",
        "Command-line driver, Cargo-free native linker/bridge orchestration, and persistent editor analysis worker.",
        ["bf-cli", "bf-analyzer"],
    ),
]

# Pipeline stages rendered in the top architectural flow diagram.
PIPELINE_STAGES: list[tuple[str, str, str, str]] = [
    ("1", "Lex & Parse", "bf-syntax", "UTF-8 tokens & untyped AST"),
    ("2", "Infer & Mono", "bf-types", "HM types, rows & effects"),
    ("3", "Typed HIR", "bf-hir", "Concrete types & layouts"),
    ("4", "Perceus IR", "bf-ir", "Borrow, RC & FBIP reuse"),
    ("5", "Cranelift", "bf-codegen", "JIT & AOT native codegen"),
    ("6", "Runtime", "bf-rt", "Biased RC, CoW & OS hooks"),
]

# Injected into <head> of every rustdoc page via `--html-in-header`.
RUSTDOC_HEAD_HTML = """\
<style id="bf-internals-chrome">
/* Keep the bar hidden until moved inside #main-content so body.rustdoc flex row is untouched. */
body > .bf-internals-bar {
  display: none;
}
.bf-internals-bar {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 10px 14px;
  margin: 0 0 18px 0;
  padding: 9px 14px;
  border-radius: 10px;
  border: 1px solid var(--headings-border-bottom-color, rgba(127, 127, 127, 0.28));
  background: var(--sidebar-background-color, rgba(127, 127, 127, 0.08));
  font-family: "Segoe UI", -apple-system, BlinkMacSystemFont, "Inter", system-ui, sans-serif;
  font-size: 13.5px;
  line-height: 1.3;
}
.bf-internals-bar a {
  color: var(--link-color, #0b7a75);
  text-decoration: none;
  font-weight: 500;
}
.bf-internals-bar a:hover {
  text-decoration: underline;
}
.bf-internals-bar .bf-brand {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  color: var(--main-color, inherit);
  font-weight: 700;
  margin-right: auto;
}
.bf-internals-bar .bf-brand:hover {
  text-decoration: none;
  opacity: 0.9;
}
.bf-internals-bar .bf-pill {
  font-size: 11px;
  font-weight: 700;
  padding: 2px 7px;
  border-radius: 999px;
  border: 1px solid var(--headings-border-bottom-color, rgba(127, 127, 127, 0.35));
  opacity: 0.85;
}
.bf-internals-bar .bf-sep {
  opacity: 0.4;
  user-select: none;
}
</style>
<script>
(function () {
  var meta = document.querySelector('meta[name="rustdoc-vars"]');
  if (!meta) return;
  var root = meta.getAttribute('data-root-path') || './';
  var icon = document.querySelector('link[rel="icon"]');
  if (icon) icon.href = root + 'fish.svg';
})();
</script>
"""

# Injected before </body> of every rustdoc page via `--html-after-content`, then
# moved to the top of `#main-content` so rustdoc's flex-row sidebar layout stays intact.
RUSTDOC_AFTER_CONTENT_TEMPLATE = """\
<nav class="bf-internals-bar" aria-label="Blowfish Internals Navigation">
  <a class="bf-brand" data-bf-href="index.html" href="index.html">
    <img data-bf-src="fish.svg" src="fish.svg" alt="" width="24" height="21">
    <span>Blowfish Internals</span>
    <span class="bf-pill">v__VERSION__</span>
  </a>
  <a data-bf-href="index.html" href="index.html">Overview &amp; Crates</a>
  <span class="bf-sep" aria-hidden="true">/</span>
  <a data-bf-href="../index.html" href="../index.html">Language Manual</a>
  <span class="bf-sep" aria-hidden="true">/</span>
  <a href="https://github.com/dgawlik/blowfish-lang" target="_blank" rel="noopener">GitHub</a>
</nav>
<script>
(function () {
  var meta = document.querySelector('meta[name="rustdoc-vars"]');
  var root = (meta && meta.getAttribute('data-root-path')) || './';
  var bar = document.currentScript && document.currentScript.previousElementSibling;
  if (!bar) return;
  bar.querySelectorAll('[data-bf-href]').forEach(function (el) {
    el.setAttribute('href', root + el.getAttribute('data-bf-href'));
  });
  bar.querySelectorAll('[data-bf-src]').forEach(function (el) {
    el.setAttribute('src', root + el.getAttribute('data-bf-src'));
  });
  var target = document.getElementById('main-content') || document.querySelector('main');
  if (target) {
    target.insertBefore(bar, target.firstChild);
  }
})();
</script>
"""

INTERNALS_CSS = """\
* { box-sizing: border-box }
:root {
  --bg: #f8fbfd;
  --surface: #ffffff;
  --ink: #0e2235;
  --body: #294156;
  --muted: #567188;
  --line: #d9e6ef;
  --soft: #eef5fa;
  --accent: #0b7a75;
  --accent-hover: #085f5b;
  --tint: #e4f5f4;
  --gold: #d98218;
  --gold-soft: #fff5e3;
  --gold-line: #f4d39c;
  --coral: #d95342;
  --coral-soft: #ffefed;
  --shadow-sm: 0 1px 2px rgba(14, 34, 53, .05), 0 4px 12px rgba(14, 34, 53, .04);
  --shadow-md: 0 8px 28px rgba(14, 34, 53, .09);
  --header: 66px;
}
.dark {
  color-scheme: dark;
  --bg: #0a141f;
  --surface: #101e2d;
  --ink: #eef7ff;
  --body: #c4d7e8;
  --muted: #84a2bc;
  --line: #1e3449;
  --soft: #132537;
  --accent: #4fd1c5;
  --accent-hover: #76e4da;
  --tint: #133640;
  --gold: #f6b756;
  --gold-soft: #2a2114;
  --gold-line: #5b431f;
  --coral: #ff8577;
  --coral-soft: #2e1a1c;
  --shadow-sm: 0 2px 10px rgba(0, 0, 0, .28);
  --shadow-md: 0 12px 32px rgba(0, 0, 0, .42);
}

html { scroll-behavior: smooth }
body {
  margin: 0;
  color: var(--body);
  background: var(--bg);
  font: 16px/1.65 "Segoe UI", -apple-system, BlinkMacSystemFont, "Inter", system-ui, sans-serif;
  -webkit-font-smoothing: antialiased;
}
a { color: var(--accent); text-decoration: none; transition: color .15s ease, background-color .15s ease, border-color .15s ease }
a:hover { color: var(--accent-hover) }
code {
  font-family: "Cascadia Code", "JetBrains Mono", "Fira Code", Consolas, monospace;
  font-size: .88em;
  background: var(--soft);
  color: var(--ink);
  padding: 1px 6px;
  border-radius: 5px;
  border: 1px solid var(--line);
}
button { cursor: pointer; border: 0; background: none; color: inherit; font: inherit }
:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px }

header {
  position: sticky; top: 0; z-index: 10;
  background: color-mix(in srgb, var(--surface) 90%, transparent);
  backdrop-filter: blur(12px);
  -webkit-backdrop-filter: blur(12px);
  border-bottom: 1px solid var(--line);
}
.top, .wrap { max-width: 1260px; margin: auto; padding: 0 clamp(16px, 3vw, 36px) }
.top {
  min-height: var(--header);
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 12px 16px;
  font-size: 14px;
  font-weight: 500;
  padding-top: 8px;
  padding-bottom: 8px;
}
.brand {
  display: inline-flex;
  align-items: center;
  gap: 10px;
  color: var(--ink);
  font-size: 20px;
  font-weight: 780;
  letter-spacing: -.03em;
  margin-right: auto;
}
.brand img { transition: transform .35s cubic-bezier(.34, 1.56, .64, 1) }
.brand:hover img { transform: rotate(-7deg) scale(1.07) }
.ver-pill {
  font-size: 11.5px; font-weight: 700; letter-spacing: .02em;
  padding: 2px 8px; border-radius: 999px;
  background: var(--gold-soft); color: var(--gold); border: 1px solid var(--gold-line);
}
.top-link { color: var(--muted); padding: 6px 10px; border-radius: 8px; font-weight: 550 }
.top-link:hover { color: var(--accent); background: var(--tint) }

.search-form {
  display: flex;
  align-items: center;
  gap: 8px;
  background: var(--soft);
  border: 1px solid var(--line);
  border-radius: 9px;
  padding: 5px 10px;
  width: min(320px, 100%);
  transition: border-color .15s ease, background-color .15s ease;
}
.search-form:focus-within {
  border-color: var(--accent);
  background: var(--surface);
}
.search-form input {
  border: 0;
  background: transparent;
  color: var(--ink);
  font: inherit;
  width: 100%;
  outline: none;
}
.search-form input::placeholder { color: var(--muted) }
.search-form kbd {
  background: var(--surface);
  border: 1px solid var(--line);
  border-radius: 5px;
  padding: 1px 6px;
  font-size: 11px;
  color: var(--muted);
  white-space: nowrap;
}
#theme {
  line-height: 1; font-size: 19px; padding: 7px 9px; border-radius: 9px; color: var(--muted);
}
#theme:hover { color: var(--gold); background: var(--gold-soft) }

main.wrap { padding-top: 32px; padding-bottom: 64px }

.hero {
  background:
    radial-gradient(circle at 92% 18%, color-mix(in srgb, var(--accent) 13%, transparent), transparent 45%),
    radial-gradient(circle at 8% 92%, color-mix(in srgb, var(--gold) 12%, transparent), transparent 42%),
    var(--surface);
  border: 1px solid var(--line);
  border-radius: 18px;
  padding: clamp(24px, 3.6vw, 40px);
  box-shadow: var(--shadow-sm);
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto;
  gap: 24px;
  align-items: center;
}
.eyebrow {
  display: inline-flex; align-items: center; gap: 8px;
  font-size: 12.5px; font-weight: 700; letter-spacing: .04em; text-transform: uppercase;
  color: var(--accent); background: var(--tint);
  padding: 4px 12px; border-radius: 999px;
}
.hero h1 {
  margin: 14px 0 10px;
  color: var(--ink);
  font-size: clamp(28px, 3.6vw, 40px);
  line-height: 1.15;
  letter-spacing: -.03em;
}
.hero p.lead {
  margin: 0 0 18px;
  max-width: 72ch;
  font-size: 16.5px;
  color: var(--body);
}
.stats {
  display: flex; flex-wrap: wrap; gap: 10px;
}
.stat-pill {
  font-size: 13px; font-weight: 600;
  color: var(--ink); background: var(--soft); border: 1px solid var(--line);
  padding: 5px 11px; border-radius: 9px;
}
.hero-mascot {
  width: clamp(92px, 11vw, 134px);
  height: auto;
  filter: drop-shadow(0 8px 18px rgba(11, 122, 117, .18));
}

.section-head {
  margin: 38px 0 14px;
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 6px 16px;
  border-bottom: 1px solid var(--line);
  padding-bottom: 8px;
}
.section-head h2 {
  margin: 0;
  color: var(--ink);
  font-size: 21px;
  letter-spacing: -.02em;
}
.section-head p {
  margin: 0;
  color: var(--muted);
  font-size: 14px;
}

.pipeline {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(175px, 1fr));
  gap: 12px;
}
.stage {
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding: 14px 16px;
  border-radius: 13px;
  border: 1px solid var(--line);
  background: var(--surface);
  box-shadow: var(--shadow-sm);
  color: var(--body);
  position: relative;
}
.stage:hover {
  border-color: var(--accent);
  transform: translateY(-1px);
  box-shadow: var(--shadow-md);
}
.stage-num {
  font-size: 11px; font-weight: 750; letter-spacing: .05em; text-transform: uppercase;
  color: var(--accent);
}
.stage strong { color: var(--ink); font-size: 15.5px }
.stage code { align-self: flex-start; margin-top: 2px; font-size: 12px }
.stage span.desc { font-size: 13px; color: var(--muted); margin-top: 2px }

.crate-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(340px, 1fr));
  gap: 16px;
}
.crate-card {
  display: flex;
  flex-direction: column;
  gap: 10px;
  background: var(--surface);
  border: 1px solid var(--line);
  border-radius: 14px;
  padding: 18px 20px;
  box-shadow: var(--shadow-sm);
  transition: border-color .15s ease, box-shadow .15s ease, transform .15s ease;
}
.crate-card:hover {
  border-color: var(--accent);
  box-shadow: var(--shadow-md);
}
.crate-top {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
.crate-title {
  font-size: 18px;
  font-weight: 760;
  color: var(--ink);
  letter-spacing: -.015em;
  margin-right: auto;
}
.crate-title:hover { color: var(--accent) }
.badge {
  font-size: 11px; font-weight: 700; text-transform: uppercase; letter-spacing: .04em;
  padding: 2px 7px; border-radius: 999px;
  border: 1px solid var(--line); background: var(--soft); color: var(--muted);
}
.badge.lib { background: var(--tint); color: var(--accent); border-color: color-mix(in srgb, var(--accent) 30%, transparent) }
.badge.bin { background: var(--gold-soft); color: var(--gold); border-color: var(--gold-line) }
.crate-summary {
  margin: 0;
  font-size: 14.5px;
  color: var(--body);
}
.mod-list {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
}
.mod-chip {
  font-family: "Cascadia Code", "JetBrains Mono", "Fira Code", Consolas, monospace;
  font-size: 12px;
  padding: 2px 8px;
  border-radius: 7px;
  background: var(--soft);
  border: 1px solid var(--line);
  color: var(--ink);
}
.mod-chip:hover {
  background: var(--tint);
  border-color: var(--accent);
  color: var(--accent);
}
.crate-links {
  margin-top: auto;
  padding-top: 8px;
  border-top: 1px solid var(--line);
  display: flex;
  align-items: center;
  gap: 14px;
  font-size: 13.5px;
  font-weight: 600;
}
.crate-links .files {
  margin-left: auto;
  font-size: 12.5px;
  font-weight: 500;
  color: var(--muted);
}

footer {
  margin-top: 48px;
  padding-top: 20px;
  border-top: 1px solid var(--line);
  font-size: 13.5px;
  color: var(--muted);
  display: flex;
  flex-wrap: wrap;
  gap: 8px 20px;
  justify-content: space-between;
}

@media (max-width: 720px) {
  .hero { grid-template-columns: 1fr }
  .hero-mascot { display: none }
  .crate-grid { grid-template-columns: 1fr }
}
"""


def detect_host_is_arm64() -> bool:
    """Detect whether the active Rust toolchain targets ARM64 (even under x64 Python emulation)."""
    res = subprocess.run(["rustc", "-vV"], capture_output=True, text=True, check=False)
    for line in res.stdout.splitlines():
        if line.startswith("host:"):
            return "aarch64" in line.lower() or "arm64" in line.lower()
    arch = (
        os.environ.get("PROCESSOR_ARCHITEW6432")
        or os.environ.get("PROCESSOR_ARCHITECTURE")
        or platform.machine()
    ).lower()
    return arch in ("arm64", "aarch64")


def find_vs_vcvars() -> Path | None:
    """Locate a Visual Studio ``vcvars*.bat`` script for the Rust host architecture on Windows."""
    if os.name != "nt":
        return None
    script_name = "vcvarsarm64.bat" if detect_host_is_arm64() else "vcvars64.bat"

    vswhere = Path(os.environ.get("ProgramFiles(x86)", r"C:\Program Files (x86)")) / (
        r"Microsoft Visual Studio\Installer\vswhere.exe"
    )
    candidates: list[Path] = []
    if vswhere.is_file():
        res = subprocess.run(
            [str(vswhere), "-latest", "-property", "installationPath"],
            capture_output=True,
            text=True,
            check=False,
        )
        install = res.stdout.strip()
        if install:
            candidates.append(Path(install) / "VC" / "Auxiliary" / "Build" / script_name)

    vs_root = Path(os.environ.get("ProgramFiles", r"C:\Program Files")) / "Microsoft Visual Studio"
    if vs_root.is_dir():
        for year_dir in sorted(vs_root.iterdir(), reverse=True):
            for edition in ("Community", "Professional", "Enterprise", "BuildTools"):
                candidates.append(year_dir / edition / "VC" / "Auxiliary" / "Build" / script_name)

    for cand in candidates:
        if cand.is_file():
            return cand
    return None


def build_cargo_env() -> dict[str, str]:
    """Return an environment ready to run ``cargo doc`` (loading MSVC vars on Windows if needed)."""
    env = os.environ.copy()
    if os.name == "nt" and not env.get("INCLUDE"):
        vcvars = find_vs_vcvars()
        if vcvars is not None:
            print(f"Loading MSVC environment from {vcvars} ...", flush=True)
            res = subprocess.run(
                f'call "{vcvars}" >nul && set',
                shell=True,
                capture_output=True,
                text=True,
                check=True,
            )
            for line in res.stdout.splitlines():
                if "=" in line:
                    k, v = line.split("=", 1)
                    if k:
                        env[k] = v
    return env


def load_workspace_crates() -> tuple[str, dict[str, dict]]:
    """Read workspace version and per-crate metadata from Cargo.toml manifests."""
    ws_data = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    version = ws_data.get("workspace", {}).get("package", {}).get("version", "0.0.0")
    members = ws_data.get("workspace", {}).get("members", [])

    crates: dict[str, dict] = {}
    for rel in members:
        crate_dir = ROOT / rel
        manifest = tomllib.loads((crate_dir / "Cargo.toml").read_text(encoding="utf-8"))
        pkg_name = manifest["package"]["name"]
        src_dir = crate_dir / "src"
        has_lib = (src_dir / "lib.rs").is_file()
        bins = manifest.get("bin", [])

        if has_lib:
            kind = "lib"
            lib_name = manifest.get("lib", {}).get("name") or pkg_name.replace("-", "_")
            doc_dir = lib_name.replace("-", "_")
            entry_rel = "lib.rs"
        else:
            kind = "bin"
            bin_name = bins[0]["name"] if bins else pkg_name
            doc_dir = bin_name.replace("-", "_")
            entry_rel = "main.rs"

        rs_files = sorted(src_dir.rglob("*.rs"))
        summary = extract_crate_summary(src_dir / entry_rel)
        crates[pkg_name] = {
            "pkg_name": pkg_name,
            "doc_dir": doc_dir,
            "kind": kind,
            "crate_dir": crate_dir,
            "entry_rel": entry_rel,
            "rs_count": len(rs_files),
            "summary": summary,
        }
    return version, crates


def extract_crate_summary(entry_path: Path) -> str:
    """Extract the opening ``//!`` paragraph from a crate root source file."""
    lines: list[str] = []
    started = False
    for raw in entry_path.read_text(encoding="utf-8").splitlines():
        stripped = raw.lstrip()
        if stripped.startswith("//!"):
            text = stripped[3:].strip()
            if not text:
                if started:
                    break
                continue
            if text.startswith("#"):
                break
            started = True
            lines.append(text)
        elif started or stripped:
            break
    joined = " ".join(lines).strip()
    return format_inline_doc(joined) if joined else "Workspace crate documentation."


def format_inline_doc(text: str) -> str:
    """Convert basic rustdoc inline syntax (``[`Item`]``, `` `code` ``) to safe HTML."""
    # Collapse rustdoc intra-doc links `[`Foo`]` or `[Foo]` into inline code.
    text = re.sub(r"\[`([^`]+)`\]", r"`\1`", text)
    parts: list[str] = []
    pos = 0
    for match in re.finditer(r"`([^`]+)`", text):
        parts.append(escape(text[pos : match.start()]))
        parts.append(f"<code>{escape(match.group(1))}</code>")
        pos = match.end()
    parts.append(escape(text[pos:]))
    return "".join(parts)


def discover_submodules(doc_root: Path, doc_dir: str) -> list[str]:
    """Return sorted direct submodule names generated by rustdoc under ``<doc_root>/<doc_dir>/``."""
    crate_doc = doc_root / doc_dir
    if not crate_doc.is_dir():
        return []
    mods = []
    for child in sorted(crate_doc.iterdir()):
        if child.is_dir() and (child / "index.html").is_file():
            mods.append(child.name)
    return mods


def render_landing_page(version: str, crates: dict[str, dict], doc_root: Path) -> str:
    """Render the custom Blowfish-themed landing page for ``docs/internals/index.html``."""
    total_rs = sum(c["rs_count"] for c in crates.values())
    total_mods = 0
    for c in crates.values():
        c["mods"] = discover_submodules(doc_root, c["doc_dir"])
        total_mods += len(c["mods"])

    # Pipeline flow cards.
    stage_cards: list[str] = []
    for num, label, pkg, desc in PIPELINE_STAGES:
        info = crates[pkg]
        href = f"{info['doc_dir']}/index.html"
        stage_cards.append(
            f'<a class="stage" href="{escape(href)}">'
            f'<span class="stage-num">Stage {escape(num)}</span>'
            f"<strong>{escape(label)}</strong>"
            f"<code>{escape(pkg)}</code>"
            f'<span class="desc">{escape(desc)}</span>'
            f"</a>"
        )

    # Group cards, preserving any uncategorized workspace crates safely.
    assigned: set[str] = set()
    groups = list(CRATE_GROUPS)
    for _, _, members in groups:
        assigned.update(members)
    extras = sorted(set(crates) - assigned)
    if extras:
        groups.append(("Additional Workspace Crates", "Other crates in the Rust workspace.", extras))

    group_sections: list[str] = []
    for title, subtitle, members in groups:
        cards: list[str] = []
        for pkg in members:
            if pkg not in crates:
                continue
            c = crates[pkg]
            doc_dir = c["doc_dir"]
            src_href = f"src/{doc_dir}/{c['entry_rel']}.html"
            mod_chips = "".join(
                f'<a class="mod-chip" href="{escape(doc_dir)}/{escape(m)}/index.html">{escape(m)}</a>'
                for m in c["mods"]
            )
            mod_block = f'<div class="mod-list">{mod_chips}</div>' if mod_chips else ""
            file_label = "1 file" if c["rs_count"] == 1 else f"{c['rs_count']} files"
            crate_heading = pkg if doc_dir == pkg.replace("-", "_") else f"{pkg} ({doc_dir})"
            cards.append(
                f'<article class="crate-card">'
                f'  <div class="crate-top">'
                f'    <a class="crate-title" href="{escape(doc_dir)}/index.html">{escape(crate_heading)}</a>'
                f'    <span class="badge {escape(c["kind"])}">{escape(c["kind"])}</span>'
                f"  </div>"
                f'  <p class="crate-summary">{c["summary"]}</p>'
                f"  {mod_block}"
                f'  <div class="crate-links">'
                f'    <a href="{escape(doc_dir)}/index.html">Crate docs →</a>'
                f'    <a href="{escape(doc_dir)}/all.html">All items</a>'
                f'    <a href="{escape(src_href)}">Source</a>'
                f'    <span class="files">{escape(file_label)}</span>'
                f"  </div>"
                f"</article>"
            )
        group_sections.append(
            f'<section>'
            f'  <div class="section-head"><h2>{escape(title)}</h2><p>{escape(subtitle)}</p></div>'
            f'  <div class="crate-grid">{"".join(cards)}</div>'
            f"</section>"
        )

    default_search_target = "bf_hir/index.html"
    return f"""<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <meta name="description" content="Blowfish Compiler Internals — Rustdoc API & private-item documentation generated from the Blowfish Rust workspace.">
  <title>Blowfish Compiler Internals (v{escape(version)})</title>
  <link rel="icon" href="fish.svg">
  <link rel="stylesheet" href="internals.css">
</head>
<body>
<header>
  <div class="top">
    <a class="brand" href="index.html">
      <img src="fish.svg" alt="" width="40" height="34">
      <span>Blowfish Internals</span>
      <span class="ver-pill">v{escape(version)}</span>
    </a>
    <form class="search-form" id="search-form" action="{default_search_target}" method="get" role="search">
      <input id="search-input" name="search" type="search" placeholder="Search crates, structs, fns…" aria-label="Search Rust workspace symbols" autocomplete="off">
      <kbd>Ctrl K</kbd>
    </form>
    <a class="top-link" href="../index.html">Language Manual</a>
    <a class="top-link" href="settings.html">Settings</a>
    <a class="top-link" href="help.html">Rustdoc Help</a>
    <a class="top-link" href="https://github.com/dgawlik/blowfish-lang" target="_blank" rel="noopener">GitHub</a>
    <button id="theme" type="button" aria-label="Toggle dark mode" title="Toggle dark mode">☾</button>
  </div>
</header>

<main class="wrap">
  <section class="hero">
    <div>
      <div class="eyebrow">Rust Workspace Rustdoc · Private Items Included</div>
      <h1>Blowfish Compiler &amp; Runtime Internals</h1>
      <p class="lead">Generated directly from <code>//!</code> and <code>///</code> doc comments across all Rust workspace crates via <code>cargo doc --workspace --no-deps --document-private-items</code>. Includes full type signatures, private internals (<code>🔒</code>), cross-linked source code, and instant symbol search.</p>
      <div class="stats">
        <span class="stat-pill">{len(crates)} workspace crates</span>
        <span class="stat-pill">{total_mods} documented submodules</span>
        <span class="stat-pill">{total_rs} Rust source files</span>
      </div>
    </div>
    <img class="hero-mascot" src="fish.svg" alt="Blowfish mascot">
  </section>

  <section>
    <div class="section-head">
      <h2>Compiler Pipeline</h2>
      <p>Click any stage to jump straight into its crate documentation.</p>
    </div>
    <div class="pipeline">{"".join(stage_cards)}</div>
  </section>

  {"".join(group_sections)}

  <footer>
    <span>Built from Rust workspace comments with <code>python scripts/build_internals.py</code>.</span>
    <span><a href="../index.html">← Back to Blowfish Language Manual</a></span>
  </footer>
</main>

<script>
(function () {{
  var btn = document.getElementById('theme');
  function applyTheme(dark) {{
    document.documentElement.classList.toggle('dark', dark);
    btn.textContent = dark ? '☀' : '☾';
    btn.setAttribute('aria-pressed', String(dark));
  }}
  var saved = null;
  try {{ saved = localStorage.getItem('blowfish-theme'); }} catch (e) {{}}
  applyTheme(saved ? saved === 'dark' : matchMedia('(prefers-color-scheme: dark)').matches);
  btn.onclick = function () {{
    var dark = !document.documentElement.classList.contains('dark');
    applyTheme(dark);
    try {{ localStorage.setItem('blowfish-theme', dark ? 'dark' : 'light'); }} catch (e) {{}}
  }};

  var input = document.getElementById('search-input');
  var kbd = document.querySelector('.search-form kbd');
  if (kbd && /Mac/.test(navigator.platform)) kbd.textContent = '⌘ K';
  document.addEventListener('keydown', function (event) {{
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'k') {{
      event.preventDefault();
      input.focus();
      input.select();
    }} else if (event.key === '/' && document.activeElement !== input && !event.ctrlKey && !event.metaKey) {{
      event.preventDefault();
      input.focus();
    }}
  }});
}})();
</script>
</body>
</html>
"""


class LandingLinkChecker(HTMLParser):
    """Collect all ``href`` and ``src`` attributes from ``index.html``."""

    def __init__(self) -> None:
        super().__init__()
        self.links: list[str] = []

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        for key, value in attrs:
            if key in ("href", "src") and value:
                self.links.append(value)


def validate_site(stage: Path, crates: dict[str, dict]) -> None:
    """Verify generated crate pages, landing links, chrome injection, and hygiene."""
    if (stage / ".lock").exists():
        raise RuntimeError("Staging output unexpectedly contains rustdoc .lock file")

    for pkg, info in crates.items():
        doc_dir = info["doc_dir"]
        crate_index = stage / doc_dir / "index.html"
        crate_all = stage / doc_dir / "all.html"
        if not crate_index.is_file():
            raise RuntimeError(f"Missing generated crate page for {pkg}: {crate_index}")
        if not crate_all.is_file():
            raise RuntimeError(f"Missing generated all-items page for {pkg}: {crate_all}")

    index_html = (stage / "index.html").read_text(encoding="utf-8")
    checker = LandingLinkChecker()
    checker.feed(index_html)
    for raw_link in checker.links:
        if raw_link.startswith(("http://", "https://", "#")):
            continue
        target = unquote(raw_link).split("#", 1)[0].split("?", 1)[0]
        if target.startswith("../"):
            # Cross-link to the sibling Language Manual under docs/.
            continue
        resolved = (stage / target).resolve()
        if not resolved.is_relative_to(stage.resolve()) or not resolved.is_file():
            raise RuntimeError(f"Broken landing page link: {raw_link}")

    # Verify custom navigation bar was injected into rustdoc crate & source pages.
    for sample in ("bf_hir/index.html", "bf/index.html", "src/bf_hir/lib.rs.html"):
        text = (stage / sample).read_text(encoding="utf-8")
        if "bf-internals-bar" not in text:
            raise RuntimeError(f"Custom navigation bar missing in {sample}")
        if 'name="rustdoc-vars"' not in text:
            raise RuntimeError(f"Expected rustdoc-vars meta tag missing in {sample}")


def run_cargo_doc(version: str, target_dir: Path, header_file: Path, after_file: Path) -> Path:
    """Invoke ``cargo doc`` across all workspace crates with private items and custom chrome."""
    doc_dir = target_dir / "doc"
    if doc_dir.exists():
        shutil.rmtree(doc_dir)

    header_file.write_text(RUSTDOC_HEAD_HTML, encoding="utf-8", newline="\n")
    after_file.write_text(
        RUSTDOC_AFTER_CONTENT_TEMPLATE.replace("__VERSION__", escape(version)),
        encoding="utf-8",
        newline="\n",
    )

    env = build_cargo_env()
    # Use CARGO_ENCODED_RUSTDOCFLAGS (`\x1f`-delimited) so temp paths containing spaces never break.
    flags: list[str] = []
    if env.get("CARGO_ENCODED_RUSTDOCFLAGS"):
        flags.extend(env["CARGO_ENCODED_RUSTDOCFLAGS"].split("\x1f"))
    elif env.get("RUSTDOCFLAGS"):
        flags.extend(env.pop("RUSTDOCFLAGS").split())
    else:
        env.pop("RUSTDOCFLAGS", None)
    flags.extend(
        [
            "-A",
            "rustdoc::private_intra_doc_links",
            "--html-in-header",
            str(header_file),
            "--html-after-content",
            str(after_file),
        ]
    )
    env["CARGO_ENCODED_RUSTDOCFLAGS"] = "\x1f".join(flags)

    cmd = [
        "cargo",
        "doc",
        "--workspace",
        "--no-deps",
        "--document-private-items",
        "--target-dir",
        str(target_dir),
    ]
    print("Running:", " ".join(cmd), flush=True)
    subprocess.run(cmd, cwd=ROOT, env=env, check=True)
    return doc_dir


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--out",
        type=Path,
        default=DEFAULT_OUT,
        help="Destination directory for the generated HTML site (default: docs/internals)",
    )
    parser.add_argument(
        "--target-dir",
        type=Path,
        default=ROOT / "target",
        help="Cargo target directory used for rustdoc compilation cache (default: target)",
    )
    parser.add_argument(
        "--skip-cargo",
        action="store_true",
        help="Skip running cargo doc and stage directly from an existing <target-dir>/doc",
    )
    args = parser.parse_args()

    out_dir = args.out.resolve()
    target_dir = args.target_dir.resolve()
    version, crates = load_workspace_crates()

    out_dir.parent.mkdir(parents=True, exist_ok=True)
    stage = out_dir.parent / f".{out_dir.name}.staging-{os.getpid()}"
    backup = out_dir.parent / f".{out_dir.name}.backup-{os.getpid()}"
    if stage.exists():
        shutil.rmtree(stage)
    if backup.exists():
        shutil.rmtree(backup)

    try:
        with TemporaryDirectory(prefix="bf-internals-chrome-") as tmp:
            tmp_path = Path(tmp)
            if args.skip_cargo:
                doc_src = target_dir / "doc"
                if not doc_src.is_dir():
                    raise SystemExit(f"error: --skip-cargo set, but {doc_src} does not exist")
            else:
                doc_src = run_cargo_doc(
                    version=version,
                    target_dir=target_dir,
                    header_file=tmp_path / "head.html",
                    after_file=tmp_path / "after.html",
                )

        # Stage on the same filesystem volume so swapping into `out_dir` is a fast rename.
        shutil.copytree(
            doc_src,
            stage,
            ignore=shutil.ignore_patterns(".lock"),
        )
        shutil.copyfile(FISH_SVG, stage / "fish.svg")
        (stage / "internals.css").write_text(INTERNALS_CSS, encoding="utf-8", newline="\n")
        (stage / "index.html").write_text(
            render_landing_page(version, crates, stage),
            encoding="utf-8",
            newline="\n",
        )
        (stage / ".nojekyll").touch()

        validate_site(stage, crates)

        if out_dir.exists():
            try:
                out_dir.rename(backup)
            except PermissionError:
                # Windows file watchers / IDEs can block renaming an existing directory.
                # Fall back to syncing staged files in place and pruning removed entries.
                staged_rel = {p.relative_to(stage) for p in stage.rglob("*")}
                for existing in sorted(out_dir.rglob("*"), key=lambda p: len(p.parts), reverse=True):
                    if existing.relative_to(out_dir) not in staged_rel:
                        if existing.is_dir():
                            shutil.rmtree(existing)
                        else:
                            existing.unlink()
                shutil.copytree(stage, out_dir, dirs_exist_ok=True)
            else:
                try:
                    stage.rename(out_dir)
                except Exception:
                    if backup.exists() and not out_dir.exists():
                        backup.rename(out_dir)
                    raise
                if backup.exists():
                    shutil.rmtree(backup)
        else:
            stage.rename(out_dir)
    finally:
        if stage.exists():
            shutil.rmtree(stage)

    file_count = sum(1 for p in out_dir.rglob("*") if p.is_file())
    total_mb = sum(p.stat().st_size for p in out_dir.rglob("*") if p.is_file()) / (1024 * 1024)
    print(
        f"Built Blowfish Internals v{version} at {out_dir} "
        f"({len(crates)} crates, {file_count} files, {total_mb:.2f} MiB)."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
