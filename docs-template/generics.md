# Generics, Const Generics and Interfaces

Blowfish uses square brackets `[...]` for all generic parameters and type arguments — eliminating angle-bracket turbofish ambiguity — and monomorphizes generics, const dimensions, and static interface calls at compile time.

## Type Parameters and Const Generics

A `[...]` parameter list can combine type parameters (`T`), interface bounds (`T: Label + Display`), row variables with optional lacks constraints (`r \ {field}`), and compile-time `const` parameters (`const N: usize`) for fixed-size arrays `[T; N]`. Const expressions like `[T; N + 1]` evaluate with checked arithmetic (`E_CONST_EVAL` on overflow/underflow). Polymorphic recursion that grows type arguments infinitely is rejected (`E_POLY_RECURSION`).

```blowfish generics_demo.bf
use std::io

type Pair[T] = { first: T, second: T }

fn first[T](p: Pair[T]) -> T { p.first }

fn sum_array[const N: usize](values: [Int; N]) -> Int {
    let mut total = 0
    for v in values { total = total + v }
    total
}

effect fn main() {
    let cities = Pair { first: "Oslo", second: "Riga" }
    let counts = Pair { first: 3, second: 7 }
    io.println("{first(cities)} {first[Int](counts)}")
    io.println("sum2={sum_array([3, 4])} sum5={sum_array([2; 5])}")
}
```

```text output
Oslo 3
sum2=7 sum5=10
```

## Associated Functions, UFCS and Most-Specific Dispatch

- **Associated functions (`fn Type.name`):** Declare constructors and type-scoped helpers directly at module level (`fn Reading.zero() -> Reading`), called as `Reading.zero()`.
- **Uniform Function Call Syntax (UFCS):** A dot call `x.foo(a)` resolves in three strict tiers:
  1. Callable record field `x.foo` (on non-opaque records).
  2. In-scope `interface` method `foo` (dispatched **most-specific to least-specific** during monomorphization).
  3. In-scope free function `foo(x, a)` (resolved most-specific-first in lexical scope).
- **Specificity partial order:** Exact nominal type beats closed structural record, which beats more-specific open rows, which beat unconstrained generics `[T]`. Incomparable ties always fail at compile time (`E_AMBIGUOUS_CALL`).

## Interfaces, Associated Types, Super-Interfaces and `dyn`

Interfaces support required methods, default method bodies, associated types (`type Output`), and super-interface bounds (`interface IndexMut[Idx]: Index[Idx]`). Seven core interfaces live in the prelude (always in scope): `From[S]`, `Eq`, `Ord`, `Display`, `Hashable`, `Index[Idx]`, and `IndexMut[Idx]`.

- **Coherence (ordered orphan rule):** An `impl Interface[A, ...] for Self` is valid when the current bundle defines `Interface`, or a local nominal type appears in `(Self, A, ...)` strictly before any uncovered type parameter.
- **Dynamic dispatch (`dyn Interface` and multi-bound `dyn (A + B)`):** Opt into a vtable fat pointer `{ data_ptr, vtable_ptr }` when storing heterogeneous values in one collection. Object-safe interfaces must have no associated types, no method-name collisions, `self`/`mut self` receivers with no other `mut` or generic parameters, no `Self` in non-receiver/return positions, and closed effect ceilings (`effect<io> fn`) on effectful methods.

```blowfish interfaces_demo.bf
use std::io

interface Label {
    fn label(self) -> Str
    fn banner(self) -> Str { "[{self.label()}]" }
}

interface Priority {
    fn level(self) -> Int
}

type Station = { name: Str }
type Channel = Int

fn Station.named(name: Str) -> Station { Station { name: name } }

fn shifted(c: Channel, delta: Int) -> Channel { Channel(c.inner() + delta) }

impl Label for Station {
    fn label(self) -> Str { self.name }
}
impl Priority for Station {
    fn level(self) -> Int { 1 }
}
impl Label for Channel {
    fn label(self) -> Str { "ch-{self.inner()}" }
}
impl Priority for Channel {
    fn level(self) -> Int { 2 }
}

fn describe[T: Label](item: T) -> Str { item.banner() }

effect fn main() {
    let s = Station.named("Riga")
    let c = Channel(5).shifted(3)
    io.println("static={describe(s)}")

    let items: [dyn (Label + Priority); 2] = [s, c]
    for item in items {
        io.println("{item.banner()} p={item.level()}")
    }
}
```

```text output
static=[Riga]
[Riga] p=1
[ch-8] p=2
```
