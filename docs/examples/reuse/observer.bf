use std::io
use std::mem::{RawVal, Weak}

fn observe() -> Weak[RawVal[Int]] {
    let owner = RawVal.alloc(42)
    Weak.new(owner)
}

effect fn main() {
    let observer = observe()
    let strong = observer.upgrade()
    if strong != null {
        io.println(strong.read())
    } else {
        io.println("expired")
    }
}
