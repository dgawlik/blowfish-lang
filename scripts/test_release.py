"""Exercise an extracted BF distribution with all external tools off PATH."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import zipfile


def check(folder):
    suffix = ".exe" if os.name == "nt" else ""
    bf = folder / ("bf" + suffix)
    worker = folder / ("bf-analyzer" + suffix)
    with zipfile.ZipFile(next(folder.glob("*.vsix"))) as vsix:
        embedded = "extension/dist/" + worker.name
        assert vsix.read(embedded) == worker.read_bytes()
        if not suffix:
            assert vsix.getinfo(embedded).external_attr >> 16 & 0o111

    with tempfile.TemporaryDirectory(prefix="BF isolated ") as tmp:
        work = Path(tmp)
        # Prevent success via a machine-wide compiler, cached objects or user Cargo home.
        env = dict(os.environ, PATH="", BF_CACHE_DIR=str(work / "cache"),
                   CARGO_HOME=str(work / "cargo"), RUSTUP_HOME=str(work / "rustup"),
                   CARGO_NET_OFFLINE="true")

        def run(*cmd, stdin=None):
            return subprocess.check_output(cmd, cwd=work, input=stdin, env=env, timeout=120)

        print(folder, run(bf, "--version").decode().strip(), flush=True)
        good = (folder / "hello.bf").read_text(encoding="utf-8")
        bad = 'fn f() { let x: Int = "🐟" }'
        requests = "".join(json.dumps([{"name": "main", "text": text, "imports": {}}]) + "\n"
                           for text in (good, bad)) * 25
        replies = [json.loads(line) for line in run(worker, stdin=requests.encode()).splitlines()]
        assert len(replies) == 50
        assert all(not r["diagnostics"] and r["types"] for r in replies[::2])
        assert all(r["diagnostics"][0]["code"] == "E_TYPE_MISMATCH" for r in replies[1::2])

        examples = Path(__file__).resolve().parents[1] / "docs/examples"
        for src, expected in [(folder / "hello.bf", "Oslo reports 7 degrees"),
                              (examples / "threads/worker.bf", "42"),
                              (examples / "collections/counts.bf", "2\nfalse")]:
            shutil.copy(src, work)
            output = run(bf, "run", src.name)
            assert output.decode().strip().splitlines() == expected.splitlines()
            for flags in ([], ["--release"]):
                exe = work / ("isolated" + suffix)
                run(bf, "build", src.name, *flags, "-o", exe)
                assert run(exe) == output
            print(src.name, "passed JIT, debug and release", flush=True)

        cases = Path(__file__).resolve().parents[1] / "tests/sprint2/bytes_array_test.bf"
        report = json.loads(run(bf, "test", cases, "--check-leaks", "--json"))
        assert report["failed"] == 0 and report["total"] >= 3


if __name__ == "__main__":
    for directory in sys.argv[1:]:
        check(Path(directory).resolve())
