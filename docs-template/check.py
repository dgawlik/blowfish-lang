"""Extract and verify executable examples from the Blowfish manual.

Parses every Markdown page under ``docs-template/`` for fenced code blocks,
associating each ``text output`` fence with the immediately preceding example
file, and runs all examples inside a disposable temporary workspace using the
release ``bf`` compiler binary. Verification covers three suites:

- :func:`standalone`: single-file ``.bf`` scripts, ``*_test.bf`` suites with
  leak checks, ``--strip-docs`` metadata stripping, IR dumps, native release
  builds, and repeated concurrency runs.
- :func:`packages`: path-based and sparse ``.bfz`` registry bundles, lockfile
  resolution, leak-checked bundle tests, and ``bf audit`` capability baseline
  and drift checks.
- :func:`interop`: Cargo-managed Rust bridges (``extern "rust"``), C/Rust hosts
  linking a Blowfish ``--staticlib``, and Blowfish consumers importing a C
  static library provider (``extern "C"``).

Note:
    Functions in this script read the module-level ``work``, ``files``, and
    ``outputs`` globals initialized under ``if __name__ == "__main__"``.
"""
import json
import os
from pathlib import Path
import subprocess
import tempfile

from markdown_it import MarkdownIt

# Directory containing the Markdown manual pages checked by this script.
SOURCE = Path(__file__).resolve().parent
WINDOWS = os.name == "nt"
EXT = ".exe" if WINDOWS else ""
# Pre-built release binary exercised against all manual examples.
BF = SOURCE.parent / "target" / "release" / ("bf" + EXT)


def run(*args, expected=0):
    """Execute a subprocess in the temporary workspace and validate its exit code.

    Args:
        *args: Command executable and argument sequence passed directly to
            :func:`subprocess.run` without a shell.
        expected: Expected process return code.

    Returns:
        Captured UTF-8 standard output when ``expected == 0``, or standard
        error when a non-zero exit code is expected (for example, structured
        diagnostics emitted by ``bf audit --check`` on capability drift).

    Raises:
        RuntimeError: If the subprocess exits with a code other than ``expected``.
        subprocess.TimeoutExpired: If the command exceeds the 180-second timeout.
    """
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
    # Commands intentionally expected to fail (e.g., audit drift) emit payloads on stderr.
    return proc.stdout if not expected else proc.stderr


def equal(actual, expected):
    """Assert exact equality between actual and expected command outputs.

    Args:
        actual: Output produced by executing a manual example.
        expected: Ground-truth output extracted from the manual or test harness.

    Raises:
        AssertionError: If ``actual`` does not equal ``expected``.
    """
    if actual != expected:
        raise AssertionError(f"Expected {expected!r}, got {actual!r}")


def examples():
    """Parse all Markdown pages under ``SOURCE`` into example files and expected outputs.

    Inspects CommonMark fenced code blocks (with HTML enabled). Fences whose
    language is ``blowfish``, ``c``, ``rust``, or ``json`` must declare a safe
    relative filename in the fence info string; ``json`` fences are validated
    immediately with :func:`json.loads`. Each ``text output`` fence attaches its
    content to the immediately preceding file fence on the same page.

    Returns:
        A tuple ``(files, outputs)`` where:
            - ``files`` maps ``(page_stem, relative_filename)`` to source text.
            - ``outputs`` maps ``(page_stem, relative_filename)`` to expected
              stdout text from a trailing ``text output`` fence.

    Raises:
        ValueError: If a source/JSON fence is missing a filename or specifies an
            absolute or parent-traversing (``..``) path.
        json.JSONDecodeError: If a ``json`` fence contains invalid JSON.
    """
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
                # Reject absolute or traversing paths before materializing files in `work`.
                if not name or Path(name).is_absolute() or ".." in Path(name).parts:
                    raise ValueError(f"Missing or invalid filename in {page}: {token.info!r}")
                if lang == "json":
                    json.loads(token.content)
                previous = (page.stem, name)
                files[previous] = token.content
    return files, outputs


def write(name, text):
    """Write ``text`` to a relative path inside the active ``work`` directory.

    Creates any missing parent directories automatically.

    Args:
        name: Relative destination path under ``work``.
        text: UTF-8 file contents to write.
    """
    dest = work / name
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.write_text(text, encoding="utf-8")


def install(page):
    """Materialize all example files belonging to a manual chapter into ``work``.

    Skips fences named ``excerpt``, which hold partial JSON assertions rather
    than standalone files meant to exist on disk.

    Args:
        page: Markdown filename stem identifying the target manual chapter.
    """
    for (chapter, name), text in files.items():
        if chapter == page and name != "excerpt":
            write(name, text)


def standalone():
    """Verify standalone Blowfish scripts, unit tests, IR dumps, and concurrency runs.

    Copies the shared ``tests/stdlib/framed.bf`` helper into ``work`` first,
    then runs every top-level ``.bf`` file outside the ``c-abi`` chapter:

    - ``*_test.bf`` files execute via ``bf test --check-leaks --json`` and must
      report at least one test with zero failures.
    - All other scripts must have a matching ``text output`` fence and produce
      identical stdout via ``bf run``.

    Also verifies ``metadata_query.bf --strip-docs``, ``hir``/``perceus``/``clif``
    IR dumps for ``sum.bf``, native release builds for ``index/hello.bf`` and
    ``performance/sum.bf``, and 10 repeated executions of ``worker.bf`` and
    ``request.bf`` to surface intermittent concurrency bugs.

    Raises:
        AssertionError: If a test file fails or runs zero tests, if an expected
            output block is missing, or if any output differs from the manual.
        RuntimeError: If any ``bf`` invocation or compiled binary exits unexpectedly.
    """
    # Provide the external stdlib codec example imported by manual chapters.
    write("framed.bf", (SOURCE.parent / "tests/stdlib/framed.bf").read_text(encoding="utf-8"))
    checked = 0
    for (page, name), text in files.items():
        # Nested paths belong to multi-file bundles; `c-abi` requires staticlib linking.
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
    # Ensure `--strip-docs` removes module, function, alias, and field doc metadata.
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
    # Repeat concurrent examples to catch nondeterministic scheduling or leak issues.
    for _ in range(10):
        for name in ("worker.bf", "request.bf"):
            equal(run(BF, "run", name), outputs["concurrency", name])
    print(f"Verified {checked} standalone Blowfish files, leak checks, --strip-docs, IR dumps, and worker stress runs.")


def packages():
    """Verify multi-file bundles, sparse registry packing, and capability auditing.

    First installs the ``modules`` chapter (excluding ``registry-console/``) to
    test path-based dependency resolution, leak-checked tests, and release
    compilation for ``console``. Next, packs ``catalog`` into a local sparse
    registry archive (``index/catalog-1.0.0.bfz``) with its SHA-256 digest,
    replaces ``console/bundle.json`` with ``registry-console/bundle.json``, and
    re-verifies locking, testing, and execution. Finally, records a ``bf audit``
    baseline matching the ``testing/excerpt`` JSON snippet and confirms that
    introducing ``audit-drift/src/main.bf`` triggers exit code ``1`` with
    ``"fs"`` reported under ``direct_effects.after``.

    Raises:
        AssertionError: If outputs, audit baseline fields, or drift diffs do not
            match expectations.
        RuntimeError: If any ``bf`` subcommand exits with an unexpected status.
    """
    # Hold back `registry-console/` until after the path-dependency checks pass.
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
    # Expect exit code 1 because the edited entrypoint adds a new `fs` capability.
    diff = json.loads(run(BF, "audit", "console", "--locked", "--check", "approved.json", expected=1))
    if "fs" not in diff[report["root"]]["direct_effects"]["after"]:
        raise AssertionError(diff)
    print("Verified path & sparse packages, tests, audit baseline, and capability drift.")


def interop():
    """Verify Rust bridge and direct C ABI interoperability examples.

    Exercises three cross-language directions:

    1. ``rust`` chapter: locks, audits, runs, and release-builds the
       ``greeting`` bundle using ``extern "rust"``.
    2. ``c-abi`` export: compiles ``geometry.bf`` to a static library, then
       links and runs both the Rust host (``host.rs``) and C host (``host.c``).
       On Windows, the C host build runs only when a Visual Studio Community
       ``vcvarsall.bat`` environment script is discovered.
    3. ``c-abi`` import: compiles ``provider.c`` with ``clang``, archives it
       with ``llvm-ar``, and builds/runs the ``reader`` bundle against it.

    Raises:
        AssertionError: If any host or provider executable prints unexpected output.
        RuntimeError: If any compiler, archiver, linker, or ``bf`` command fails.
    """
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
            # Initialize the MSVC toolchain and link Win32 system libs required by the static runtime.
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
        # Rewrite the manual's Windows library name to the POSIX archive convention.
        write("reader/bundle.json", files["c-abi", "reader/bundle.json"].replace("provider.lib", "libprovider.a"))
    (work / "reader/ffi").mkdir()
    run("llvm-ar", "rcs", lib, "provider.obj")
    run(BF, "lock", "reader")
    run(BF, "build", "reader", "--locked", "-o", "reader" + EXT)
    equal(run(work / ("reader" + EXT)), "true\n")
    print("Verified Rust bridge, C host, Rust host, and C provider.")


if __name__ == "__main__":
    files, outputs = examples()
    # Include a space in the temp directory name to exercise path quoting across tools.
    with tempfile.TemporaryDirectory(prefix="blowfish manual ") as temp:
        work = Path(temp)
        standalone()
        packages()
        interop()
    print(sum(name.endswith(".bf") for _, name in files), "Blowfish files checked total.")
