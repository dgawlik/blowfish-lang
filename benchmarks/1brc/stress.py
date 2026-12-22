"""Differential checks for both native 1BRC programs, including worker shutdown.

This script builds the Blowfish and Rust One Billion Row Challenge (1BRC)
release binaries into a temporary directory via :func:`bench.build` and runs
identical test cases against both executables. It validates:

- CLI argument validation and missing-file diagnostics (including exit codes
  and ensuring failed runs write nothing to stdout).
- Empty inputs and randomized multi-byte UTF-8 inputs across serial and
  multi-worker modes against :func:`bench.reference`.
- Cross-chunk boundary error handling, global one-based row offsets when
  multiple malformed rows appear in separate blocks, and clean worker shutdown
  on early parse failure.

Test files intentionally use a filename containing a space (``test data.txt``)
to verify unmangled path forwarding.
"""
import argparse
from pathlib import Path
import random
import subprocess
import tempfile

from bench import build, decimal, reference


def main():
    """Run the differential, boundary, and invalid-input stress suite.

    Parses the optional ``--bf`` compiler override, builds both native 1BRC
    binaries in an isolated temporary directory, executes a deterministic set
    of checks across serial and multi-worker configurations, and prints the
    total number of verified subprocess runs on success.

    Raises:
        AssertionError: If either binary exits with an unexpected code, emits
            unexpected stdout/stderr output, or writes to stdout on failure.
        subprocess.CalledProcessError: If building either binary fails.
        subprocess.TimeoutExpired: If any single invocation exceeds 30 seconds.
    """
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bf", type=Path, help="use an existing bf compiler")
    args = parser.parse_args()
    # Fixed seed keeps randomized inputs and worker counts reproducible.
    rng = random.Random(92187)
    runs = 0

    with tempfile.TemporaryDirectory() as directory:
        binaries = build(Path(directory), "both", args.bf)
        path = Path(directory) / "test data.txt"

        def check(workers, code, expected):
            """Execute both native binaries and assert matching exit status and output.

            Args:
                workers: Optional worker-count argument passed on the CLI;
                    ``None`` omits the argument to exercise serial execution.
                code: Expected process exit code (``0`` checks stdout; nonzero
                    checks stderr and also requires stdout to remain empty).
                expected: Expected single-line output string after stripping
                    trailing CR/LF characters.

            Raises:
                AssertionError: On exit-code mismatch, output mismatch, or
                    unexpected stdout when ``code`` is nonzero.
            """
            nonlocal runs
            for lang, exe in binaries.items():
                command = [exe, path] + ([] if workers is None else [str(workers)])
                result = subprocess.run(command, capture_output=True, timeout=30)
                actual = (result.stdout if code == 0 else result.stderr).decode().rstrip("\r\n")
                if result.returncode != code or actual != expected or (code and result.stdout):
                    raise AssertionError(
                        f"Run {runs}, {lang}, workers={workers}, exit={result.returncode} "
                        f"expected {code}, {expected[:120]!r}, got {actual[:120]!r}"
                    )
                runs += 1

        # Missing-file error, empty input, and CLI worker-range validation (1..=64).
        check(4, 1, "#NotFound")
        path.write_bytes(b"")
        for workers in (None, 1, 64):
            check(workers, 0, "{}")
        for workers in (0, 65, -1, "bad"):
            check(workers, 2, "Expected 1 to 64 workers")

        # Exercise prefix collisions ("A"/"Ab"), UTF-16 surrogate pairs vs UTF-8
        # ordering (U+1F642, U+1D11E), BMP CJK/PUA/combining/variation-selector
        # sequences, a 100-byte UTF-8 name ("é" * 50), and embedded spaces.
        names = ["A", "Ab", "\U0001f642", "\u99c5", "\U0001d11e", "\ue000",
                 "\xe9" * 50, "z", "x y", "\u0301", "\u2600\ufe0f"]
        for i in range(24):
            data = bytearray()
            stats = {}
            for _ in range(rng.randint(1, 6000)):
                name = rng.choice(names)
                value = rng.randint(-999, 999)
                ending = rng.choice(["\r\n", "\n"])
                data.extend((name + ";" + decimal(value) + ending).encode())
                low, total, high, count = stats.get(name, (value, 0, value, 0))
                stats[name] = min(low, value), total + value, max(high, value), count + 1
            # Test both terminated and unterminated final records on alternating iterations.
            if i % 2:
                data = data.rstrip(b"\r\n")
            path.write_bytes(data)
            expected = reference(stats)
            for workers in (None, 1, rng.randint(2, 12), 64):
                check(workers, 0, expected)

        # Place two errors in separate blocks. Move the first across a read
        # boundary after several worker reuses and check its global offset.
        # Both binaries read in 1 MiB chunks, so 5 MiB + delta straddles the
        # fifth chunk boundary while keeping prefix length exactly `length`:
        # `count` 6-byte rows plus one `Z...;1.0\n` padding row of length
        # (extra + 6), placing `Bad;??\n` at one-based row `count + 2`.
        # The ~2.1 MiB of valid rows pushes the second error (`B;100.1\n`, out
        # of range) into a later block to verify FIFO error precedence.
        for delta in range(-2, 3):
            length = (5 << 20) + delta
            count, extra = divmod(length - 6, 6)
            prefix = b"A;0.1\n" * count + b"Z" * (extra + 1) + b";1.0\n"
            path.write_bytes(prefix + b"Bad;??\n" + b"B;4.0\n" * 350000 + b"B;100.1\n")
            for workers in (None, 1, 2, 4, 8, 12):
                check(workers, 1, f"#InvalidRow({count + 2})")

    print(f"{runs} native differential, boundary and invalid-input runs passed")


if __name__ == "__main__":
    main()
