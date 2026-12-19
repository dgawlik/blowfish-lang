# Quick reference

Use this page when you remember the idea but have forgotten the spelling. Follow the links for complete programs.

## Read the punctuation

| Form | Meaning |
| --- | --- |
| `let x = value` | Immutable binding |
| `let mut x = value` | Writable binding |
| `update(mut x)` | Pass a location for write-back |
| `T?` | A value of type T or null |
| `x?.field` | Read a field if x is present |
| `x ?? fallback` | Use the fallback for null |
| `operation()?` | Unwrap success or return another tag early |
| `#Ok(x)` | Construct or match a tag with a payload |
| `T[A]` | Supply a generic argument |
| `[T; N]` | Array with compile-time length |
| `a..b` and `a..=b` | Exclude or include the upper bound |
| `{ name: Str, ..r }` | Require a field and allow others |
| `use a::b` | Bring a module or public item into scope |

## Choose an abstraction

| If you need… | Start here |
| --- | --- |
| A second name for the same type | [Transparent alias](records.md) |
| Different types with the same representation | [Nominal type](records.md) |
| Private representation | [Opaque type](modules.md) |
| A set of alternative outcomes | [Tagged variants](variants.md) |
| One operation shared by unrelated types | [Interfaces](interfaces.md) |
| A reference that can expire | [Weak references](reuse.md) |
| A private state machine with several callers | [Mailboxes](threads.md) |

## Convert data

See [using codecs](codecs.md) for complete examples and error handling.

| Task | Call |
| --- | --- |
| Decode JSON text or UTF-8 bytes | `json.decode[T](text)` or `json.decode_bytes[T](bytes)` |
| Encode JSON with error handling | `json.try_encode(value)` |
| Convert to or from a codec’s representation | `codec.to_value(value)` or `codec.from_value[T](data)` |

## Find a command

Run `bf --help` for the compiler’s complete option list. Replace the sample path with your file or project directory.

| Command | Purpose |
| --- | --- |
| `bf run hello.bf` | Run a source file |
| `bf run console --locked` | Run a resolved application |
| `bf build console --release -o app.exe` | Produce an optimized executable |
| `bf test console --check-leaks` | Check tests and allocation accounting |
| `bf lock console` | Resolve dependencies and update pins |
| `bf pack catalog -o catalog.bfz` | Create a source archive |
| `bf audit console --locked -o report.json` | Save a capability report |
| `bf dump perceus sum.bf --fn sum` | Inspect a function’s ownership operations |

## Troubleshooting

- **An operation needs an effect.** Check the call chain. Keep pure calculations separate from [I/O](errors.md).
- **Two integer types disagree.** Check signedness and size. Use a [checked conversion](numbers.md) at the boundary.
- **A field is inaccessible.** Check for an opaque type. Import the public operation or interface provided by the module.
- **A worker never finishes.** Check which side is blocked and whether the caller closed the mailbox before joining.
- **A locked command fails.** Compare the manifest and lock, check archive availability, then review any required update before committing it.
