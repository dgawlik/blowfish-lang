# Archives and sparse repositories

A sparse repository lets the resolver fetch one package’s version index by name. It can select an archive without cloning a whole source repository. This exercise runs entirely on disk.

## Pack a library

Return to `lab` with the `catalog` library and `console` app from [Packages](packages.md). Create an index directory with a subdirectory matching the owner `learn`.

```powershell
New-Item -ItemType Directory -Force index/learn
bf lock catalog
$digest = bf pack catalog --locked -o index/catalog-1.0.0.bfz
$digest
```

`bf pack` prints the SHA-256 digest of the archive to standard output. The archive contains package sources and selected supporting files. Regenerate the digest whenever the archive changes. An editable local path dependency cannot be resolved from inside a distributed archive.

## Write the version index

The index path is `index/learn/catalog.json`. This PowerShell snippet writes UTF-8 without a byte order mark. The URL is relative to the registry root, so the archive sits in `index/`.

```powershell
$record = @{
    name = "learn/catalog"
    versions = @{
        "1.0.0" = @{
            url = "catalog-1.0.0.bfz"
            sha256 = $digest.Trim()
        }
    }
}
$json = $record | ConvertTo-Json -Depth 6
$utf8 = [System.Text.UTF8Encoding]::new($false)
[System.IO.File]::WriteAllText("$PWD/index/learn/catalog.json", $json, $utf8)
```

## Resolve the published version

Replace `console/bundle.json` with the following manifest. Keep the application and test sources unchanged.

```json console/bundle.json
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

```powershell
bf lock console
bf test console --locked
bf run console --locked
```

Expect `Station Oslo` again. The requirement `^1.0.0` allows compatible releases from 1.0.0 up to, but excluding, 2.0.0. The lock records the selected version, archive location and digest. A fresh resolution skips versions marked `"yanked": true`. A locked build still needs access to its pinned archive.

## Move beyond the local exercise

For a shared registry, publish the index and archives at a stable HTTPS base URL. A remote HTTPS index must refer to HTTPS archives. You can define registry names inside `bundle.json` or in the `registries` object of `.blowfish/config.json` under your home directory. A project can override a registry name.

The digest checks that the bytes match the expected archive. You still need a trusted source for the index and lock. Publish a new version for changed contents so existing clients can keep using their pins.

**Try it.** Copy the index and library to another directory. Point `local` at the copy and regenerate the lock. The package name and source imports should remain unchanged.
