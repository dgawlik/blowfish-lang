"""Run every manual example in a disposable workspace and verify outputs."""
import json
import os
from pathlib import Path
import subprocess
import tempfile

from markdown_it import MarkdownIt

SOURCE = Path(__file__).resolve().parent
WINDOWS = os.name == "nt"
EXT = ".exe" if WINDOWS else ""
BF = SOURCE.parent / "target" / "release" / ("bf" + EXT)


def run(*args, expected=0):
    proc = subprocess.run(
        args,
        cwd=work,
        capture_output=True,
        timeout=180,
        encoding="utf-8",
        errors="replace",
    )
    if proc.returncode != expected:
        raise RuntimeError(f"{args} returned {proc.returncode}\n{proc.stdout}{proc.stderr}")
    return proc.stdout if not expected else proc.stderr


def equal(actual, expected):
    if actual != expected:
        raise AssertionError(f"Expected {expected!r}, got {actual!r}")


def examples():
    # Parse all Markdown fences. A `text output` fence binds to the immediately preceding file.
    files, outputs = {}, {}
    md = MarkdownIt("commonmark", {"html": True})
    for page in sorted(SOURCE.glob("*.md")):
        previous = None
        for token in md.parse(page.read_text(encoding="utf-8")):
            if token.type != "fence":
                continue
            lang, _, name = token.info.partition(" ")
            if lang == "text" and name == "output":
                outputs[previous] = token.content
            elif lang in {"blowfish", "c", "rust", "json"}:
                if not name or Path(name).is_absolute() or ".." in Path(name).parts:
                    raise ValueError(f"Missing or invalid filename in {page}: {token.info!r}")
                if lang == "json":
                    json.loads(token.content)
                previous = (page.stem, name)
                files[previous] = token.content
    return files, outputs


def write(name, text):
    dest = work / name
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.write_text(text, encoding="utf-8")


def install(page):
    for (chapter, name), text in files.items():
        if chapter == page and name != "excerpt":
            write(name, text)


def standalone():
    write("framed.bf", (SOURCE.parent / "tests/stdlib/framed.bf").read_text(encoding="utf-8"))
    checked = 0
    for (page, name), text in files.items():
        if "/" in name or not name.endswith(".bf") or page == "c-abi":
            continue
        write(name, text)
        checked += 1
        if name.endswith("_test.bf"):
            report = json.loads(run(BF, "test", name, "--check-leaks", "--json"))
            if not report["total"] or report["failed"]:
                raise AssertionError(report)
        else:
            if (page, name) not in outputs:
                raise AssertionError(f"Missing expected output block for {page}/{name}")
            equal(run(BF, "run", name), outputs[page, name])
    equal(
        run(BF, "run", "metadata_query.bf", "--strip-docs"),
        "no module docs\nno function docs\nno alias docs\nno field docs\n",
    )
    for stage, extra in [
        ("hir", []),
        ("perceus", ["--pass", "post-fbip"]),
        ("clif", ["--pass", "post-opt"]),
    ]:
        run(BF, "dump", stage, "sum.bf", "--fn", "sum", *extra)
    for page, name in [("index", "hello"), ("performance", "sum")]:
        run(BF, "build", name + ".bf", "--release", "-o", name + EXT)
        equal(run(work / (name + EXT)), outputs[page, name + ".bf"])
    for _ in range(10):
        for name in ("worker.bf", "request.bf"):
            equal(run(BF, "run", name), outputs["concurrency", name])
    print(f"Verified {checked} standalone Blowfish files, leak checks, --strip-docs, IR dumps, and worker stress runs.")


def packages():
    for (chapter, name), text in files.items():
        if chapter == "modules" and not name.startswith("registry-console/"):
            write(name, text)
    expected = outputs["modules", "console/src/main.bf"]
    run(BF, "lock", "console")
    equal(run(BF, "run", "console", "--locked"), expected)
    run(BF, "test", "console", "--locked", "--check-leaks")
    run(BF, "build", "console", "--locked", "--release", "-o", "station" + EXT)
    equal(run(work / ("station" + EXT)), expected)

    # Sparse registry & `.bfz` archive verification
    run(BF, "lock", "catalog")
    (work / "index").mkdir()
    digest = run(BF, "pack", "catalog", "--locked", "-o", "index/catalog-1.0.0.bfz").strip()
    record = {
        "name": "learn/catalog",
        "versions": {"1.0.0": {"url": "catalog-1.0.0.bfz", "sha256": digest}},
    }
    write("index/learn/catalog.json", json.dumps(record))
    write("console/bundle.json", files["modules", "registry-console/bundle.json"])
    run(BF, "lock", "console")
    run(BF, "test", "console", "--locked")
    equal(run(BF, "run", "console", "--locked"), expected)

    # Audit baseline & capability drift check
    run(BF, "audit", "console", "--locked", "-o", "approved.json")
    report = json.loads((work / "approved.json").read_text(encoding="utf-8"))
    for key, value in json.loads(files["testing", "excerpt"]).items():
        equal(report[key], value)
    run(BF, "audit", "console", "--locked", "--check", "approved.json")
    write("console/src/main.bf", files["testing", "audit-drift/src/main.bf"])
    run(BF, "lock", "console")
    diff = json.loads(run(BF, "audit", "console", "--locked", "--check", "approved.json", expected=1))
    if "fs" not in diff[report["root"]]["direct_effects"]["after"]:
        raise AssertionError(diff)
    print("Verified path & sparse packages, tests, audit baseline, and capability drift.")


def interop():
    install("rust")
    run(BF, "lock", "greeting")
    run(BF, "audit", "greeting", "--locked")
    expected = outputs["rust", "greeting/src/main.bf"]
    equal(run(BF, "run", "greeting", "--locked"), expected)
    run(BF, "build", "greeting", "--locked", "--release", "-o", "greeting" + EXT)
    equal(run(work / ("greeting" + EXT)), expected)

    install("c-abi")
    run(BF, "build", "geometry.bf", "--staticlib", "-o", "geometry.lib" if WINDOWS else "libgeometry.a")
    run("rustc", "--edition", "2024", "host.rs", "-L", "native=.", "-o", "host" + EXT)
    equal(run(work / ("host" + EXT)), "x = 5\n")
    target = next(s[6:] for s in run("rustc", "-vV").splitlines() if s.startswith("host: "))
    if WINDOWS:
        vs = list(Path(r"C:\Program Files\Microsoft Visual Studio").glob("*/Community/VC/Auxiliary/Build/vcvarsall.bat"))
        if vs:
            arch = "arm64" if target.startswith("aarch64") else "x64"
            write(
                "build_c.cmd",
                f'@call "{vs[0]}" {arch} >nul\r\n'
                '@cl /nologo /MD host.c geometry.lib advapi32.lib ws2_32.lib bcrypt.lib userenv.lib ntdll.lib synchronization.lib /Fe:host_c.exe\r\n',
            )
            run("cmd", "/c", "build_c.cmd")
            equal(run(work / "host_c.exe"), "x = 5, mid = 3.5\n")
    else:
        run("cc", "host.c", "libgeometry.a", "-lpthread", "-ldl", "-lm", "-o", "host_c")
        equal(run(work / "host_c"), "x = 5, mid = 3.5\n")
    run("clang", "--target=" + target, "-c", "provider.c", "-o", "provider.obj")
    lib = "reader/ffi/provider.lib" if WINDOWS else "reader/ffi/libprovider.a"
    if not WINDOWS:
        write("reader/bundle.json", files["c-abi", "reader/bundle.json"].replace("provider.lib", "libprovider.a"))
    (work / "reader/ffi").mkdir()
    run("llvm-ar", "rcs", lib, "provider.obj")
    run(BF, "lock", "reader")
    run(BF, "build", "reader", "--locked", "-o", "reader" + EXT)
    equal(run(work / ("reader" + EXT)), "true\n")
    print("Verified Rust bridge, C host, Rust host, and C provider.")


if __name__ == "__main__":
    files, outputs = examples()
    with tempfile.TemporaryDirectory(prefix="blowfish manual ") as temp:
        work = Path(temp)
        standalone()
        packages()
        interop()
    print(sum(name.endswith(".bf") for _, name in files), "Blowfish files checked total.")
