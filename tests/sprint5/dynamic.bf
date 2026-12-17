use std::meta
interface Label {
    fn label(self) -> Str
    fn number(self, by: Int) -> Int
}
/// User docs
type User = { name: Str }
type Score = Int
impl Label for User {
    fn label(self) -> Str { self.name }
    fn number(self, by: Int) -> Int { by }
}
impl Label for Score {
    fn label(self) -> Str { "score" }
    fn number(self, by: Int) -> Int { self.inner() + by }
}
effect fn show(x: dyn Label) {
    io.println(meta.type_name(x))
    io.println(meta.info(x).doc ?? "-")
    io.println(x.label())
    io.println(x.number(5).to_str())
}
effect fn main() {
    let a: [dyn Label; 2] = [User { name: "Ada" + "!" }, Score(37)]
    for item in a { show(item) }
}
