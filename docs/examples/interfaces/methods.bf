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
