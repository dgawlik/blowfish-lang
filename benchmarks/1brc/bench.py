"""Build the Blowfish 1BRC sample, verify its output and time native runs."""
import argparse
import os
from pathlib import Path
import random
import shutil
import statistics
import subprocess
import tempfile
import time

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
SUFFIX = ".exe" if os.name == "nt" else ""


def decimal(tenths):
    return f"{'-' if tenths < 0 else ''}{abs(tenths) // 10}.{abs(tenths) % 10}"


def reference(stats):
    entries = []
    # Big-endian UTF-16 sorts by Java String.compareTo code units.
    for name in sorted(stats, key=lambda x: x.encode("utf-16-be")):
        low, total, high, count = stats[name]
        mean = (2 * total + count) // (2 * count)
        entries.append(f"{name}={decimal(low)}/{decimal(mean)}/{decimal(high)}")
    return "{" + ", ".join(entries) + "}"


def generate(path, rows, stations, seed):
    """Repeat one seeded block for fast generation, weighting its rows exactly."""
    rng = random.Random(seed)
    names = ["Ålesund", "São Paulo", "東京", "Kraków", "🛰", "\ue000", "é" * 50]
    names = names[:stations] + [f"Site-{i:04}" for i in range(len(names), stations)]
    prefixes = [(name + ";").encode() for name in names]
    temperatures = [(decimal(i) + "\n").encode() for i in range(-999, 1000)]
    size = min(rows, 1_000_000)
    copies, extra = divmod(rows, size)
    stats = {}
    block = bytearray()
    partial = 0
    for i in range(size):
        if i == extra:
            partial = len(block)
        # Ensure even small stress runs include every requested station.
        j = i if i < stations else rng.randrange(stations)
        value = rng.randint(-999, 999)
        block.extend(prefixes[j])
        block.extend(temperatures[value + 999])
        weight = copies + (i < extra)
        name = names[j]
        low, total, high, count = stats.get(name, (value, 0, value, 0))
        stats[name] = min(low, value), total + value * weight, max(high, value), count + weight
    required = len(block) * copies + partial
    if shutil.disk_usage(path.parent).free < required + 512 * 1024**2:
        raise SystemExit(f"Insufficient temporary disk space for {required:,} bytes")
    with path.open("xb") as f:
        for _ in range(copies):
            f.write(block)
        f.write(block[:partial])
    return reference(stats)


def label(workers):
    if workers == 0:
        return "serial"
    return "1 worker" if workers == 1 else f"{workers} workers"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group()
    source.add_argument("--input", type=Path, help="existing measurements.txt")
    source.add_argument("--rows", type=int, help="generated row count (default 1,000,000)")
    parser.add_argument("--stations", type=int, help="generated station count (default up to 413)")
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--workers", type=int, nargs="+", default=[], metavar="N",
                        help="compare the serial baseline with one or more worker counts")
    parser.add_argument("--expected", type=Path, help="reference output for --input")
    parser.add_argument("--bf", type=Path, help="use an existing bf compiler")
    args = parser.parse_args()
    if any(n < 1 or n > 64 for n in args.workers):
        parser.error("--workers values must be between 1 and 64")
    if len(set(args.workers)) != len(args.workers):
        parser.error("--workers values must be distinct")
    if args.runs < 1:
        parser.error("--runs must be positive")
    if args.expected and not args.input:
        parser.error("--expected requires --input")
    if args.input and args.stations is not None:
        parser.error("--stations requires generated data")
    rows = args.rows if args.rows is not None else 1_000_000
    stations = args.stations if args.stations is not None else min(413, rows)
    if not 1 <= stations <= min(rows, 10_000):
        parser.error("require 1 <= stations <= min(rows, 10000)")
    if args.input and not args.input.is_file():
        parser.error(f"input file not found: {args.input}")

    if args.bf:
        bf = args.bf.resolve()
    else:
        subprocess.run(["cargo", "build", "--release", "--locked", "-p", "bf-cli"],
                       cwd=ROOT, check=True)
        bf = ROOT / os.getenv("CARGO_TARGET_DIR", "target") / "release" / ("bf" + SUFFIX)

    with tempfile.TemporaryDirectory(prefix="one-brc-") as directory:
        exe = Path(directory) / ("one-brc" + SUFFIX)
        subprocess.run([bf, "build", HERE, "--locked", "--release", "-o", exe], check=True)
        if args.input:
            path = args.input.resolve()
            expected = args.expected.read_text(encoding="utf-8").rstrip("\r\n") if args.expected else None
        else:
            path = exe.parent / "measurements.txt"
            print(f"Generating {rows:,} rows, {stations:,} stations, seed {args.seed}", flush=True)
            expected = generate(path, rows, stations, args.seed)
        verified = expected is not None
        mib = path.stat().st_size / 1024**2
        print(f"Input: {mib:,.2f} MiB", flush=True)
        # Always include the direct serial path. One worker also measures
        # the cost of transferring blocks and collecting partial results.
        modes = [0, *args.workers]
        times = {n: [] for n in modes}
        for i in range(args.runs):
            for n in (modes if i % 2 == 0 else reversed(modes)):
                command = [exe, path] + ([str(n)] if n else [])
                start = time.perf_counter()
                result = subprocess.run(command, stdout=subprocess.PIPE, check=True)
                elapsed = time.perf_counter() - start
                actual = result.stdout.decode("utf-8").rstrip("\r\n")
                if expected is None:
                    expected = actual
                if actual != expected:
                    offset = next((j for j, (a, b) in enumerate(zip(actual, expected)) if a != b),
                                  min(len(actual), len(expected)))
                    raise SystemExit(f"{label(n)} mismatch at character {offset}: "
                                     f"{actual[offset:offset+80]!r} vs {expected[offset:offset+80]!r}")
                times[n].append(elapsed)
                print(f"Run {i + 1}, {label(n)}: {elapsed:.4f} s", flush=True)

        trimmed = args.runs >= 3
        seconds = {n: statistics.mean(sorted(t)[1:-1] if trimmed else t)
                   for n, t in times.items()}
        print("Trimmed mean" if trimmed else "Mean")
        for n, duration in seconds.items():
            rate = "" if args.input else f", {rows / duration / 1e6:.2f} M rows/s"
            print(f"{label(n):>12}: {duration:.4f} s, {mib / duration:.2f} MiB/s"
                  f"{rate}, {seconds[0] / duration:.2f}x")
        if verified:
            print("Every run matched the reference output.")
        else:
            print("No reference supplied. Only repeatability was checked.")


if __name__ == "__main__":
    main()
