"""Translate rustc's Darwin cc arguments for Rust's bundled Mach-O linker.

Acts as a linker driver shim when invoking ``rust-lld -flavor darwin`` directly
instead of a system C compiler driver (including when cross-linking from
Windows). It accepts compiler-driver-style flags produced by ``rustc`` on
``sys.argv`` (including ``@file`` response files) and performs the following
adaptations before delegating to ``rust-lld``:

- Expands ``@file`` response files so filtering and ``-o`` lookup apply
  uniformly to all arguments.
- Pins the target deployment and SDK version to macOS 11.0 via
  ``-platform_version``.
- Drops compiler-driver flags and implicit/stub libraries superseded by
  ``libSystem`` or ``-platform_version``.
- Unwraps ``-Wl,...`` linker pass-through arguments and normalizes Windows
  directory separators to forward slashes for non-``-Wl,`` arguments.
- Writes the translated flags to a ``.rsp`` response file beside the linked
  output artifact to stay under the Windows command-line length limit.

Typical usage:
    ``python scripts/darwin/link.py [cc/rustc linker args...] -o <output>``
"""
from pathlib import Path
import shlex
import subprocess
import sys


def main():
    """Translate ``sys.argv[1:]`` linker arguments and invoke ``rust-lld``.

    Reads raw compiler-driver arguments from ``sys.argv[1:]``, expands any
    UTF-8 ``@<path>`` response files using POSIX shell lexing, translates the
    resulting flags for ``rust-lld -flavor darwin``, writes them to a sibling
    response file derived from the ``-o`` output path, and executes ``rust-lld``.

    Returns:
        int: The exit code returned by ``rust-lld``.

    Raises:
        FileNotFoundError: If an ``@<path>`` response file does not exist or
            ``rust-lld`` cannot be found on ``PATH``.
        UnicodeDecodeError: If an ``@<path>`` response file is not valid UTF-8.
        ValueError: If an ``@<path>`` response file has malformed shell quoting
            or if ``-o`` is missing from the expanded arguments.
        IndexError: If ``-o`` appears as the last argument with no output path.
        OSError: If writing the generated ``.rsp`` response file fails or
            spawning ``rust-lld`` fails.
    """
    # Expand @response files up front so downstream filtering, -Wl, unwrapping,
    # and -o discovery see the exact same flattened argument list regardless of
    # whether rustc passed flags inline or through a response file.
    args = []
    for arg in sys.argv[1:]:
        if arg.startswith("@"):
            args.extend(shlex.split(Path(arg[1:]).read_text(encoding="utf-8")))
        else:
            args.append(arg)

    # Pin both min-OS and SDK versions explicitly since -mmacosx-version-min is
    # stripped below. libSystem provides libc and libm; -nodefaultlibs is a
    # compiler-driver flag unused by direct lld invocation. Like Zig, omit the
    # SDK-only iconv stub—any real unresolved references still fail the link.
    flags = ["-platform_version", "macos", "11.0", "11.0"]
    for arg in args:
        if arg in ("-liconv", "-lc", "-lm", "-nodefaultlibs"):
            continue
        if arg.startswith("-mmacosx-version-min="):
            continue
        if arg.startswith("-Wl,"):
            # Unwrap comma-separated linker flags passed via the C compiler driver.
            flags.extend(arg[4:].split(","))
        else:
            # Normalize Windows backslashes so lld receives POSIX-style paths.
            flags.append(arg.replace("\\", "/"))

    # Write flags to a sibling .rsp file (one quoted token per line) to keep
    # the subprocess command below the Windows command line length limit.
    response = Path(args[args.index("-o") + 1]).with_suffix(".rsp")
    response.write_text("\n".join(shlex.quote(f) for f in flags), encoding="utf-8")
    return subprocess.call(["rust-lld", "-flavor", "darwin", "@" + str(response)])


if __name__ == "__main__":
    sys.exit(main())
