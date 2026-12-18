use std::io

type Station = { name: Str, elevation: Int }
type Operator = { name: Str, active: Bool }

fn caption(x: { name: Str, ..r }) -> Str {
    "Name: " + x.name
}

effect fn main() {
    io.println(caption(Station { name: "Peak", elevation: 900 }))
    io.println(caption(Operator { name: "Ada", active: true }))
}
