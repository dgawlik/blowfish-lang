"""Time cumulative sections of the Blowfish 1BRC pipeline in temporary builds.

Generates five progressively complete variants of ``benchmarks/1brc/src/main.bf``
by surgically rewriting ``consume`` in memory, compiles each variant with the
supplied release ``bf`` compiler in a temporary directory, and compares their
end-to-end wall-clock times for both serial execution and a worker pool.

The cumulative stages are:

- ``read``: File I/O, newline framing, worker dispatch/IPC, and shutdown only.
- ``parse``: Adds delimiter scanning and temperature parsing.
- ``view``: Adds borrowed ``Bytes`` slicing for station names.
- ``lookup``: Adds hash-map probing and new-station insertion (omitting hit updates).
- ``full``: Unmodified program including stats aggregation and full output check.

Differences between adjacent stage medians approximate the incremental cost of
each pipeline step. Unlike ``bench.py``, this script always uses generated data,
reports the median across runs, and only verifies output for the ``full`` stage.
"""
import argparse
from pathlib import Path
import statistics
import subprocess
import tempfile
import time

from bench import HERE, SUFFIX, generate, label


def stages(source):
    """Build cumulative source variants of ``src/main.bf`` anchored on ``consume``.

    The reader, worker protocol, line framing, and temperature parser remain
    identical across relevant stages so timing deltas isolate parsing, slicing,
    lookup, and stats-update costs. Partial stages fold computed values back
    into ``rows`` (or guard on ``name.len()``) so the release compiler cannot
    eliminate the measured work as dead code.

    Args:
        source: Full UTF-8 source text of ``benchmarks/1brc/src/main.bf``.

    Returns:
        Insertion-ordered dict mapping stage names (``"read"``, ``"parse"``,
        ``"view"``, ``"lookup"``, ``"full"``) to complete Blowfish programs.
        Note that ``read``, ``parse``, and ``view`` never populate ``names`` or
        ``stats``, whereas ``lookup`` keeps the miss branch so probes hit real
        station keys.

    Raises:
        ValueError: If any expected anchor substring inside ``fn consume(`` is
            missing or out of order after a change to ``src/main.bf``.
    """
    # Locate anchors sequentially within consume so refactors fail loudly
    # instead of silently emitting mis-sliced programs.
    body = source.index("    let end = data.len()", source.index("fn consume("))
    view = source.index("        let name = match data.slice", body)
    temperature = source.index("        pos = pos + 1", view)
    probe = source.index("        // Probe", temperature)
    update = source.index("            let s = stats[id]", probe)
    miss = source.index("        } else {", update)
    tail = source.index("    }\n    #Ok(rows)", miss)
    end = source.index("\n}", tail)
    # Fold the parsed temperature into the returned row count so the optimizer
    # must keep computing `value` in partial stages.
    checksum = "        rows = rows + value\n"
    # Force the borrowed station slice to stay live without touching the map.
    use_view = "        if name.len() == 0 { return #InvalidRow(rows) }\n"
    return {
        "read": source[:body] + "    #Ok(0)" + source[end:],
        "parse": source[:view] + source[temperature:probe] + checksum + source[tail:],
        "view": source[:probe] + use_view + checksum + source[tail:],
        # Add 4 spaces to match the 12-space indent inside `if id != null {`,
        # while retaining the `else` branch to populate `ids` on first sight.
        "lookup": source[:update] + "    " + checksum + source[miss:],
        "full": source,
    }


def main():
    """Parse CLI options, build stage binaries, run timings, and print medians.

    Generates a seeded synthetic measurements file inside a temporary directory
    (using up to 413 stations, matching the canonical 1BRC cardinality), builds
    each stage variant in release mode, and times both serial execution and the
    requested worker count across alternating forward/reverse rounds. Only the
    ``full`` stage stdout is checked against the reference output because
    partial stages intentionally alter row counts and skip aggregation.

    Raises:
        SystemExit: On invalid CLI arguments, insufficient disk space during
            data generation, or a reference mismatch on the ``full`` stage.
        subprocess.CalledProcessError: If compiling or executing any stage
            binary exits with a non-zero status.
        ValueError: If ``src/main.bf`` no longer matches the anchors required by
            :func:`stages`.
    """
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bf", type=Path, required=True, help="release bf compiler")
    parser.add_argument("--rows", type=int, default=10_000_000)
    parser.add_argument("--workers", type=int, default=8)
    parser.add_argument("--runs", type=int, default=3)
    args = parser.parse_args()
    if args.runs < 1 or args.rows < 1 or not 1 <= args.workers <= 64:
        parser.error("require positive rows and runs and 1 to 64 workers")

    source = (HERE / "src/main.bf").read_text(encoding="utf-8")
    with tempfile.TemporaryDirectory(prefix="brc-profile-") as tmp:
        path = Path(tmp) / "measurements.txt"
        # Cap at 413 stations to match the canonical 1BRC dataset cardinality.
        expected = generate(path, args.rows, min(413, args.rows), 42)
        builds = {}
        for stage, program in stages(source).items():
            src = Path(tmp) / (stage + ".bf")
            src.write_text(program, encoding="utf-8")
            builds[stage] = Path(tmp) / (stage + SUFFIX)
            subprocess.run([args.bf.resolve(), "build", src, "--release", "-o", builds[stage]],
                           check=True)

        # Always compare serial execution (0) against the configured pool size.
        for workers in (0, args.workers):
            samples = {stage: [] for stage in builds}
            for i in range(args.runs):
                # Reverse stage order on odd rounds to reduce cache, thermal,
                # and background-load ordering bias.
                for stage in (builds if i % 2 == 0 else reversed(builds)):
                    cmd = [builds[stage], path] + ([str(workers)] if workers else [])
                    start = time.perf_counter()
                    output = subprocess.check_output(cmd)
                    samples[stage].append(time.perf_counter() - start)
                    if stage == "full" and output.decode().rstrip("\r\n") != expected:
                        raise SystemExit(f"{label(workers)} failed reference check")
            print(f"{label(workers)}, median seconds", flush=True)
            for stage, times in samples.items():
                print(f"  {stage:>6} {statistics.median(times):.4f}", flush=True)


if __name__ == "__main__":
    main()
