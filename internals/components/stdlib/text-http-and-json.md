# Blowfish Standard Library: Strings (`str`), HTTP/1.1 (`http`) & JSON (`json`)

> **Scope:** [str.bf](../../../stdlib/str.bf) (389 lines), [http.bf](../../../stdlib/http.bf) (540 lines), [json.bf](../../../stdlib/json.bf) (1015 lines)  
> **Companion Doc:** [Overview, OS Facades & Core Pure Modules](./overview-and-os-modules.md)

---

## Executive Brief

These three modules constitute the algorithmic core of Blowfish's pure-Blowfish standard library:

1. **`std::str` ([str.bf](../../../stdlib/str.bf)):** Pure UTF-8 string manipulation combining a `Pattern` interface (`Str` and `Char`) with a **unified bidirectional Knuth-Morris-Pratt (KMP)** search engine that operates directly on shared `Bytes` buffers and translates offsets to Unicode scalar indices only at public API boundaries.
2. **`std::http` ([http.bf](../../../stdlib/http.bf)):** Strict, blocking HTTP/1.1 client and server implementation layered over `std::net`. Enforces one exchange per TCP connection (`Connection: close`), strict DoS limits, anti-request-smuggling framing checks, RFC 9110 chunked transfer decoding with quoted chunk-extension validation, interim `1xx` response loops, and verified TLS.
3. **`std::json` ([json.bf](../../../stdlib/json.bf)):** Pure RFC 8259 parser, bulk-run UTF-8 serializer, Perceus **FBIP (Functional But In-Place)** tree mutators (`set`, `push`), and compile-time **`std::meta` structural codecs** (`to_value`/`from_value`/`encode`/`decode`) with `ToJson`/`FromJson` override interfaces.

---

## 1. `std::str`: `Pattern` Interface & Bidirectional KMP Engine

### 1.1 UTF-8 Boundary Contract & `Pattern` Interface

Public character indices in `std::str` (`find`, `rfind`, `substring`, `pad_left`, `pad_right`) count **Unicode scalar values**, while internal slicing operates directly on `Bytes.from(text)` without re-copying the backing buffer.

- **Invariant:** A complete UTF-8 pattern can only match at valid UTF-8 scalar boundaries. Consequently, internal helpers `view()` ([str.bf](../../../stdlib/str.bf#L5-L10)) and `decode()` ([str.bf](../../../stdlib/str.bf#L12-L17)) intentionally `panic` on `#OutOfBounds` or `#InvalidUtf8` — any failure represents a library bug rather than a recoverable runtime error.
- **`Pattern` interface** ([str.bf](../../../stdlib/str.bf#L89-L99)):

```python
# std::str::Pattern & Search — stdlib/str.bf#L89-L104
class Pattern(Protocol):
    def pattern_text(self) -> str: ...  # Implemented for Str (identity) and Char (self.to_str())

@dataclass
class Search:
    text: str          # Original Str (needed for is_char_boundary when needle is empty)
    data: bytes        # Shared byte view of text
    needle: bytes      # Byte view of pattern
    back: bool         # False = left-to-right; True = right-to-left (reversed scan)
    prefix: list[int]  # KMP longest-proper-prefix table (empty if len(needle) <= 1 or > len(data))
    cursor: int        # Bytes consumed from the chosen end of data
```

### 1.2 Bidirectional KMP Search (`search`, `next_match`, `locate`)

Instead of duplicating forward and backward substring matchers, `std::str` virtualizes byte indexing through `scan_byte(data, i, back)` ([str.bf](../../../stdlib/str.bf#L106-L108)): `data[len - 1 - i]` when `back` is `True`, else `data[i]`. Both KMP prefix-table construction and match scanning run identically in either direction, producing rightmost non-overlapping matches for `rfind` and `rsplit`.

```python
# std::str::search & std::str::next_match — stdlib/str.bf#L112-L162
def scan_byte(data: bytes, i: int, back: bool) -> int:
    return data[len(data) - 1 - i] if back else data[i]


def search(text: str, pattern: str, back: bool) -> Search:
    needle = pattern.encode("utf-8")
    prefix: list[int] = []
    # Skip KMP table allocation for empty/1-byte needles or impossible lengths.
    if len(needle) > 1 and len(needle) <= len(text.encode("utf-8")):
        prefix.append(0)
        matched = 0
        for i in range(1, len(needle)):
            b = scan_byte(needle, i, back)
            while matched > 0 and b != scan_byte(needle, matched, back):
                matched = prefix[matched - 1]
            if b == scan_byte(needle, matched, back):
                matched += 1
            prefix.append(matched)
    return Search(text, text.encode("utf-8"), needle, back, prefix, cursor=0)


def next_match(scan: Search) -> int | None:
    n, width, i = len(scan.data), len(scan.needle), scan.cursor
    if width == 0:
        # Empty pattern matches every UTF-8 scalar boundary, including both 0 and n.
        while i <= n:
            pos = (n - i) if scan.back else i
            i += 1
            if is_char_boundary(scan.text, pos):
                scan.cursor = i
                return pos
        return None
    if width > n - i:
        return None

    matched = 0
    while i < n:
        b = scan_byte(scan.data, i, scan.back)
        while matched > 0 and b != scan_byte(scan.needle, matched, scan.back):
            matched = scan.prefix[matched - 1]
        if b == scan_byte(scan.needle, matched, scan.back):
            matched += 1
        i += 1
        if matched == width:
            scan.cursor = i
            return (n - i) if scan.back else (i - width)
    scan.cursor = n
    return None
```

### 1.3 String Transformations, Whitespace & Edge Cases

- **Scalar-index translation (`locate`)** ([str.bf](../../../stdlib/str.bf#L164-L174)): Calls `next_match()` to find the byte offset `at`, then walks `text.char_indices()` counting Unicode scalars until `offset == at`.
- **Splitting (`split_parts`, `split`, `rsplit`, `split_once`)** ([str.bf](../../../stdlib/str.bf#L201-L242)): Preserves leading, trailing, and adjacent empty fields. `rsplit` emits the rightmost field first. Because `next_match` advances `cursor` past the matched needle, matches are non-overlapping.
- **Replacing (`replacen`, `replace`)** ([str.bf](../../../stdlib/str.bf#L245-L269)):
  - Zero-allocation fast paths return the original `text` unchanged when `limit == 0` or zero matches occur.
  - `replace` delegates to `replacen(pattern, replacement, text.byte_len() + 1)` — the `+ 1` ensures empty-pattern replacement inserts at every boundary including both ends of `text` (at most `byte_len() + 1` boundaries).
- **Unicode whitespace vs. line splitting:**
  - `split_whitespace`, `trim_start`, `trim_end`, `trim`, and `is_blank` ([str.bf](../../../stdlib/str.bf#L291-L338)) test `c.is_whitespace()` over `char_indices()`, handling full Unicode whitespace. `trim_start` and `trim_end` return `text` directly without slicing when nothing is trimmed.
  - `lines(text)` ([str.bf](../../../stdlib/str.bf#L341-L367)) splits strictly on LF (`0x0A`), strips one immediately preceding CR (`0x0D`), returns `[]` for `""`, and omits a trailing empty line after a final `\n` (`if start < n`).
- **Padding (`pad_left`, `pad_right`)** ([str.bf](../../../stdlib/str.bf#L370-L389)): Measures `size = text.len()` in Unicode scalars and computes repetition count via ceiling division `1 + (missing - 1) / pad.len()`. Note that multi-scalar `pad` strings are repeated whole and are not truncated to exact `width`.

---

## 2. `std::http`: Strict Blocking HTTP/1.1 State Machine

### 2.1 Protocol Data Structures & Resource Limits

[http.bf](../../../stdlib/http.bf#L1-L26) defines the wire-level types and hard defensive resource limits:

```python
# std::http types & constants — stdlib/http.bf#L8-L25, L173, L226-L227
MAX_HEAD       = 32_768     # 32 KiB total across request/status line + headers (and ALL 1xx interims)
MAX_BODY       = 8_388_608  # 8 MiB decoded body ceiling
MAX_FIELDS     = 100        # Maximum header count (incoming & outgoing, including synthetic headers)
MAX_CHUNK_META = 65_536     # 64 KiB budget for chunk size lines, CRLF terminators, and trailers
DEFAULT_TIMEOUT = 5_000     # 5 s per-read timeout (and TLS handshake timeout)
READ_SIZE      = 8_192      # Socket read chunk size

@dataclass
class Url:
    secure: bool      # True for https://, False for http://
    authority: str    # Verbatim host[:port] emitted in Host header
    address: str      # Socket dial target (authority with :80 / :443 appended if port omitted)
    target: str       # Origin-form "/path[?query]" with fragment stripped

@dataclass
class Request:
    method: str
    target: str       # Origin-form path or "*" (only when method == "OPTIONS")
    headers: list[tuple[str, str]]  # Ordered; repeated headers (e.g., Set-Cookie) stay separate
    body: bytes       # Fully decoded (chunked framing removed)

@dataclass
class Response:
    status: int       # 200..=599 (4xx and 5xx are #Ok(Response), not errors)
    headers: list[tuple[str, str]]
    body: bytes

class Framing(Enum):
    UNSPECIFIED = "Unspecified"
    LENGTH = "Length(usize)"
    CHUNKED = "Chunked"

@dataclass
class Reader:
    sock: TcpStream
    buf: bytes
    pos: int
    budget: int       # Remaining line-metadata bytes (counts CR and LF too)
```

> [!IMPORTANT]
> **Error Taxonomy (`Result[T]`):** Protocol violations return `#HttpError(Str)`, distinct from transport errors (`#IoError(Str)`, `#Closed`, `#Timeout`) and HTTP error status codes (4xx/5xx return `#Ok(Response)`).

### 2.2 URL Parsing & Authority Validation (`parse_url`, `address_for`, `valid_target`)

[http.bf](../../../stdlib/http.bf#L113-L169) enforces strict RFC-aligned parsing before any socket is opened:

1. Rejects URLs exceeding `MAX_HEAD` bytes and schemes other than ASCII case-insensitive `http` / `https`.
2. **Delimiter split order invariant:** Strips `#fragment` first, then splits `?query` **before** splitting `/` path — preventing a `/` inside a query string (e.g., `http://host?next=/home`) from being misparsed as the path.
3. **`address_for(host, secure)`** ([http.bf](../../../stdlib/http.bf#L113-L137)):
   - Bracketed IPv6 (`[ip]` or `[ip]:port`): Validates `ip` via `std::net::is_ipv6(ip)` so colons inside IPv6 literals are never mistaken for port separators.
   - Non-bracketed host: Rejects empty host and characters outside ASCII `[A-Za-z0-9._-]`.
   - Port: Validated via `parse_uint(10, 65535)` and rejects port `0`. Appends `:443` / `:80` only to `address`, keeping `authority` verbatim for the `Host` wire header.
4. **`valid_target(path)`** ([http.bf](../../../stdlib/http.bf#L140-L151)): Requires leading `/`, restricts characters to printable ASCII `0x21..=0x7E` excluding `#` and `\`, and requires every `%` to be followed by two ASCII hex digits (`%XX`).

### 2.3 Buffered Cursor, Anti-Smuggling Framing & Chunked Decoding

`Reader` implements the internal `MessageInput` interface (`line`, `transfer`) ([http.bf](../../../stdlib/http.bf#L179-L222)) so prefetched socket bytes seamlessly carry across interim `1xx` responses, header-to-body boundaries, and chunk boundaries:

- **Strict CRLF enforcement (`Reader::line`):** Every line byte — including CR (`13`) and LF (`10`) — decrements `self.budget`. Bare LF (`\n`) or CR not immediately followed by LF triggers `#HttpError`. Exceeding `budget` yields `"HTTP metadata too large"`.
- **OWS vs. Unicode trimming (`field_value`):** [http.bf](../../../stdlib/http.bf#L94-L101) trims **only** SP (`0x20`) and HTAB (`0x09`). Using `std::str::trim` would corrupt header values containing Unicode whitespace (e.g., NBSP).
- **Control-byte rejection (`valid_value`):** Rejects bytes `< 32` (except HTAB `9`) and DEL (`127`).

> [!IMPORTANT]
> **Anti-Request-Smuggling Invariants (`read_fields`, [http.bf](../../../stdlib/http.bf#L229-L256)):**
> 1. **Single framing source:** `framing` starts `#Unspecified`. Encountering `Content-Length` or `Transfer-Encoding` when `framing != #Unspecified` immediately fails with `"ambiguous body length"` — rejecting `CL+TE`, `TE+CL`, duplicate `CL`, and duplicate `TE`.
> 2. **Strict chunked TE:** `Transfer-Encoding` is accepted *only* on `HTTP/1.1` (`modern == true`) and *only* when equal (ASCII case-insensitively) to `"chunked"`.
> 3. **Host & handshake restrictions:** On `request_side`, `Host` cannot repeat, must pass `address_for(false)`, and is mandatory for `HTTP/1.1`. `Upgrade` (both sides), `Expect` (request side), and method `CONNECT` are unconditionally rejected.
> 4. **Trailer isolation (`chunks`, [http.bf](../../../stdlib/http.bf#L296-L316)):** Trailers are parsed and validated (rejecting all `reserved()` headers: `Content-Length`, `Transfer-Encoding`, `Trailer`, `Host`, `Connection`, `Upgrade`, `Expect`) and intentionally **never merged** into response/request headers.

```python
# std::http::chunk_size & std::http::chunks — stdlib/http.bf#L260-L316
def chunk_size(row: bytes, limit: int) -> int:
    # 1. Parse hex chunk size up to first ';' or OWS, bounded by remaining body budget.
    i = 0
    while i < len(row) and row[i] != ord(";") and row[i] not in (32, 9):
        i += 1
    size = parse_uint_checked(row[:i], base=16, limit=limit)
    if not valid_value(row):
        raise HttpError("invalid chunk extension")

    # 2. Validate RFC 9110 chunk extensions (; token [= (token | quoted-string)]) before ignoring.
    while i < len(row):
        i = skip_space(row, i)
        if i == len(row) or row[i] != ord(";"):
            raise HttpError("expected chunk extension")
        name_start = skip_space(row, i + 1)
        i = token_end(row, name_start)
        if i == name_start:
            raise HttpError("empty chunk extension")
        eq = skip_space(row, i)
        if eq == len(row) or row[eq] != ord("="):
            continue  # Valueless extension
        val_start = skip_space(row, eq + 1)
        if val_start < len(row) and row[val_start] == ord('"'):
            i = val_start + 1
            while i < len(row) and row[i] != ord('"'):
                if row[i] == ord("\\"):
                    i += 1  # Skip escaped byte inside quoted-string
                i += 1
            if i >= len(row):
                raise HttpError("unclosed chunk extension")
            i += 1
        else:
            i = token_end(row, val_start)
            if i == val_start:
                raise HttpError("missing chunk extension value")
    return size


def read_chunks(reader: Reader, limit: int) -> bytes:
    reader.budget = MAX_CHUNK_META
    out = bytearray()
    while True:
        count = chunk_size(reader.line(), limit - len(out))
        if count == 0:
            break
        reader.transfer(out, count)
        if len(reader.line()) != 0:
            raise HttpError("missing chunk terminator")
    # Drain and validate trailers without merging into head fields.
    while True:
        row = reader.line()
        if len(row) == 0:
            break
        key, _ = parse_field(row)
        if reserved(key):
            raise HttpError("invalid trailer")
    return bytes(out)
```

### 2.4 Client & Server Lifecycle State Machine

```mermaid
stateDiagram-v2
    [*] --> ValidateOutgoing: "send_request(method, url, headers, body, timeout, ca)"
    ValidateOutgoing --> DialTransport: "outgoing() pre-validates head <= MAX_HEAD & MAX_FIELDS"
    ValidateOutgoing --> Error: "#HttpError (before dialing)"
    DialTransport --> Exchange: "connect_tls() or connect()"
    Exchange --> ReadInterimOrFinal: "set_read_timeout() -> write_message()"
    ReadInterimOrFinal --> ReadInterimOrFinal: "1xx (except 101), framing == Unspecified (shares MAX_HEAD)"
    ReadInterimOrFinal --> ReadBody: "200..599 (not HEAD / 204 / 304)"
    ReadInterimOrFinal --> CloseSocket: "HEAD / 204 / 304 (no body read)"
    ReadBody --> CloseSocket: "Length / Chunked / EOF (limit=0 for 205, else MAX_BODY)"
    Exchange --> CloseSocket: "On any error (guaranteed sock.close())"
    CloseSocket --> [*]: "Return Result[Response]"
```

Key protocol subtleties:
- **Status-line reason phrases (`status_line`, [http.bf](../../../stdlib/http.bf#L370-L380)):** Because RFC 9112 allows arbitrary obs-text (`0x80..0xFF`) in reason phrases, only the 8-byte version prefix (`row[0..8]`) is UTF-8 decoded; status `101` (Switching Protocols) and codes outside `100..=599` are rejected.
- **`205 Reset Content` vs. `204` / `304` / `HEAD` (`read_response`, [http.bf](../../../stdlib/http.bf#L384-L402)):**
  - `1xx` and `204` forbid any framing header (`framing != #Unspecified` -> error).
  - `HEAD`, `204`, and `304` skip reading a body even when `Content-Length` is present (for `HEAD`/`304`, `Content-Length` describes the representation, not bytes on the wire).
  - `205` may carry framing (e.g., `Content-Length: 0` or empty chunked body), so `read_response` runs `read_body` with `limit = 0` to enforce an empty decoded payload.
- **Pre-dial outgoing validation (`outgoing`, [http.bf](../../../stdlib/http.bf#L406-L429)):** Constructs and validates the entire wire head (counting caller headers + synthetic `Host`, `Content-Length`, and `Connection: close` against `MAX_FIELDS` and `MAX_HEAD`, and rejecting any caller-provided `reserved()` header) **before** opening a TCP/TLS connection or writing to a server socket.
- **Method-aware `Content-Length` omission (`send_request`, [http.bf](../../../stdlib/http.bf#L466-L470)):** Omits `Content-Length` for empty bodies on `GET`, `HEAD`, `DELETE`, `OPTIONS`, while emitting `Content-Length: 0` for body-bearing methods (`POST`, `PUT`, `PATCH`, custom methods).
- **Server `HEAD` handling (`respond`, [http.bf](../../../stdlib/http.bf#L439-L447)):** Caller passes the normal representation `body` so `respond` emits its `Content-Length` header, then suppresses transmitting the body bytes when `req.method == "HEAD"`.
- **Guaranteed socket teardown (`send_request`, [http.bf](../../../stdlib/http.bf#L478-L482)):** Always runs `let _ = sock.close()` regardless of whether `set_read_timeout`, `write_message`, or `read_response` failed.

---

## 3. `std::json`: RFC 8259 Parser, Bulk Serializer, FBIP & `std::meta` Codecs

### 3.1 Value Tree Representation & Perceus FBIP Mutation

[json.bf](../../../stdlib/json.bf#L8-L10) defines `Json` as a closed tagged union whose `#Object` variant stores an ordered `Vec[(Str, Json)]` rather than a hash map so serialization and `keys()` are deterministic across runs:

```python
# std::json::Json — stdlib/json.bf#L8-L10
Json = (
    Null
    | Bool(bool)
    | Int(i64)
    | Float(f64)
    | Str(str)
    | Array(list[Json])
    | Object(list[tuple[str, Json]])
)
```

> [!IMPORTANT]
> **Perceus FBIP (Functional But In-Place) Pattern in `set` and `push` ([json.bf](../../../stdlib/json.bf#L224-L258)):**  
> Matching `Json(#Object(entries))` creates a second reference to the inner `Vec` (`obj` still holds one while `next` holds another, giving refcount = 2). Mutating `next` immediately would trigger a Copy-on-Write clone! Both `set` and `push` explicitly overwrite the outer parameter with `Json(#Null)` **before** mutating `next`, dropping `obj`'s reference so uniquely owned JSON trees mutate in place at refcount = 1:
>
> ```python
> # std::json::set — stdlib/json.bf#L224-L244
> def set_field(obj_ref: Box[Json], key: str, value: Json) -> bool:
>     match obj_ref.value:
>         case Object(entries):
>             next_entries = entries
>             # Drop outer alias so refcount drops from 2 -> 1 (enables FBIP in-place update).
>             obj_ref.value = Null()
>             for i, (k, _) in enumerate(next_entries):
>                 if k == key:
>                     next_entries[i] = (key, value)
>                     obj_ref.value = Object(next_entries)
>                     return True
>             next_entries.append((key, value))
>             obj_ref.value = Object(next_entries)
>             return True
>         case _:
>             return False
> ```

### 3.2 RFC 8259 Parser (`parse_bytes`, `parse_string`, `parse_number`, `parse_object`)

[json.bf](../../../stdlib/json.bf#L261-L515) parses directly from `Bytes` with a byte-offset cursor (`Parser { src, pos }`), capping container nesting at `MAX_DEPTH = 128` ([json.bf](../../../stdlib/json.bf#L38)) and accepting strictly RFC 8259 whitespace (`0x20`, `0x09`, `0x0A`, `0x0D`).

Key algorithms and invariants:

1. **Zero-copy fast-path & bulk-run string decoding (`parse_string`, [json.bf](../../../stdlib/json.bf#L368-L398)):**
   - Rejects unescaped control bytes `< 0x20`.
   - Tracks `run` (start of current unescaped span). If the closing `"` is reached with `run == start` (no escapes in string), decodes `src[start..at]` directly via `Str.from_utf8` with no intermediate `Bytes` buffer.
   - When escapes exist, appends unescaped chunks in bulk between `\` occurrences.
   - **Exact error offset recovery:** If `Str.from_utf8(out)` fails after escape decoding (which shifted byte offsets), `parse_string` re-validates `p.src.decode_text(start, at)?` (since all decoded escapes produce valid UTF-8 scalars) to report the **original** malformed UTF-8 byte offset in the input buffer!
2. **UTF-16 Surrogate Pairs & Manual UTF-8 Encoding (`hex4`, `unicode_escape`, `push_utf8`, [json.bf](../../../stdlib/json.bf#L297-L347)):**
   - `hex4` uses `std::ascii::parse_uint(16, 65535)` and scans on failure to pinpoint the exact bad hex digit byte offset.
   - `unicode_escape` rejects unexpected low surrogates (`0xDC00..=0xDFFF`), requires an immediately following `\uXXXX` low surrogate for any high surrogate (`0xD800..=0xDBFF`), and computes the supplementary scalar:
     $$\text{cp} = \text{0x10000} + (\text{high} - \text{0xD800}) \times 1024 + (\text{low} - \text{0xDC00})$$
   - `push_utf8` encodes 1-, 2-, 3-, or 4-byte UTF-8 sequences directly into `out`.
3. **Grammar-First Number Parsing (`parse_number`, [json.bf](../../../stdlib/json.bf#L406-L437)):**
   - Enforces strict RFC 8259 decimal syntax before invoking any numeric conversion: optional leading `-`, no leading zeros (`01` rejected), at least one digit after `.`, at least one digit after `e`/`E` (+ optional `+`/`-`).
   - Slices the validated ASCII token once:
     - If neither `.` nor `e`/`E` appeared, tries `token.parse[Int]()` first; returns `#Int(i)` when it fits in signed 64-bit `Int`.
     - Otherwise (fractional, exponent, or integer exceeding `i64` range), delegates to `token.parse[Float]()` (exact runtime decimal-to-`f64` parser), returning `#Float(x)` or `#JsonError("number out of f64 range...")`.
4. **Order-Preserving $O(1)$ Duplicate-Key Resolution (`parse_object`, [json.bf](../../../stdlib/json.bf#L458-L481)):**
   - Maintains a temporary `positions: Map[Str, usize]` alongside `entries: Vec[(Str, Json)]`. Duplicate keys overwrite the value **at their first insertion slot** in $O(1)$ amortized time instead of scanning `entries` linearly ($O(n^2)$).

### 3.3 Bulk-Run Serializer (`write_string`, `write_float`, `stringify_pretty`)

[json.bf](../../../stdlib/json.bf#L517-L622) serializes into a pre-allocated `Bytes.with_capacity(64)` buffer:

- **Bulk-run string escaping (`write_string`, [json.bf](../../../stdlib/json.bf#L521-L548)):** Iterates `value.char_indices()`. Because every character requiring JSON escaping (`< 0x20`, `"`, `\`) is single-byte ASCII, safe UTF-8 spans (including multi-byte Unicode) are copied in bulk via `data.section(run, i)`, advancing `run = i + 1`. Control bytes without short escapes (`\b`, `\f`, `\n`, `\r`, `\t`) emit lowercase `\u00XX`.
- **Float round-trip preservation (`write_float`, [json.bf](../../../stdlib/json.bf#L555-L566)):**
  - Checks finiteness using `x >= -MAX_FINITE_F64 and x <= MAX_FINITE_F64` (`NaN` fails both comparisons). Non-finite floats serialize as `null` in `stringify`/`stringify_pretty`.
  - If `x.to_str()` contains neither `.`, `e`, nor `E`, appends `.0` so `#Float(1.0)` round-trips as `#Float(1.0)` instead of silently converting to `#Int(1)`.
- **Compact vs. Pretty (`indent`):** `indent == 0` suppresses newlines, indentation spaces, and the space after `:`.

### 3.4 Compile-Time `std::meta` Structural Codecs (`to_value`, `from_value`)

[json.bf](../../../stdlib/json.bf#L626-L1015) implements zero-macro typed serialization/deserialization using Blowfish's compile-time reflection intrinsics (`std::meta::dispatch`, `try_map_fields`, `try_build_fields`, `try_map_tuple`, `try_build_tuple`, `visit_inner`, `try_build_inner`, `visit_variant`, `try_build_variant`, `arity`):

```mermaid
flowchart TD
    Encode["to_value[T](value)"] --> DispatchEnc["meta.dispatch[T] (compile-time monomorphization)"]
    DispatchEnc -->|"Implements ToJson"| Lift["T::to_json(value) (e.g. Json identity or custom type)"]
    DispatchEnc -->|"Record"| EncRec["meta.try_map_fields -> object_val(Vec[(Str, Json)])"]
    DispatchEnc -->|"Tuple / [T; N] / Vec / Bytes"| EncArr["array_val(Vec[Json])"]
    DispatchEnc -->|"Variant"| EncVar["Externally tagged { Tag: payload }"]
    DispatchEnc -->|"Newtype"| EncNew["Transparent: meta.visit_inner -> to_value"]
    DispatchEnc -->|"Primitives / T?"| EncPrim["Checked i64 range & finite f64 checks"]

    Decode["from_value[T](json)"] --> DispatchDec["meta.dispatch[T] (compile-time monomorphization)"]
    DispatchDec -->|"Implements FromJson"| Via["T::from_json(json)"]
    DispatchDec -->|"Record"| DecRec["meta.try_build_fields + O(1) field_at fast-path"]
    DispatchDec -->|"Empty [T; 0]"| DecEmpty["empty_array -> decode_tuple (skips index 0 init)"]
    DispatchDec -->|"Non-empty [T; N]"| DecFixed["decode_fixed: init [first; N], fill 1..N"]
    DispatchDec -->|"Variant"| DecVar["tag_name() -> meta.try_build_variant"]
    DispatchDec -->|"Newtype"| DecNew["Transparent: meta.try_build_inner -> from_value"]
```

**Critical Codec Rules & Subtle Workarounds:**
1. **`ToJson` / `FromJson` Override Hook & `Json` Identity:** `meta.dispatch` checks `lift: ToJson` (encode) and `via: FromJson` (decode) *first*, allowing nominal/opaque types to override structural codecs. `Json` itself implements `ToJson` and `FromJson` as identity ([json.bf](../../../stdlib/json.bf#L693-L699)) so a `Json` field nested inside a typed record passes through untouched instead of being encoded as an externally tagged variant!
2. **Canonical-Order $O(1)$ Record Lookup (`field_at`, [json.bf](../../../stdlib/json.bf#L757-L776)):** `decode_field` checks `entries[index]` first (1 string comparison when keys arrive in canonical struct order) and falls back to linear `get(value, name)` for reordered objects or objects containing extra ignored keys. Missing nullable fields (`optional == true`) decode as `null`; missing required fields fail with `"missing field {name}"`; nested errors include path context (`"{name}: {e}"` or `"[{index}]: {e}"`).
3. **Empty Fixed-Size Array Workaround (`empty_array: decode_tuple`, [json.bf](../../../stdlib/json.bf#L652), [json.bf](../../../stdlib/json.bf#L816-L824)):** `decode_fixed[T, const N: usize]` constructs `[first; N]` by decoding element `0` first and filling `1..N`, which would panic/fail for `N == 0`. `from_value`'s dispatch table routes `empty_array` directly to `decode_tuple` (which validates `len == 0` and synthesizes the empty array via `meta.try_build_tuple`).
4. **Externally Tagged Variants ([json.bf](../../../stdlib/json.bf#L853-L872)):** Every variant encodes as a single-key JSON object `{ "TagName": payload }`. Nullary tags encode `payload = ()` as `null` (`encode_unit`); multi-argument tags encode their tuple as a JSON array.
5. **Strict Numeric Range & Finiteness Checking ([json.bf](../../../stdlib/json.bf#L894-L1015)):**
   - Unlike `stringify` (which maps `NaN`/`±Inf` in a `Json` tree to `null`), typed `encode_f64`/`decode_f64` **reject** non-finite floats with `#JsonError("expected finite number")`.
   - `decode_f32` checks `±3.4028234663852886e38` bounds before calling `trunc_to_f32()`.
   - Because `Json(#Int)` is signed `i64`, `encode_isize`/`encode_usize`/`encode_i128`/`encode_u64`/`encode_u128` validate fit via `try_to_i64()`, and integer decoders validate target bounds via `try_to_i8()`..`try_to_u128()`.
   - `to_json`, `encode`, and `encode_pretty` wrap `to_value` and **panic** on `#JsonError` (e.g., `u64 > i64::MAX` or `NaN`); callers needing recoverable errors must use `to_value` or `try_encode`.

---

## 4. Representative Call-Stacks

### 4.1 Typed JSON Decode (`std::json::decode[User](text)`)

```text
std::json::decode[User](text)                              [json.bf#L662-L665]
  ├─ std::json::parse(text) -> parse_bytes(Bytes.from)     [json.bf#L506-L515]
  │    └─ parse_value(depth=0) -> parse_object(depth=1)    [json.bf#L458-L503]
  │         ├─ parse_string() [bulk-run / surrogate UTF-8] [json.bf#L368-L398]
  │         └─ parse_number() [grammar -> Int/Float parse] [json.bf#L406-L437]
  └─ std::json::from_value[User](tree)                     [json.bf#L641-L654]
       └─ meta.dispatch[User] -> decode_record[User]       [json.bf#L713-L716]
            └─ meta.try_build_fields[User] -> decode_field [json.bf#L767-L776]
                 ├─ field_at(value, name, index)           [json.bf#L757-L765]
                 └─ from_value[FieldTy](field) [recursive] [json.bf#L641-L654]
```

### 4.2 HTTPS Client GET with Chunked Response (`std::http::get(url)`)

```text
std::http::get(url) -> request -> request_timeout          [http.bf#L486-L504]
  └─ std::http::send_request("GET", url, [], b"", 5000, b"") [http.bf#L460-L482]
       ├─ parse_url(url) -> address_for() + valid_target() [http.bf#L113-L169]
       ├─ outgoing(start, authority, fields, length=null)  [http.bf#L406-L429]
       ├─ std::net::connect_tls(address, 5000, b"")        [net.bf#L76-L78] [effect]
       ├─ exchange(sock, "GET", head, b"", 5000)           [http.bf#L454-L458]
       │    ├─ sock.set_read_timeout(5000)
       │    ├─ write_message(sock, head, b"")              [http.bf#L431-L435]
       │    └─ read_response(sock, "GET")                  [http.bf#L384-L402]
       │         ├─ Reader::line() -> status_line()        [http.bf#L192-L208, L370-L380]
       │         ├─ read_fields(request_side=false)        [http.bf#L229-L256]
       │         └─ read_body(#Chunked, MAX_BODY) -> chunks() [http.bf#L296-L338]
       └─ sock.close()                                     [http.bf#L480]
```
