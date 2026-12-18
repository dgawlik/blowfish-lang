# Testing and debugging

A useful test records a rule that could break. For the port parser, the most revealing inputs sit exactly at the lower and upper limits.

## Write a test file

Save this as `limits_test.bf`. The runner discovers functions named `test_…` in test files. Each test ends with `#Ok(())`. A failing assertion returns a tagged failure, so propagate it with `?`.

```blowfish limits_test.bf
use std::testing

fn allowed(port: Int) -> Bool {
    port >= 1 and port <= 65535
}

fn test_port_limits() {
    testing.assert(not allowed(0))?
    testing.assert(allowed(1))?
    testing.assert(allowed(65535))?
    testing.assert_eq(allowed(65536), false)?
    #Ok(())
}

fn test_checked_conversion() {
    let n: Int = 256
    let overflow = match n.try_to_u8() {
        #Ok(_) => false
        #Overflow => true
    }
    testing.assert(overflow)?
    #Ok(())
}
```

```powershell
bf test limits_test.bf
bf test limits_test.bf --filter port --check-leaks
```

The first run should pass two tests. The filter selects the port test. Change `<=` to `<` to watch the test at 65535 fail. Restore the condition before continuing.

## Read results in automation

```powershell
$report = bf test limits_test.bf --json | ConvertFrom-Json
$report.tests | Select-Object name, status
if ($report.failed -gt 0) { throw "Blowfish tests failed" }
```

Use `--nocapture` to see program output during debugging. `--check-leaks` checks runtime allocation accounting, including weak side tables. A passing leak check cannot tell you whether a snapshot retained too much data while the program was running. Use [allocation counters](reuse.md) for that question.

## Test a deliberate trap

```blowfish bounds_test.bf
use std::testing

effect fn test_invalid_index() {
    testing.expect_exit(101, effect fn() {
        let bytes = b"abc"
        let _ = bytes[3]
    })?
    #Ok(())
}
```

`testing.expect_exit` runs the failing code in an isolated process. Index 3 is just beyond a three-byte buffer. The child exits with trap status 101 and the parent can continue. Prefer a checked operation like `get` for ordinary invalid input.

## Build a small stress set

For a parser, try empty input, a final record without a newline, the longest allowed name, a split inside a multibyte character and two bad rows in different blocks. For a worker, test empty and full mailboxes, timeout and shutdown. Compare a concurrent version against a simple single-threaded implementation on exactly the same data.
