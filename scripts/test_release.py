"""End-to-end smoke test for an extracted Cargo-free BF release archive.

Exercises a standalone BF distribution with external tools stripped from ``PATH``
and isolated cache/Cargo/Rustup directories to verify the package is genuinely
self-contained. For each release directory passed on the command line, this
script validates:

- Runtime archive layout (no Cargo manifests, Rust sources, or vendored crates,
  and presence of the prebuilt staticlib runtime).
- Byte-for-byte parity (and POSIX executable bits) of ``bf-analyzer`` inside
  the bundled ``.vsix`` extension package.
- ``bf-analyzer`` JSON-lines request/response handling, including UTF-8
  diagnostics for type errors.
- JIT (``bf run``), debug build, and release build execution of sample programs.
- Cargo-free ``--staticlib`` C ABI export (plus host linking and execution via
  ``rustc`` when the host architecture matches).
- Cargo-free ``extern "C"`` static library linking and execution (when host
  ``clang`` and ``llvm-ar`` are available).
- Leak-checked test runner output (``bf test --check-leaks --json``).

Usage:
    python scripts/test_release.py <release_dir> [<release_dir> ...]
"""
from contextlib import contextmanager
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import zipfile


@contextmanager
def isolated_directory():
    """Yield a temporary workspace path containing whitespace for isolation testing.

    The prefix intentionally includes a space (``"BF isolated "``) so every
    invocation against the workspace also exercises path quoting. On Windows,
    cleanup retries briefly on ``PermissionError`` because executable image
    locks can linger after a child process exits.

    Yields:
        Path: Temporary directory path created for the test run.

    Raises:
        PermissionError: Immediately on non-Windows platforms, or on Windows
            if cleanup still fails after 21 attempts (5 seconds of retries).
    """
    directory = tempfile.TemporaryDirectory(prefix="BF isolated ")
    try:
        yield Path(directory.name)
    finally:
        # Windows x64 emulation on ARM64 can release image locks after exit.
        for attempt in range(21):
            try:
                directory.cleanup()
                break
            except PermissionError:
                if os.name != "nt" or attempt == 20:
                    raise
                time.sleep(0.25)


def check(folder):
    """Validate an extracted BF distribution directory end to end.

    Checks standalone archive invariants and the embedded VS Code extension
    payload, then executes ``bf`` and ``bf-analyzer`` inside an
    :func:`isolated_directory` with ``PATH=""``, ``CARGO_NET_OFFLINE="true"``,
    and redirected ``BF_CACHE_DIR``, ``CARGO_HOME``, and ``RUSTUP_HOME``.
    Host-side ``rustc``, ``clang``, and ``llvm-ar`` interoperability checks run
    outside the empty-``PATH`` sandbox when those tools are installed.

    Args:
        folder: ``Path`` to the extracted BF release directory containing
            ``bf``, ``bf-analyzer``, ``runtime/``, ``hello.bf``, and a ``.vsix``
            package.

    Raises:
        AssertionError: If any archive layout invariant, analyzer reply,
            program output, C ABI link/run check, or leak-checked test report
            fails.
        StopIteration: If no ``.vsix`` archive exists in ``folder``.
        subprocess.CalledProcessError: If an invoked BF or host toolchain
            command exits non-zero.
        subprocess.TimeoutExpired: If a sandboxed BF command exceeds 120 seconds.
    """
    suffix = ".exe" if os.name == "nt" else ""
    bf = folder / ("bf" + suffix)
    worker = folder / ("bf-analyzer" + suffix)
    runtime = folder / "runtime"

    # Confirm the standalone archive ships no Cargo manifests, Rust sources, or vendored crates.
    assert not (runtime / "Cargo.toml").exists(), "unexpected Cargo.toml in Cargo-free release"
    assert not (runtime / "Cargo.lock").exists(), "unexpected Cargo.lock in Cargo-free release"
    assert not (runtime / "vendor").exists(), "unexpected vendor/ in Cargo-free release"
    assert not (runtime / "crates").exists(), "unexpected crates/ in Cargo-free release"
    staticlib_rt = runtime / ("bf_staticlib.lib" if os.name == "nt" else "libbf_staticlib.a")
    assert staticlib_rt.is_file(), f"missing {staticlib_rt}"

    # Verify the .vsix embeds the exact worker binary and preserves POSIX execute bits (upper 16-bit mode).
    with zipfile.ZipFile(next(folder.glob("*.vsix"))) as vsix:
        embedded = "extension/dist/" + worker.name
        assert vsix.read(embedded) == worker.read_bytes()
        if not suffix:
            assert vsix.getinfo(embedded).external_attr >> 16 & 0o111

    with isolated_directory() as work:
        # Prevent success via a machine-wide compiler, cached objects or user Cargo home.
        env = dict(os.environ, PATH="", BF_CACHE_DIR=str(work / "cache"),
                   CARGO_HOME=str(work / "cargo"), RUSTUP_HOME=str(work / "rustup"),
                   CARGO_NET_OFFLINE="true")

        def run(*cmd, stdin=None):
            """Run a command inside the isolated, empty-``PATH`` workspace.

            Args:
                *cmd: Executable and arguments to invoke.
                stdin: Optional raw bytes written to the subprocess stdin.

            Returns:
                bytes: Captured standard output from the command.

            Raises:
                subprocess.CalledProcessError: If the command exits non-zero.
                subprocess.TimeoutExpired: If execution exceeds 120 seconds.
            """
            return subprocess.check_output(cmd, cwd=work, input=stdin, env=env, timeout=120)

        print(folder, run(bf, "--version").decode().strip(), flush=True)
        # Round-trip 50 alternating valid/invalid requests; the emoji probes UTF-8 diagnostic handling.
        good = (folder / "hello.bf").read_text(encoding="utf-8")
        bad = 'fn f() { let x: Int = "🐟" }'
        requests = "".join(json.dumps([{"name": "main", "text": text, "imports": {}}]) + "\n"
                           for text in (good, bad)) * 25
        replies = [json.loads(line) for line in run(worker, stdin=requests.encode()).splitlines()]
        assert len(replies) == 50
        assert all(not r["diagnostics"] and r["types"] for r in replies[::2])
        assert all(r["diagnostics"][0]["code"] == "E_TYPE_MISMATCH" for r in replies[1::2])

        root = Path(__file__).resolve().parents[1]
        examples = root / "docs/examples"
        for src, expected in [
            (folder / "hello.bf", 'Oslo reports 7 degrees\n{"city":"Oslo","degrees":7,"note":null}'),
            (examples / "concurrency/worker.bf", "42"),
            (examples / "collections/maps.bf", "Oslo: 2\nRiga: 2\nLima: 1\nremoved Lima=1 remaining=2"),
        ]:
            shutil.copy(src, work)
            output = run(bf, "run", src.name)
            assert output.decode().strip().splitlines() == expected.splitlines()
            for flags in ([], ["--release"]):
                # Windows can keep a just-exited executable mapped briefly; use distinct debug/release paths.
                profile = "release" if flags else "debug"
                exe = work / f"{src.stem}-{profile}{suffix}"
                run(bf, "build", src.name, *flags, "-o", exe)
                assert run(exe) == output
            print(src.name, "passed JIT, debug and release", flush=True)

        # Cargo-free `--staticlib` C ABI export test with empty PATH and isolated CARGO_HOME!
        exports_src = root / "tests/sprint9/exports.bf"
        shutil.copy(exports_src, work / "exports.bf")
        lib_name = "geometry.lib" if os.name == "nt" else "libgeometry.a"
        out_lib = work / lib_name
        run(bf, "build", "exports.bf", "--staticlib", "-o", out_lib)
        assert out_lib.is_file() and out_lib.stat().st_size > 1024
        print("exports.bf --staticlib passed Cargo-free", flush=True)

        # Verify the exported staticlib links and executes against a real host if rustc matches target arch.
        host_triple = (
            next(s[6:] for s in subprocess.check_output(["rustc", "-vV"], text=True).splitlines() if s.startswith("host: "))
            if shutil.which("rustc") else ""
        )
        # Match release folder naming conventions against rustc's host triple; unnamed folders assume native.
        same_arch = (
            ("arm64" in folder.name and host_triple.startswith("aarch64"))
            or ("x64" in folder.name and host_triple.startswith("x86_64"))
            or ("arm64" not in folder.name and "x64" not in folder.name)
        )
        if host_triple and same_arch:
            host_exe = work / ("host_cabi" + suffix)
            subprocess.check_call(
                ["rustc", "--edition", "2024", str(root / "tests/sprint9/host.rs"),
                 "-L", f"native={work}", "-o", str(host_exe)],
                cwd=work,
            )
            assert subprocess.check_output([str(host_exe)], cwd=work).decode().strip() == "host passed"
            print("exports.bf --staticlib linked & executed against host.rs", flush=True)

        # Cargo-free `extern "C"` import test (precompiled C provider, linked & run with empty PATH)!
        if shutil.which("clang") and shutil.which("llvm-ar"):
            c_app = work / "c-reader"
            (c_app / "src").mkdir(parents=True)
            (c_app / "ffi").mkdir(parents=True)
            (c_app / "provider.c").write_text(
                "typedef struct { double x, y; } Point;\n"
                "double read_x(const Point *p) { return p->x; }\n"
                "void translate(Point *p, double dx, double dy) { p->x += dx; p->y += dy; }\n"
                "Point midpoint(Point a, Point b) { Point r = {(a.x+b.x)/2.0, (a.y+b.y)/2.0}; return r; }\n",
                encoding="utf-8",
            )
            obj = c_app / ("provider.obj" if os.name == "nt" else "provider.o")
            prov_lib = c_app / "ffi" / ("provider.lib" if os.name == "nt" else "libprovider.a")
            clang_cmd = ["clang", "-c", str(c_app / "provider.c"), "-o", str(obj)]
            # Explicitly select the MSVC target triple on Windows to match the packaged runtime ABI.
            if os.name == "nt":
                if "win32-arm64" in folder.name:
                    clang_cmd.insert(1, "--target=aarch64-pc-windows-msvc")
                elif "win32-x64" in folder.name:
                    clang_cmd.insert(1, "--target=x86_64-pc-windows-msvc")
            subprocess.check_call(clang_cmd, cwd=c_app)
            subprocess.check_call(["llvm-ar", "rcs", str(prov_lib), str(obj)], cwd=c_app)
            (c_app / "src/main.bf").write_text(
                'use std::io\n'
                'repr(C) type Point = { x: f64, y: f64 }\n'
                'extern "C" {\n'
                '    effect fn read_x(ref p: Point) -> f64\n'
                '    effect fn translate(mut p: Point, dx: f64, dy: f64)\n'
                '    effect fn midpoint(a: Point, b: Point) -> Point\n'
                '}\n'
                'effect fn main() {\n'
                '    let mut p = Point { x: 1.0, y: 2.0 }\n'
                '    let old = p\n'
                '    translate(mut p, 4.0, 2.0)\n'
                '    io.println(read_x(p))\n'
                '    io.println(midpoint(old, p).x)\n'
                '}\n',
                encoding="utf-8",
            )
            (c_app / "bundle.json").write_text(json.dumps({
                "schema_version": 1,
                "kind": "app",
                "name": "test/c-reader",
                "version": "0.1.0",
                "main": "src/main.bf",
                "ffi": {"c_libs": [f"ffi/{prov_lib.name}"]},
            }), encoding="utf-8")
            run(bf, "lock", c_app)
            c_exe = work / ("c_reader" + suffix)
            run(bf, "build", c_app, "--locked", "-o", c_exe)
            assert run(c_exe).decode().strip().splitlines() == ["5", "3"]
            # Direct JIT execution of linked C static libraries is only verified on Windows and macOS here.
            if os.name == "nt" or sys.platform == "darwin":
                assert run(bf, "run", c_app, "--locked").decode().strip().splitlines() == ["5", "3"]
            print("extern \"C\" Cargo-free build & run passed", flush=True)

        # Confirm the packaged test runner executes cleanly with leak checking enabled.
        cases = root / "tests/sprint2/bytes_array_test.bf"
        report = json.loads(run(bf, "test", cases, "--check-leaks", "--json"))
        assert report["failed"] == 0 and report["total"] >= 3


if __name__ == "__main__":
    for directory in sys.argv[1:]:
        check(Path(directory).resolve())
