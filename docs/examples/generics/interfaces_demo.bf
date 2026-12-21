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
