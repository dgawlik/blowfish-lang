# Files, Paths, Processes, Time and Randomness

The Blowfish standard library provides pure path utilities alongside clearly effect-tagged OS modules (`fs`, `proc`, `time`, `rand`, `io`). Every OS handle (`File`, `ChildProcess`) is Perceus-refcounted and closes deterministically when its last reference drops — or early via `.close()`.

## Pure Path Manipulation (`std::path`)

`std::path` works purely (zero effects) on both `/` and `\` separators: `join`, `is_absolute`, `file_name`, `parent`, `extension`, `stem`, and `has_extension`.

```blowfish paths_demo.bf
use std::{io, path}

effect fn main() {
    let full = path.join("data/logs", "station.json")
    io.println("full={full}")
    io.println("name={path.file_name(full) ?? ""} stem={path.stem(full) ?? ""} ext={path.extension(full) ?? ""}")
    io.println("parent={path.parent(full) ?? ""} is_json={path.has_extension(full, "json")}")
}
```

```text output
full=data/logs/station.json
name=station.json stem=station ext=json
parent=data/logs is_json=true
```

## Filesystem (`std::fs`), Time (`std::time`) and Randomness (`std::rand`)

- **`std::fs` (effect `fs`):** `read_text`, `write_text`, `append`, `read`/`read_bytes`, `write`/`write_bytes`, `open`, `create`, `rename`, `delete`/`remove`, `list`/`read_dir`, `mkdir`/`create_dir`, `stat`, `exists`, plus `File` methods `read(n)`, `write(bytes)`, `close()`.
- **`std::time` (effect `time`):** `now()`/`now_ms()` (Unix epoch ms), `monotonic()`/`monotonic_ms()`, `sleep(ms)`/`sleep_ms(ms)`, and pure `elapsed_ms(start, end)`.
- **`std::rand` (effect `rand`):** `u64()`, `bool()`, `range(lo, hi)` (uniform in `[lo, hi)`), and `fill(count)`/`bytes(count)`.
- **`std::proc` (effect `proc`):** `proc.spawn(cmd)` / `proc.spawn(cmd, args)` returning `ChildProcess` with `wait()`, `kill()`, and `close()`.
- **`std::io` (effect `io`):** `println`, `eprintln`, `print`, `eprint`, `read_line`, `env_get(name)`, and `exit(code)`.

```blowfish fs_time_rand.bf
use std::{fs, io, rand, time}

effect fn main() {
    let start = time.monotonic()
    let token = rand.range(1000, 9999)
    let file = "bf_manual_demo_{token}.txt"

    fs.write_text(file, "hello ")?
    fs.append(file, "blowfish")?
    let content = fs.read_text(file)?
    let size = fs.stat(file)?
    fs.delete(file)?

    let elapsed = time.elapsed_ms(start, time.monotonic())
    io.println("content={content} size={size} exists={fs.exists(file)} elapsed_ok={elapsed < 60000}")
    #Ok(())
}
```

```text output
content=hello blowfish size=14 exists=false elapsed_ok=true
```
