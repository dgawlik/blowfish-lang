"""Cross-check wide reflected records in the JIT and a native release executable.

Run python scripts/test_reflection.py path/to/bf. Keep this separate from
the quick suite because optimizing hundreds of unrolled calls is expensive.
"""
import json
from pathlib import Path
import subprocess
import sys
import tempfile


WIDTH = 512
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
    bf = Path(sys.argv[1]).resolve()
    names = [f"f{i:03}" for i in range(WIDTH)]
    fields = ", ".join(f"{key}: Str" for key in names)
    values = ", ".join(f'{key}: "v{i}-{{j}}"' for i, key in enumerate(names))
    expected = [
        json.dumps({key: f"v{i}-{j}" for i, key in enumerate(names)}, separators=(",", ":"))
        for j in range(16)
    ]

    def check(*cmd):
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
        check(bf, "run", src, "--strip-docs")
        subprocess.run(
            [bf, "build", src, "--release", "--strip-docs", "-o", exe],
            check=True, timeout=600,
        )
        for _ in range(5):
            check(exe)
    print(f"JIT and five native runs matched all {WIDTH} fields on every iteration")


if __name__ == "__main__":
    main()
