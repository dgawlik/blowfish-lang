# Testing, Leak Checks and Capability Auditing

Blowfish includes an isolated subprocess test runner (`bf test`), built-in runtime leak accounting (`--check-leaks`), trap verification (`testing.expect_exit`), and source-level capability auditing (`bf audit`).

## Writing Tests (`*_test.bf`)

`bf test` discovers zero-argument `test_*` functions (pure or `effect fn`) in `*_test.bf` files or a bundle's `tests/` directory. Propagate assertion failures with `?` and finish each test with `#Ok(())`.

```blowfish limits_test.bf
use std::testing

fn allowed_port(port: Int) -> Bool {
    port >= 1 and port <= 65535
}

fn test_port_boundaries() {
    testing.assert(not allowed_port(0), "zero is not a valid port")?
    testing.assert(allowed_port(1))?
    testing.assert(allowed_port(65535))?
    testing.assert_eq(allowed_port(65536), false)?
    testing.assert_ne(1, 2)?
    #Ok(())
}

fn test_no_leaks_and_overflow() {
    testing.assert_no_leaks(fn() {
        let mut xs = Vec.with_capacity[Int](8)
        for i in 0..8 { xs.push(i) }
    })?
    let n: Int = 256
    let overflowed = match n.try_to_u8() {
        #Ok(_) => false
        #Overflow => true
    }
    testing.assert(overflowed)?
    #Ok(())
}
```

## Testing Deliberate Traps (`testing.expect_exit`)

`testing.expect_exit(101, effect fn() { ... })` executes the lifted thunk in an isolated child process so deliberate bounds/panic traps can be verified without aborting the test suite.

```blowfish traps_test.bf
use std::testing

effect fn test_bounds_trap() {
    testing.expect_exit(101, effect fn() {
        let raw = b"abc"
        let _ = raw[3]
    })?
    #Ok(())
}
```

Run tests with leak checking, filtering, or machine-readable JSON output:

```powershell
bf test limits_test.bf --check-leaks
bf test limits_test.bf --filter port --nocapture
bf test limits_test.bf --json
```

## Auditing Capabilities with `bf audit`

`bf audit` statically analyzes a bundle and its entire locked dependency graph **without executing the program**, emitting a JSON capability report listing direct and transitive effects (`io`, `fs`, `net`, `proc`, `time`, `rand`, `conc`, `ffi`), recognized resource targets (literal file paths, hosts/ports, env keys), and source sites.

```powershell
bf audit console --locked -o approved.json
bf audit console --locked --check approved.json
```

```json excerpt
{
  "report_version": 1,
  "root": "learn/console@0.1.0",
  "summary": {
    "effects": ["io"],
    "pure_bundles": ["learn/catalog@1.0.0"],
    "proc_bundles": [],
    "ffi_bundles": []
  }
}
```

When a dependency or edit introduces a new capability (such as importing `std::fs` into `console/src/main.bf`), `bf audit --check approved.json` exits non-zero and prints a structured JSON diff to `stderr`:

```blowfish audit-drift/src/main.bf
use std::{io, fs}
use stations::{station, label}

effect fn main() {
    io.println(label(station("Oslo")))
    io.println(fs.exists("station.txt"))
}
```

> **Review aid, not a sandbox:** `bf audit` reports statically reachable effects and literal resources; dynamic paths/URLs and native `ffi` implementations still warrant source review.
