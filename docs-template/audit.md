# Auditing capabilities with JSON

Before running a new dependency, ask which parts of the system its source could touch. `bf audit` analyzes source and the dependency graph without executing the Blowfish application. It may read or fetch dependency sources during resolution.

## Capture a baseline

Use the `console` project from [Packages](packages.md) or [Sparse repositories](registry.md). Run from `lab` and save the report outside the project directory.

```powershell
bf audit console --locked -o approved.json
$report = Get-Content approved.json -Raw | ConvertFrom-Json
$report.root
$report.summary.effects
$report.bundles.'learn/console@0.1.0'.sites
```

These are selected fields from the report. The complete JSON also contains the package graph and source locations.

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

The station library only formats text. The application prints the result. That explains why the graph contains `io` while the library appears in `pure_bundles`.

## Read the report from the outside in

| JSON field | Review question |
| --- | --- |
| `summary.effects` | Which effect categories occur across the root and its dependencies? |
| `bundles[id].direct_effects` | Which categories did the scanner find here? |
| `bundles[id].transitive_effects` | What does this package bring in through dependencies as well? |
| `capabilities` | Which operations and resources did the scanner recognize? |
| `sites` | Where should a reviewer read the source? |
| `dependencies` | Which other package identities need review? |

Pay special attention to `proc` for child processes and `ffi` for native code. Look at the actual file paths, hosts and environment keys when available. Computed values and foreign implementations require manual review. The scanner can report code even when a particular run would never reach it. This report is a review aid. It does not enforce permissions or sandbox a program.

## Detect a change

In a disposable copy of the app, replace the main file with this version.

```blowfish console/src/main.bf
use std::{io, fs}
use stations::{station, label}

effect fn main() {
    io.println(label(station("Oslo")))
    io.println(fs.exists("station.txt"))
}
```

```powershell
bf lock console
bf audit console --locked --check approved.json
if ($LASTEXITCODE -ne 0) { throw "Review the capability change" }
```

Here the failing check is the intended result. The revised app can inspect a filesystem path. The command writes a JSON difference to standard error. Compare the before and after entries. A successful check alone cannot detect every source edit because the comparison covers package kind, effects, capabilities and dependencies. Review the source diff as well.

Restore the previous main file and lock to finish the exercise. In a real change, update the baseline only after someone has reviewed the new access.
