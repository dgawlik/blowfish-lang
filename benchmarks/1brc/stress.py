"""Differential checks for both native 1BRC programs, including worker shutdown."""
import argparse
from pathlib import Path
import random
import subprocess
import tempfile

from bench import build, decimal, reference


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bf", type=Path, help="use an existing bf compiler")
    args = parser.parse_args()
    rng = random.Random(92187)
    runs = 0

    with tempfile.TemporaryDirectory() as directory:
        binaries = build(Path(directory), "both", args.bf)
        path = Path(directory) / "test data.txt"

        def check(workers, code, expected):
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

        check(4, 1, "#NotFound")
        path.write_bytes(b"")
        for workers in (None, 1, 64):
            check(workers, 0, "{}")
        for workers in (0, 65, -1, "bad"):
            check(workers, 2, "Expected 1 to 64 workers")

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
            if i % 2:
                data = data.rstrip(b"\r\n")
            path.write_bytes(data)
            expected = reference(stats)
            for workers in (None, 1, rng.randint(2, 12), 64):
                check(workers, 0, expected)

        # Place two errors in separate blocks. Move the first across a read
        # boundary after several worker reuses and check its global offset.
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
