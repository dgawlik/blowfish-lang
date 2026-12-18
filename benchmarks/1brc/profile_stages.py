"""Time cumulative sections of the Blowfish 1BRC pipeline in temporary builds."""
import argparse
from pathlib import Path
import statistics
import subprocess
import tempfile
import time

from bench import HERE, SUFFIX, generate, label


def stages(source):
    """Keep the original reader, worker protocol and parser in every relevant stage."""
    # Fail on missing anchors when consume changes. The partial programs use the
    # row count as a checksum so the parser still has to compute temperatures.
    body = source.index("    let end = data.len()", source.index("fn consume("))
    view = source.index("        let name = match data.slice", body)
    temperature = source.index("        pos = pos + 1", view)
    probe = source.index("        // Probe", temperature)
    update = source.index("            let s = stats[id]", probe)
    miss = source.index("        } else {", update)
    tail = source.index("    }\n    #Ok(rows)", miss)
    end = source.index("\n}", tail)
    checksum = "        rows = rows + value\n"
    use_view = "        if name.len() == 0 { return #InvalidRow(rows) }\n"
    return {
        "read": source[:body] + "    #Ok(0)" + source[end:],
        "parse": source[:view] + source[temperature:probe] + checksum + source[tail:],
        "view": source[:probe] + use_view + checksum + source[tail:],
        "lookup": source[:update] + "    " + checksum + source[miss:],
        "full": source,
    }


def main():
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
        expected = generate(path, args.rows, min(413, args.rows), 42)
        builds = {}
        for stage, program in stages(source).items():
            src = Path(tmp) / (stage + ".bf")
            src.write_text(program, encoding="utf-8")
            builds[stage] = Path(tmp) / (stage + SUFFIX)
            subprocess.run([args.bf.resolve(), "build", src, "--release", "-o", builds[stage]],
                           check=True)

        for workers in (0, args.workers):
            samples = {stage: [] for stage in builds}
            for i in range(args.runs):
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
