"""Translate rustc's Darwin cc arguments for Rust's bundled Mach-O linker."""
from pathlib import Path
import shlex
import subprocess
import sys


def main():
    args = []
    for arg in sys.argv[1:]:
        if arg.startswith("@"):
            args.extend(shlex.split(Path(arg[1:]).read_text(encoding="utf-8")))
        else:
            args.append(arg)

    # libSystem provides libc and libm. Like Zig, omit the SDK-only iconv
    # stub. Any real unresolved references still fail the link.
    flags = ["-platform_version", "macos", "11.0", "11.0"]
    for arg in args:
        if arg in ("-liconv", "-lc", "-lm", "-nodefaultlibs"):
            continue
        if arg.startswith("-mmacosx-version-min="):
            continue
        if arg.startswith("-Wl,"):
            flags.extend(arg[4:].split(","))
        else:
            flags.append(arg.replace("\\", "/"))

    # Keep the command below the Windows command line length limit.
    response = Path(args[args.index("-o") + 1]).with_suffix(".rsp")
    response.write_text("\n".join(shlex.quote(f) for f in flags), encoding="utf-8")
    return subprocess.call(["rust-lld", "-flavor", "darwin", "@" + str(response)])


if __name__ == "__main__":
    sys.exit(main())
