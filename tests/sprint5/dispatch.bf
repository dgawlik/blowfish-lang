interface Describe {
    fn describe(self) -> Str
    fn label(self) -> Str { "label " + self.describe() }
}
type Admin = { name: Str, level: Int }
impl[r] Describe for { name: Str, ..r } {
    fn describe(self) -> Str { self.name }
}
impl Describe for Admin {
    fn describe(self) -> Str { "admin" }
}
impl From[Admin] for Str {
    fn from(a: Admin) -> Str { a.name }
}
fn via_row(x: { name: Str, ..r }) -> Str { x.describe() }
fn via_bound[T: Describe](x: T) -> Str { x.describe() }
effect fn main() {
    let a = Admin { name: "Ada", level: 2 }
    io.println(a.label())
    io.println(via_row(a))
    io.println(via_bound(a))
    io.println(a.to[Str]())
}
