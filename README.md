

<img src="docs-template/assets/fish.svg" height="100" style="display: inline">

# Blowfish Lang

Language thesis is speed of Rust without complexity of borrow checker. It is achieved by [Perceus Reference Counting](https://www.microsoft.com/en-us/research/wp-content/uploads/2020/11/perceus-tr-v1.pdf) - a novel way (not mine) of handling objects on the heap. There is parity with Rust features:
* static typing
* structs
* enums
* C ABI ffi
* primitives
* generics
* dyn method calls
* interfaces and static dispatch

The syntax is easy to learn and welcoming for beginners. It is a systems programming language with full C ABI support. It is compiled to binary.

## Taste

```
type ServerCfg = {
    host: Str,
    port: Int,
    tls: Bool,
}

fn get_host(cfg: { host: Str, ..r }) -> Str {
    cfg.host
}

fn endpoint(cfg: { host: Str, port?: Int, ..r }) -> Str {
    let p = cfg.port ?? 8080
    "{cfg.host}:{p}"
}

fn add_tag[r \ {tag}](x: { ..r }) -> { tag: Str, ..r } {
    { ..x, tag: "v1" }
}

effect fn main() {
    let nom = ServerCfg { host: "prod.local", port: 443, tls: true }
    let anon1 = { host: "dev.local", port: 3000 }
    let anon2 = { host: "minimal.local", debug: true }
    let opt_port_null: Int? = null
    let opt_port_some: Int? = 9090
    let anon3 = { host: "opt-null", port: opt_port_null }
    let anon4 = { host: "opt-some", port: opt_port_some }
    
    testing.assert_eq(get_host(nom), "prod.local")?
    testing.assert_eq(get_host(anon1), "dev.local")?
    testing.assert_eq(get_host(anon2), "minimal.local")?
    
    testing.assert_eq(endpoint(nom), "prod.local:443")?
    testing.assert_eq(endpoint(anon1), "dev.local:3000")?
    testing.assert_eq(endpoint(anon2), "minimal.local:8080")?
    testing.assert_eq(endpoint(anon3), "opt-null:8080")?
    testing.assert_eq(endpoint(anon4), "opt-some:9090")?
}
```
## All features

* Full Hindley-Milner type inference
* Row Polymorphism and Nominal Types
* Pattern Matching
* Closed ADT Variants
* Perceus Reference Counting
* Generics
* Interfaces - both static and dynamic dispatch
* UCFS (Unified Call Function Syntax)
* All primitives you expect from systems programming language
* C ABI ffi
* Package Manager
* Ranges and Iterators
* Const generics and consts
* first class functions and closures / lambdas
* Threading by CoW message passing
* Nullability Checks with type narrowing
* Comments persisted until runtime / metadata
* String interpolation

## Performance

No leaks have been found through extensive testing. Performance is at par with rust (run benchmarks). For benchmarking sample problem has been used - [1BRC](https://github.com/gunnarmorling/1brc).

Process one billion rows (seconds):

| Threads | Rust | Blowfish|
|----------|------|--------|
|1|38.6|47.7|
|4|10.0|12.26|
|8|9.8|9.11|


## Contributing

You can contribute by writing samples, stress testing for correctness and completness of language features, issuing problems and submitting PRs.