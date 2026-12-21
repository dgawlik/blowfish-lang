# Blowfish Standard Library: Overview, OS Facades & Core Pure Modules

> **Scope:** [ascii.bf](../../../stdlib/ascii.bf), [fs.bf](../../../stdlib/fs.bf), [iter.bf](../../../stdlib/iter.bf), [math.bf](../../../stdlib/math.bf), [net.bf](../../../stdlib/net.bf), [path.bf](../../../stdlib/path.bf), [rand.bf](../../../stdlib/rand.bf), [time.bf](../../../stdlib/time.bf)  
> **Companion Doc:** [Text, HTTP/1.1 & JSON Modules](./text-http-and-json.md) (`str.bf`, `http.bf`, `json.bf`)

---

## Executive Brief

Blowfish's standard library is written directly in Blowfish (`.bf`) and compiled alongside user programs rather than hard-coded as opaque runtime builtins. Across these eight foundational modules, the library enforces a strict architectural separation between **pure algorithmic helpers** and **effectful OS facades**:

- **Upstream / Downstream Boundaries:**
  - User code and higher-level stdlib modules (`std::http`, `std::json`) import these modules via `use std::<module>`.
  - Pure modules (`std::ascii`, `std::math`, `std::iter`, `std::path`) depend only on prelude primitives (`Str`, `Bytes`, `Vec`, integer/float ops) and carry zero `effect` annotations.
  - Effectful modules (`std::fs`, `std::net`, `std::time`, `std::rand`) expose `pub effect fn` wrappers that delegate directly to compiler-recognized `std::__os::*` intrinsics lowered into `bf-rt` runtime C-ABI calls.
- **Core Design Invariants:**
  1. **Per-function purity boundaries:** Purity is tracked at function granularity, not module granularity. Both `std::net` (`is_ipv6`) and `std::time` (`elapsed_ms`) export pure `fn` helpers alongside `effect fn` OS operations without tainting pure callers.
  2. **Closed variant error contracts:** Fallible OS calls return exact closed polymorphic variants matching their syscall failure domain (e.g., `[#Ok(File) | #IoError(Str) | #NotFound]`, `[#Ok(TcpStream) | #IoError(Str) | #Timeout | #Closed]`) instead of panicking or erasing error kinds.
  3. **Canonical alias delegation:** Convenience aliases (`fs::read_bytes` -> `fs::read`, `net::resolve` -> `net::dns`, `time::now_ms` -> `time::now`, `rand::bytes` -> `rand::fill`) forward to a single canonical Blowfish wrapper rather than duplicating `std::__os::*` calls.
  4. **Explicit overflow and UTF-8 safety:** Byte-level parsers (`ascii::parse_uint`, `net::is_ipv6`) perform pre-multiplication overflow guards safe under unchecked release builds, and `path` slices only at proven ASCII delimiter bytes (`/` `\` `.`).

```mermaid
flowchart LR
    User["User Code & High-Level Stdlib (http, json)"] --> Pure["Pure Modules (ascii, math, iter, path)"]
    User --> Hybrid["Hybrid / OS Modules (fs, net, time, rand)"]
    Hybrid -->|"pure fn (is_ipv6, elapsed_ms)"| Pure
    Hybrid -->|"pub effect fn"| Intrinsics["std::__os::* Compiler Intrinsics"]
    Intrinsics -->|"bf-codegen C-ABI lowering"| Runtime["bf-rt OS & TLS Runtime"]
    Pure -->|"prelude primitives"| Runtime
```

---

## 1. Effect Boundaries & `std::__os` Facades

### 1.1 Filesystem (`std::fs`)

[fs.bf](../../../stdlib/fs.bf#L1-L96) wraps 12 `std::__os::fs_*` intrinsics plus 6 ergonomic aliases. Every entry point is marked `pub effect fn`, preventing pure functions from performing filesystem I/O.

| Public API (Aliases) | Intrinsic Target | Return Variant / Type | Source |
| :--- | :--- | :--- | :--- |
| `open(path)` | `std::__os::fs_open` | `[#Ok(File) \| #IoError(Str) \| #NotFound]` | [fs.bf](../../../stdlib/fs.bf#L4-L6) |
| `create(path)` | `std::__os::fs_create` | `[#Ok(File) \| #IoError(Str)]` | [fs.bf](../../../stdlib/fs.bf#L9-L11) |
| `read_text(path)` | `std::__os::fs_read_text` | `[#Ok(Str) \| #IoError(Str) \| #NotFound]` | [fs.bf](../../../stdlib/fs.bf#L14-L16) |
| `read(path)` (`read_bytes`) | `std::__os::fs_read_bytes` | `[#Ok(Bytes) \| #IoError(Str) \| #NotFound]` | [fs.bf](../../../stdlib/fs.bf#L19-L26) |
| `write_text(path, text)` | `std::__os::fs_write_text` | `[#Ok(()) \| #IoError(Str)]` | [fs.bf](../../../stdlib/fs.bf#L29-L31) |
| `write(path, bytes)` (`write_bytes`) | `std::__os::fs_write_bytes` | `[#Ok(()) \| #IoError(Str)]` | [fs.bf](../../../stdlib/fs.bf#L34-L41) |
| `append(path, text)` (`append_text`) | `std::__os::fs_append_text` | `[#Ok(()) \| #IoError(Str)]` | [fs.bf](../../../stdlib/fs.bf#L44-L51) |
| `rename(from, to)` | `std::__os::fs_rename` | `[#Ok(()) \| #IoError(Str) \| #NotFound]` | [fs.bf](../../../stdlib/fs.bf#L54-L56) |
| `delete(path)` (`remove`) | `std::__os::fs_delete` | `[#Ok(()) \| #IoError(Str) \| #NotFound]` | [fs.bf](../../../stdlib/fs.bf#L59-L66) |
| `list(path)` (`read_dir`) | `std::__os::fs_list` | `[#Ok(Vec[Str]) \| #IoError(Str) \| #NotFound]` | [fs.bf](../../../stdlib/fs.bf#L69-L76) |
| `mkdir(path)` (`create_dir`) | `std::__os::fs_mkdir` | `[#Ok(()) \| #IoError(Str)]` | [fs.bf](../../../stdlib/fs.bf#L79-L86) |
| `stat(path)` | `std::__os::fs_stat` | `[#Ok(u64) \| #IoError(Str) \| #NotFound]` | [fs.bf](../../../stdlib/fs.bf#L89-L91) |
| `exists(path)` | `std::__os::fs_exists` | `Bool` | [fs.bf](../../../stdlib/fs.bf#L94-L96) |

> [!NOTE]
> `fs::exists` is the only filesystem wrapper returning a bare `Bool` rather than a variant; it remains `effect fn` because querying the OS filesystem is non-deterministic and impure. `fs::stat` currently returns only the file size in bytes (`u64`).

### 1.2 Networking & TLS (`std::net`)

[net.bf](../../../stdlib/net.bf#L52-L104) wraps 7 `std::__os::net_*` intrinsics covering DNS resolution, TCP, TLS, and UDP:

| Public API (Aliases) | Intrinsic Target | Return Variant | Source |
| :--- | :--- | :--- | :--- |
| `dns(host)` (`resolve`) | `std::__os::net_dns` | `[#Ok(Vec[Str]) \| #IoError(Str)]` | [net.bf](../../../stdlib/net.bf#L55-L62) |
| `connect(addr)` (`tcp_connect`) | `std::__os::net_connect` | `[#Ok(TcpStream) \| #IoError(Str) \| #Timeout]` | [net.bf](../../../stdlib/net.bf#L65-L72) |
| `connect_tls(addr, timeout_ms, ca)` | `std::__os::net_tls_connect` | `[#Ok(TcpStream) \| #IoError(Str) \| #Timeout]` | [net.bf](../../../stdlib/net.bf#L76-L78) |
| `accept_tls(listener, chain, key)` | `std::__os::net_tls_accept` | `[#Ok(TcpStream) \| #IoError(Str) \| #Timeout \| #Closed]` | [net.bf](../../../stdlib/net.bf#L82-L84) |
| `bind(addr)` (`tcp_bind`) | `std::__os::net_bind` | `[#Ok(TcpListener) \| #IoError(Str)]` | [net.bf](../../../stdlib/net.bf#L87-L94) |
| `udp_bind(addr)` | `std::__os::net_udp_bind` | `[#Ok(UdpSocket) \| #IoError(Str)]` | [net.bf](../../../stdlib/net.bf#L97-L99) |
| `send_to(sock, addr, data)` | `std::__os::net_send_to` | `[#Ok(usize) \| #IoError(Str) \| #Timeout \| #Closed]` | [net.bf](../../../stdlib/net.bf#L102-L104) |

> [!IMPORTANT]
> **TLS Handshake & Trust-Root Semantics:**
> - `connect_tls(addr, timeout_ms, ca)` negotiates verified TLS with **HTTP/1.1 ALPN** and returns a regular `TcpStream` handle (the runtime transparently wraps the underlying socket). Passing an empty `ca: Bytes` selects default trust roots; passing a non-empty PEM bundle **replaces** (does not append to) the default roots for that connection only.
> - `accept_tls(listener, chain, key)` requires a **leaf-first PEM certificate chain** and an **unencrypted PEM private key**, negotiates HTTP/1.1 ALPN, and applies a **5-second default timeout** to handshake I/O and subsequent stream reads/writes.

### 1.3 Clocks, Sleep & CSPRNG (`std::time`, `std::rand`)

- **`std::time`** ([time.bf](../../../stdlib/time.bf#L1-L40)):
  - Effectful wrappers: `now()` / `now_ms()` (`std::__os::time_now` -> Unix epoch ms), `monotonic()` / `monotonic_ms()` (`std::__os::time_monotonic` -> monotonic ms), `sleep(ms)` / `sleep_ms(ms)` (`std::__os::time_sleep` -> `Unit`).
  - Pure saturating helper: `elapsed_ms(start_ms, end_ms)` ([time.bf](../../../stdlib/time.bf#L34-L40)) returns `end_ms - start_ms` when `end_ms >= start_ms`, else `0` (protecting against wall-clock regression or swapped timestamps without unsigned underflow).
- **`std::rand`** ([rand.bf](../../../stdlib/rand.bf#L1-L30)):
  - Effectful OS entropy primitives: `u64()` (`std::__os::rand_u64`) and `fill(count)` / `bytes(count)` (`std::__os::rand_fill`).
  - Derived effectful helpers:
    - `bool()` ([rand.bf](../../../stdlib/rand.bf#L19-L21)): `(u64() % 2) == 1`.
    - `range(lo, hi)` ([rand.bf](../../../stdlib/rand.bf#L24-L30)): returns `lo` when `hi <= lo`; otherwise `lo + (u64() % (hi - lo))`.

> [!WARNING]
> `rand::range(lo, hi)` uses single-draw modulo reduction (`u64() % span`) rather than rejection sampling. For spans that do not evenly divide $2^{64}$, values near `lo` carry a tiny modulo bias (~$\text{span} / 2^{64}$).

---

## 2. Pure Byte & Address Algorithms

### 2.1 Overflow-Safe Unsigned ASCII Parsing (`std::ascii`)

[ascii.bf](../../../stdlib/ascii.bf#L1-L53) provides non-Unicode-folding byte utilities (`lower`, `is_digit`, `is_hex_digit`, `is_letter`, `equal_ignore_case`, `find_byte`) and a general-purpose overflow-safe base-2..36 unsigned integer parser reused by `std::net`, `std::http`, and `std::json`.

**Invariants:**
- `equal_ignore_case(left, right)` ([ascii.bf](../../../stdlib/ascii.bf#L20-L28)) fast-paths on `byte_len()` equality and compares `lower(a[i]) == lower(b[i])`. Non-ASCII UTF-8 bytes (`>= 128`) are never folded.
- `find_byte(data, start, byte)` ([ascii.bf](../../../stdlib/ascii.bf#L31-L36)) returns `data.len()` as the not-found sentinel rather than `usize?`, avoiding option unwrapping inside hot parser loops.
- `parse_uint(data, base, limit)` ([ascii.bf](../../../stdlib/ascii.bf#L40-L53)) rejects empty slices, signs, separators, and out-of-range bases, and checks overflow **before** multiplying so release builds with unchecked arithmetic cannot silently wrap.

```python
# std::ascii::parse_uint — stdlib/ascii.bf#L40-L53
def parse_uint(data: bytes, base: int, limit: int) -> int | None:
    if len(data) == 0 or base < 2 or base > 36:
        return None
    value = 0
    for byte in data:
        c = lower(byte)
        if is_digit(c):
            digit = c - ord("0")
        elif is_letter(c):
            digit = c - ord("a") + 10
        else:
            return None
        # Pre-multiply overflow guard: safe even when integer overflow is unchecked.
        if digit >= base or digit > limit or value > (limit - digit) // base:
            return None
        value = value * base + digit
    return value
```

### 2.2 Strict Bare IPv6 Literal Validator (`std::net::is_ipv6`)

[net.bf](../../../stdlib/net.bf#L4-L52) implements a pure, zero-regex validator for bare IPv6 literals — including `::` compression and IPv4-mapped suffixes (e.g., `::ffff:192.0.2.1`) — used by [http.bf](../../../stdlib/http.bf#L113-L137) when validating bracketed URL/Host authorities.

**Invariants:**
- Brackets (`[...]`), zone identifiers (`%eth0`), and `:port` suffixes are strictly excluded.
- At most one `::` compression sequence is permitted, and it **must** stand for at least one of the 8 16-bit groups (`groups < 8` when `compressed`, vs. `groups == 8` when uncompressed).
- Trailing single colons (`1:2:`) and leading single colons (`:1:2`) are rejected.
- An IPv4 tail is permitted only in the final segment (after any colons), must contain exactly 4 dot-separated decimal octets in `0..=255`, and forbids leading zeros (`"01"` rejected; `"0"` allowed) to avoid octal ambiguity.

```python
# std::net::ipv4_tail & std::net::is_ipv6 — stdlib/net.bf#L4-L52
def ipv4_tail(data: bytes, start: int) -> bool:
    pos = start
    for i in range(4):
        end = find_byte(data, pos, ord("."))
        # Exactly 3 dots: only the 4th octet (i == 3) may reach end-of-buffer.
        if (i == 3) != (end == len(data)) or pos == end:
            return False
        # Reject leading zeros ("00", "01") while allowing single "0".
        if end - pos > 1 and data[pos] == ord("0"):
            return False
        if parse_uint(data[pos:end], base=10, limit=255) is None:
            return False
        pos = end + 1
    return True


def is_ipv6(address: str) -> bool:
    data = address.encode("utf-8")
    n = len(data)
    if n < 2:
        return False

    compressed = data[0] == ord(":")
    if compressed and data[1] != ord(":"):
        return False  # Reject leading single ':'
    pos = 2 if compressed else 0
    groups = 0

    while pos < n:
        end = find_byte(data, pos, ord(":"))
        if end == pos:
            return False  # Unexpected empty group (e.g., ":::")

        # Last segment containing '.' must be a valid 32-bit IPv4 tail (2 groups).
        if end == n and find_byte(data, pos, ord(".")) < n:
            if not ipv4_tail(data, pos):
                return False
            groups += 2
            break

        if end - pos > 4:
            return False
        if parse_uint(data[pos:end], base=16, limit=65535) is None:
            return False
        groups += 1

        if end == n:
            break
        pos = end + 1
        if pos == n:
            return False  # Reject trailing single ':'
        if data[pos] == ord(":"):
            if compressed:
                return False  # Second "::" forbidden
            compressed = True
            pos += 1

    # Single "::" must elide at least one group.
    return (groups < 8) if compressed else (groups == 8)
```

---

## 3. Cross-Platform Path Manipulation (`std::path`)

[path.bf](../../../stdlib/path.bf#L1-L150) implements pure, allocation-light, cross-platform path operations recognizing both POSIX `/` (`47`) and Windows `\` (`92`) as separators (`is_sep`, [path.bf](../../../stdlib/path.bf#L3-L5)).

### Key Corner Cases & Semantics

| Function | Rule & Edge-Case Behavior | Source |
| :--- | :--- | :--- |
| `is_absolute(path)` | True if `path[0]` is `/` or `\` (POSIX root or Windows UNC `\\...`), OR `len >= 3` with `path[1] == ':'` and `is_sep(path[2])` (Windows drive root `C:\...` / `C:/...`). Does not validate ASCII letter in `path[0]`. | [path.bf](../../../stdlib/path.bf#L36-L49) |
| `join(base, child)` | Returns `base` if `child` is empty; returns `child` if `base` is empty or `is_absolute(child)`; otherwise joins with `/` unless `base` already ends with `/` or `\`. | [path.bf](../../../stdlib/path.bf#L52-L65) |
| `file_name(path)` | Strips trailing separators down to length ≥ 1 (`trim_trailing_seps`), returns `null` for `""` or root (`"/"`, `"\\"`, `"///"`), else slices after `last_sep_pos`. | [path.bf](../../../stdlib/path.bf#L68-L83) |
| `parent(path)` | Strips trailing separators, locates `last_sep_pos`. Returns `null` if no separator exists; if `sep == 0` (e.g., `"/foo"` or `"/"`), returns the 1-byte root prefix (`"/"` or `"\\"`). | [path.bf](../../../stdlib/path.bf#L86-L100) |
| `extension(path)` | Scans `file_name(path)` for the **last** `.` (`46`). Returns `null` if absent, if `dot == 0` (dotfiles like `".gitignore"` have no extension), or if `dot + 1 >= n` (trailing dot like `"foo."`). | [path.bf](../../../stdlib/path.bf#L103-L120) |
| `stem(path)` | Scans `file_name(path)` for the last `.`. Returns full `name` when `dot == null` or `dot == 0` (`".gitignore"` -> `".gitignore"`). Note: for trailing dot `"foo."`, returns `"foo"` (`slice_utf8(nb, 0, dot)`). | [path.bf](../../../stdlib/path.bf#L123-L140) |
| `has_extension(path, ext)` | Exact case-sensitive match against `extension(path)` (without leading `.`). | [path.bf](../../../stdlib/path.bf#L143-L150) |

> [!NOTE]
> Unlike `std::str::slice_utf8` (which panics on `#InvalidUtf8` / `#OutOfBounds`), `std::path::slice_utf8` ([path.bf](../../../stdlib/path.bf#L7-L15)) falls back to `""`. Because all slice indices are derived from ASCII bytes (`/`, `\`, `.`) within a valid UTF-8 `Str`, those error arms are unreachable for well-formed strings.

---

## 4. Pure Numeric & Sequence Helpers (`std::math`, `std::iter`)

### 4.1 `std::math` ([math.bf](../../../stdlib/math.bf#L1-L126))

Provides 64-bit floating-point constants (`PI`, `TAU`, `E`, `SQRT2`, `LN2`), signed integer / `f64` clamping & ordering helpers, and three integer number-theory algorithms:

```python
# std::math::gcd, lcm, pow — stdlib/math.bf#L82-L116
def gcd(a: int, b: int) -> int:
    # Iterative Euclidean algorithm; always returns non-negative result.
    x, y = abs(a), abs(b)
    while y != 0:
        x, y = y, x % y
    return x


def lcm(a: int, b: int) -> int:
    if a == 0 or b == 0:
        return 0
    # Divide before multiplying to reduce intermediate overflow risk.
    return abs((a // gcd(a, b)) * b)


def pow(base: int, exp: int) -> int:  # exp: u32
    result = 1
    b, e = base, exp
    while e > 0:
        if (e % 2) == 1:
            result *= b
        e //= 2
        if e > 0:  # Avoid one unnecessary final squaring (prevents spurious overflow).
            b *= b
    return result
```

> [!WARNING]
> `math::abs(x)` computes `if x < 0 { 0 - x } else { x }` ([math.bf](../../../stdlib/math.bf#L19-L21)); passing `i64::MIN` triggers two's-complement negation overflow, which also propagates into `gcd`/`lcm` when given `i64::MIN`.

### 4.2 `std::iter` ([iter.bf](../../../stdlib/iter.bf#L1-L82))

Pure eager `Vec` combinators written in Blowfish:

- **Integer reductions:** `sum(items: Vec[Int])` (identity `0`), `product(items: Vec[Int])` (identity `1`).
- **Generic higher-order predicates (`fn(T) -> Bool`):** Short-circuiting `any[T]`, `all[T]`, `find[T] -> T?`, plus exhaustive `count[T] -> usize`.
- **Generic structural operations:** `contains[T](items, target)` (linear `==` scan) and `reverse[T](items)` ([iter.bf](../../../stdlib/iter.bf#L73-L82)), which pre-allocates `Vec.with_capacity[T](n)` and decrements `i` from `n` down to `0` to avoid unsigned underflow on `0 - 1`.

---

## 5. Representative Call-Stack: HTTPS TLS Dial with IPv6 Validation

```text
std::http::parse_url(url)                                  [http.bf#L154-L169]
  └─ std::http::address_for(host, secure=true)             [http.bf#L113-L137]
       └─ std::net::is_ipv6(ip)                            [net.bf#L20-L52]
            ├─ std::ascii::find_byte(data, pos, 58)        [ascii.bf#L31-L36]
            ├─ std::net::ipv4_tail(data, pos)              [net.bf#L4-L16]
            │    └─ std::ascii::parse_uint(octet, 10, 255) [ascii.bf#L40-L53]
            └─ std::ascii::parse_uint(group, 16, 65535)    [ascii.bf#L40-L53]
std::http::send_request(...)                               [http.bf#L460-L482]
  └─ std::net::connect_tls(addr, timeout_ms, ca)           [net.bf#L76-L78]  [effect]
       └─ std::__os::net_tls_connect(addr, timeout_ms, ca) [compiler intrinsic -> bf-rt]
```
