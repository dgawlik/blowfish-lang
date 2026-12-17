fn decorate(s: Str) -> Str { "[" + s + "]" }
pub interface Show {
    fn show(self) -> Str
    fn formatted(self) -> Str { decorate(self.show()) }
}
impl[r] Show for { name: Str, ..r } {
    fn show(self) -> Str { self.name }
}
pub fn render(x: { name: Str, ..r }) -> Str { x.show() }

/// Private data.
pub opaque type Secret = { name: Str }
impl Show for Secret {
    fn show(self) -> Str { "hidden" }
}
pub fn secret() -> Secret { Secret { name: "secret" } }
