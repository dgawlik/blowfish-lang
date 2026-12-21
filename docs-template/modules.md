# Modules, Visibility, Packages and Registries

Blowfish follows **File = Module** with zero `mod.rs` boilerplate, private-by-default visibility, and deterministic lockfiles (`bundle.lock`) supporting path dependencies, `.bfz` archives, and sparse HTTP(S)/local registries.

## Modules, `pub use` and `opaque type` Encapsulation

Every `.bf` file under `src/` defines a module matching its relative path (`src/weather/station.bf` → `weather::station`). Mark public exports with `pub`, re-export a library's surface from `src/lib.bf` via `pub use`, and hide internal representations with `pub opaque type`. (`std::io` and `std::testing` are pre-imported automatically in every module.)

| Import form | Usage |
| --- | --- |
| `use std::io` | `io.println("hi")` or `std::io::println("hi")` |
| `use std::{io, fs}` | Import multiple sibling modules |
| `use std::io as console` | Bind under a local alias |
| `use stations::{Station, label}` | Bring items directly into scope |

Create a reusable library bundle `catalog` with an encapsulated `opaque type Station`:

```blowfish catalog/src/station.bf
//! Public operations on weather stations.

/// A weather station with a private display name.
pub opaque type Station = { name: Str }

/// Construct a station.
pub fn station(name: Str) -> Station {
    Station { name: name }
}

fn prefix() -> Str { "Station " }

/// Format a station label.
pub fn label(s: Station) -> Str {
    prefix() + s.name
}
```

```blowfish catalog/src/lib.bf
//! Station catalog library root.
pub use station::{Station, station, label}
```

```json catalog/bundle.json
{
  "schema_version": 1,
  "name": "learn/catalog",
  "version": "1.0.0",
  "kind": "lib",
  "root": "src/lib.bf"
}
```

## Application Bundles and Lockfiles (`bundle.json` / `bundle.lock`)

Consume `learn/catalog` from an `app` bundle `console` (unknown fields in `bundle.json` are rejected at load time):

```json console/bundle.json
{
  "schema_version": 1,
  "name": "learn/console",
  "version": "0.1.0",
  "kind": "app",
  "main": "src/main.bf",
  "dependencies": {
    "learn/catalog": {
      "alias": "stations",
      "source": { "path": "../catalog" }
    }
  }
}
```

```blowfish console/src/main.bf
use std::io
use stations::{station, label}

effect fn main() {
    let s = station("Oslo")
    io.println(label(s))
}
```

```text output
Station Oslo
```

Add package tests under `console/tests/` (test-only dependencies belong under `test.dev_dependencies`):

```blowfish console/tests/catalog_test.bf
use stations::{station, label}
use std::testing

fn test_label() {
    testing.assert_eq(label(station("Riga")), "Station Riga")?
    #Ok(())
}
```

Lock, run, test, and build with `--locked`:

```powershell
bf lock console
bf run console --locked
bf test console --locked --check-leaks
bf build console --locked --release -o station.exe
```

## Packing `.bfz` Archives and Sparse Registries

`bf pack` creates a deterministic `.bfz` source archive (stripping `test` and dev-only metadata) and prints its SHA-256 digest. A sparse registry hosts `<index>/<owner>/<pkg>.json` version records pointing at `.bfz` archives with their SHA-256 checksums (supporting `"yanked": true` and SemVer requirements like `^1.0.0`):

```powershell
bf lock catalog
$digest = bf pack catalog --locked -o index/catalog-1.0.0.bfz
```

```json registry-console/bundle.json
{
  "schema_version": 1,
  "name": "learn/console",
  "version": "0.1.0",
  "kind": "app",
  "main": "src/main.bf",
  "registries": { "local": "../index" },
  "dependencies": {
    "learn/catalog": {
      "alias": "stations",
      "source": { "registry": "local", "version": "^1.0.0" }
    }
  }
}
```

Shared registries can also be configured globally in `~/.blowfish/config.json` under `"registries"` and overridden per project in `bundle.json`.
