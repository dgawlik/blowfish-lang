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
