# Packages and lockfiles

A **module** is one source file. A **bundle** is the versioned package that groups modules, declares dependencies and names an entry point. We’ll use two sibling directories, `catalog` and `console`, under a new working directory called `lab`.

## Make a library

Start with the two `catalog/src/` files from [Modules](modules.md). Add this manifest in `catalog`. The package name uses an owner and a project name. The library root determines which public names clients can import.

```json catalog/bundle.json
{
  "schema_version": 1,
  "name": "learn/catalog",
  "version": "1.0.0",
  "kind": "lib",
  "root": "src/lib.bf"
}
```

## Use it from an application

Create `console/src/`. The dependency path is relative to the importing manifest. The alias `stations` is the local name you’ll type in `use`.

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

Run the following commands from `lab`. `bf lock` resolves the project and records the result in `console/bundle.lock`. The next commands require the lock to match.

```powershell
bf lock console
bf run console --locked
bf build console --locked --release -o station.exe
.\station.exe
```

## Add a package test

Create `console/tests/` and save this test. Project tests can use the normal dependencies. Test-only helpers belong under `test.dev_dependencies` in the manifest.

```blowfish console/tests/catalog_test.bf
use stations::{station, label}
use std::testing

fn test_label() {
    testing.assert_eq(label(station("Riga")), "Station Riga")?
    #Ok(())
}
```

```powershell
bf test console --locked --check-leaks
```

## Review dependency changes

Commit the application manifest and lockfile together. When you change a dependency, run `bf lock`, inspect the changes, run the tests and [review the capability report](audit.md). A local path still points at editable files. A checked-in lock alone cannot freeze another directory’s contents.

If an import fails, check the package name in both manifests, the alias at the call site, `pub` on the definition and the re-export in `src/lib.bf`. If the lock is stale, find out what changed before regenerating it.

**Next step.** Replace the editable path with a versioned archive in a [sparse repository](registry.md).
