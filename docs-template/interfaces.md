# Methods, interfaces and dyn dispatch

A dot call can name an operation implemented in several ways. Start with a free function when you control a single operation. Reach for an interface when several types should offer the same behavior.

## Follow a dot call

```blowfish methods.bf
use std::io

type Reading = { value: Int }

fn Reading.zero() -> Reading { Reading { value: 0 } }

fn shifted(r: Reading, amount: Int) -> Reading {
    Reading { value: r.value + amount }
}

effect fn main() {
    let start = Reading.zero()
    io.println(start.shifted(3).value)
    io.println(shifted(start, 3).value)
}
```

```text output
3
3
```

`Reading.zero` is an **associated function**, called on the type. The other two calls demonstrate uniform function call syntax (UFCS), also called universal call syntax. The expression before the dot supplies the first argument of an in-scope function.

For a value call, the compiler first considers a callable record field, then an applicable interface method, then eligible in-scope free functions. Import the function or interface you plan to use. A more specific matching receiver can win over a generic one. A qualified call can make your intention clearer.

## Promise behavior with an interface

```blowfish labels.bf
use std::io

interface Label {
    fn label(self) -> Str
}

type Station = { name: Str }
type Channel = Int

impl Label for Station {
    fn label(self) -> Str { self.name }
}

impl Label for Channel {
    fn label(self) -> Str { "channel " + self.inner().to_str() }
}

fn describe[T: Label](item: T) -> Str {
    "Source: " + item.label()
}

effect fn main() {
    let s = Station { name: "Riga" }
    io.println(describe(s))
    let inputs: [dyn Label; 2] = [s, Channel(8)]
    for item in inputs { io.println(item.label()) }
}
```

```text output
Source: Riga
Riga
channel 8
```

`self` is the receiver. An `impl` provides the operations an interface requires. An interface may also give a method a default body that implementations inherit.

## Static or dynamic?

| Requirement | Choose | How the call is selected |
| --- | --- | --- |
| Read a known public field | `{ name: Str, ..r }` | The compiler knows the field layout |
| Use a shared behavior on one concrete type per call | `T: Label` | The compiler specializes the function |
| Store different implementations in one array | `dyn Label` | A runtime method table selects the implementation |

A `dyn Label` value carries data and a table of methods, called a vtable. Code using the interface can call `label` without knowing which implementation is present. It cannot assume a `name` field exists. Keep dynamically dispatched methods callable through one fixed signature.

**Try it.** Add a third type implementing `Label`. Increase the array length and confirm that the loop needs no new branches.
