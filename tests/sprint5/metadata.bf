//! Example module
use std::meta
/// A user.
type User = {
    /// Public name.
    name: Str
}
alias Person = User
/// Identity.
fn identity[T](x: T) -> T { x }
effect fn main() {
    let u = User { name: "Ada" }
    let record: Meta = meta.info(u)
    io.println(record.name)
    io.println(record.doc ?? "-")
    io.println(meta.doc(identity) ?? "-")
    io.println(meta.name(identity))
    io.println(meta.info[Person]().kind.to_str())
    io.println(meta.field_info[User]("name")?.doc ?? "-")
    io.println(meta.module_info().doc ?? "-")
}
