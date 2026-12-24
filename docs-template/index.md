<section class="hero">
  <div class="hero-top">
    <div class="hero-copy">
      <div class="hero-eyebrow"><span class="dot"></span>v0.4.0 · Cargo-free · Perceus RC · Cranelift</div>
      <h1>Blowfish Programming Language</h1>
      <p class="lead">A statically typed, compiled systems-to-application language with deterministic <strong>Perceus reference counting</strong>, <strong>inferred side effects</strong>, <strong>row polymorphism</strong>, and <strong>lock-free CoW concurrency</strong> — zero borrow checker, zero tracing GC.</p>
      <div class="hero-actions">
        <a class="btn btn-primary" href="#install-blowfish">Install v0.4.0</a>
        <a class="btn btn-ghost" href="syntax.html">Start the manual →</a>
        <a class="btn btn-ghost" href="reference.html">Quick reference</a>
      </div>
    </div>
    <img class="hero-mascot" src="fish.svg" alt="Blowfish mascot">
  </div>
</section>

## Why Blowfish?

Modern compiled languages often force an awkward choice: wrestle with explicit lifetimes and borrow rules, or accept tracing garbage-collector pauses and unpredictable memory footprints. Blowfish takes a third path inspired by **Rust** and **Koka**: deterministic memory management via compile-time reference counting, pure-by-default functions with inferred effect rows, and a small, flat grammar that reads cleanly for both humans and LLMs.

<div class="feature-grid">
  <div class="feature-card">
    <div class="feature-badge">RC</div>
    <h3>Biased Perceus RC &amp; FBIP</h3>
    <p>Single-thread values use plain non-atomic counts (<code>header &gt; 0</code>) and mutate in place when unique (<strong>Functional But In-Place</strong>). Aliased mutations copy on write automatically — no GC pauses, no lifetimes, no reference cycles.</p>
  </div>
  <div class="feature-card amber">
    <div class="feature-badge">fx</div>
    <h3>Pure by Default, Inferred Effects</h3>
    <p>Every plain <code>fn</code> is guaranteed pure. Mark I/O, network, filesystem, or concurrency boundaries with <code>effect fn</code> and let the compiler infer all 8 capability tags (<code>io</code>, <code>fs</code>, <code>net</code>, <code>proc</code>, <code>time</code>, <code>rand</code>, <code>conc</code>, <code>ffi</code>).</p>
  </div>
  <div class="feature-card coral">
    <div class="feature-badge">{ }</div>
    <h3>Nominal Safety + Row Polymorphism</h3>
    <p>Hindley–Milner inference pairs distinct nominal <code>type</code> and encapsulated <code>opaque type</code> definitions with structural record rows (<code>{ name: Str, ..r }</code>) and open <code>#Tag</code> error variants composed with <code>?</code>.</p>
  </div>
  <div class="feature-card">
    <div class="feature-badge">⇄</div>
    <h3>CoW Mailbox Concurrency</h3>
    <p>Spawn OS threads with typed bounded mailboxes (<code>spawn(inbox, cap: 64)</code>) and one-shot <code>ask</code> request-reply. Pure graphs transfer zero-copy via shared-immutable atomic promotion; OS handles require unique transfer.</p>
  </div>
  <div class="feature-card amber">
    <div class="feature-badge">{}</div>
    <h3>Zero-RTTI Structural Reflection</h3>
    <p><code>std::meta</code> expands typed reflection (<code>dispatch</code>, <code>map_fields</code>, <code>build_fields</code>, <code>visit_variant</code>) at monomorphization time — powering <code>std::json</code> and custom binary codecs with zero runtime reflection overhead.</p>
  </div>
  <div class="feature-card coral">
    <div class="feature-badge">C</div>
    <h3>Direct C ABI &amp; Cargo-Free Builds</h3>
    <p>Cranelift compiles both fast JIT runs and standalone native binaries. Export <code>--staticlib</code> archives and call <code>extern "C"</code> libraries completely offline with the bundled linker, or bridge Rust crates via <code>extern "rust"</code>.</p>
  </div>
</div>

### Technical Brief at a Glance

| Dimension | Blowfish Design | Practical Benefit |
| --- | --- | --- |
| **Memory** | Biased signed Perceus RC (`mimalloc`), `<= 32`B inline, lazy sidecar `Weak[T]` | Deterministic drops, zero GC pauses, O(1) in-place updates when unique |
| **Mutability** | Immutable by default, value-semantic `mut`, call-site `mut` for in-out args | Mutations are visually explicit; reference cycles are impossible in safe code |
| **Errors** | Pure structural `[#Ok(T) \| #ErrTag(...)]` + postfix `?`; `T?` with `??` and `?.` | Zero error-enum boilerplate; separate absence (`T?`) from typed failure |
| **Effects** | Pure `fn` vs signature-marked `effect fn` + `bf audit` capability reports | Inspect every `io`/`fs`/`net`/`proc`/`ffi` touchpoint across dependencies |
| **Generics** | Unified `[T]`, `[T: A + B]`, `[const N: usize]`, monomorphized + opt-in `dyn` | Zero turbofish ambiguity; fixed-size array math checked at compile time |
| **Distribution** | Single standalone archive with `bf`, `bf-analyzer`, runtime, linker, and VSIX | Works offline with zero Cargo, GCC, or Xcode requirement for native builds |

## Install Blowfish

Install the Cargo-free standalone Blowfish **0.4.0** toolchain (`bf`, `bf-analyzer`, bundled runtime and linker, and the matching VS Code extension) in one command. Each installer detects your platform (`win32-x64`, `win32-arm64`, `linux-x64`, `darwin-arm64`, `darwin-x64`), verifies the download against `SHA256SUMS`, and adds `bf` to your `PATH`.

<div class="install-grid">

```powershell
irm https://dgawlik.github.io/blowfish-lang/install.ps1 | iex
```

```bash
curl -fsSL https://dgawlik.github.io/blowfish-lang/install.sh | bash
```

</div>

Prefer to inspect the scripts first? Download [install.ps1](install.ps1) or [install.sh](install.sh) directly, or grab platform archives manually from [GitHub releases v0.4.0](https://github.com/dgawlik/blowfish-lang/releases/tag/v0.4.0). Verify your installation:

```powershell
bf --version
```

## Your First Program

Every Blowfish example in this manual is a **complete, self-contained file** compiled and verified against `bf 0.4.0`. Save `hello.bf` and run `bf run hello.bf` (or compile a standalone native binary with `bf build hello.bf --release -o hello.exe`):

```blowfish hello.bf
use std::{io, json}

type Station = { city: Str, degrees: Int, note?: Str }

fn summarize(s: { city: Str, degrees: Int, ..r }) -> Str {
    "{s.city} reports {s.degrees} degrees"
}

effect fn main() {
    let reading = Station { city: "Oslo", degrees: 7 }
    io.println(summarize(reading))
    io.println(json.encode(reading))
}
```

```text output
Oslo reports 7 degrees
{"city":"Oslo","degrees":7,"note":null}
```

Notice five core ideas working together in 13 lines:
- `type Station = { ... }` declares a nominal record with an optional `note?: Str` field (defaulting to `null`).
- `summarize` is a **pure** row-polymorphic `fn` that accepts any record containing `city: Str` and `degrees: Int`.
- `effect fn main()` marks the I/O boundary; `io.println` infers the `<io>` effect automatically.
- String interpolation `"{s.city} ..."` formats any type with zero format-specifier boilerplate.
- `json.encode(reading)` uses compile-time structural reflection (`std::meta`) to serialize the record with zero macros or runtime RTTI.

## Manual Roadmap

1. **Getting started:** [Syntax, bindings & operators](syntax.md) · [Numbers, strings & buffers](types.md) · [Control flow & matching](control.md)
2. **Data modeling:** [Records, nominals & rows](records.md) · [Tagged variants & ADTs](variants.md) · [Nullability & narrowing](nullable.md) · [Arrays, vectors & maps](collections.md)
3. **Functions & abstraction:** [Functions, mut & closures](functions.md) · [Effects & error handling](effects.md) · [Generics & interfaces](generics.md) · [Metadata & reflection](metadata.md) · [JSON & custom codecs](codecs.md)
4. **Runtime & stdlib:** [Perceus RC, FBIP & Weak](memory.md) · [Threads & mailboxes](concurrency.md) · [Files, paths, proc & time](io-and-os.md) · [Networking, TLS & HTTP](http.md)
5. **Projects & interop:** [Modules, packages & registries](modules.md) · [Testing, leaks & auditing](testing.md) · [Direct C ABI](c-abi.md) · [Rust crate interop](rust.md) · [Performance & IR dumps](performance.md) · [Quick reference](reference.md)
