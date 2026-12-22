"""Cross-check wide reflected records in the JIT and a native release executable.

Generates a Blowfish program defining a 512-field string record (`Row`), then
exercises JSON round-tripping (`json.try_encode` / `json.decode`), structural
equality (`testing.assert_eq`), and compile-time-expanded field folding
(`meta.fold_fields`) across 16 loop iterations. Both the JIT runner (`bf run`)
and a release-mode native binary (`bf build --release`, executed five times)
must emit the exact expected compact JSON on every iteration.

Usage:
    python scripts/test_reflection.py path/to/bf

This script is intentionally kept separate from the quick Rust test suite
(which tests a smaller 128-field record in `stdlib_harness.rs`) because
compiling and optimizing hundreds of unrolled reflection calls is expensive.
"""
import json
from pathlib import Path
import subprocess
import sys
import tempfile


# Number of `Str` fields in the generated `Row` record, matching the 512-field
# wide-record arity budget verified in the Rust test suite.
WIDTH = 512

# Template Blowfish program with literal `FIELDS`, `VALUES`, and `WIDTH`
# placeholders replaced at runtime before compilation and execution.
# Each iteration constructs a fresh record with interpolated string values,
# verifies JSON encode/decode fidelity and field-fold count, and prints the
# encoded JSON line for exact comparison against Python's `json.dumps`.
PROGRAM = r'''use std::{io, meta, testing, json}

alias Row = { FIELDS }

fn count[T](n: Int, key: Str, index: usize, value: T) -> Int { n + 1 }

effect fn main() {
    for j in 0..16 {
        let row: Row = { VALUES }
        let text = json.try_encode(row)?
        let copy = json.decode[Row](text)?
        testing.assert_eq(copy, row)?
        testing.assert_eq(meta.fold_fields[Int](copy, 0, count), WIDTH)?
        io.println(text)
    }
    #Ok(())
}
'''


def main():
    """Generate, run, and validate the wide-record reflection benchmark program.

    Reads the path to the Blowfish CLI executable (`bf`) from `sys.argv[1]`,
    synthesizes a temporary `.bf` source file containing a `WIDTH`-field record,
    verifies its output under `bf run --strip-docs`, compiles a release native
    binary with `bf build --release --strip-docs`, and executes that binary five
    times to confirm consistent output.

    Side Effects:
        - Creates and cleans up a temporary directory prefixed with
          ``bf-reflection-``.
        - Spawns subprocesses invoking the `bf` CLI and the compiled executable.
        - Prints a success summary line to stdout when all checks pass.

    Raises:
        IndexError: If the path to the `bf` executable is not passed as
            `sys.argv[1]`.
        AssertionError: If any JIT or native run produces JSON lines that do not
            match the expected output exactly.
        subprocess.CalledProcessError: If `bf run`, `bf build`, or execution of
            the compiled binary exits with a non-zero status.
        subprocess.TimeoutExpired: If any command run exceeds 180 seconds or the
            release build exceeds 600 seconds.
    """
    bf = Path(sys.argv[1]).resolve()
    names = [f"f{i:03}" for i in range(WIDTH)]
    fields = ", ".join(f"{key}: Str" for key in names)
    # Double braces (`{{j}}`) escape Python f-string interpolation so the
    # generated Blowfish source retains `{j}` for its loop variable.
    values = ", ".join(f'{key}: "v{i}-{{j}}"' for i, key in enumerate(names))
    # Use compact separators without spaces to match `json.try_encode` output.
    expected = [
        json.dumps({key: f"v{i}-{j}" for i, key in enumerate(names)}, separators=(",", ":"))
        for j in range(16)
    ]

    def check(*cmd):
        """Run a command and assert its stdout lines match the expected JSON.

        Args:
            *cmd: Command and arguments passed directly to
                `subprocess.check_output`.

        Raises:
            AssertionError: If the command's stdout lines differ from
                `expected`.
            subprocess.CalledProcessError: If the command exits non-zero.
            subprocess.TimeoutExpired: If the command runs longer than 180s.
        """
        actual = subprocess.check_output(cmd, text=True, timeout=180).splitlines()
        if actual != expected:
            raise AssertionError(f"Incorrect JSON from {cmd[0]}")

    with tempfile.TemporaryDirectory(prefix="bf-reflection-") as directory:
        src = Path(directory) / "wide.bf"
        exe = src.with_suffix(".exe" if sys.platform == "win32" else "")
        src.write_text(
            PROGRAM.replace("FIELDS", fields).replace("VALUES", values).replace("WIDTH", str(WIDTH)),
            encoding="utf-8",
        )
        # Validate JIT execution first using `--strip-docs` to mirror the Rust
        # stdlib harness configuration for wide-record reflection.
        check(bf, "run", src, "--strip-docs")
        # Release compilation allows a much longer timeout (600s) than runs
        # (180s) because optimizing hundreds of unrolled calls is expensive.
        subprocess.run(
            [bf, "build", src, "--release", "--strip-docs", "-o", exe],
            check=True, timeout=600,
        )
        # Repeat native execution to help catch nondeterministic runtime or
        # memory issues in the optimized wide-record binary.
        for _ in range(5):
            check(exe)
    print(f"JIT and five native runs matched all {WIDTH} fields on every iteration")


if __name__ == "__main__":
    main()
