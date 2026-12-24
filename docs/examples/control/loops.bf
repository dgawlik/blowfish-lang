use std::io

fn classify(cold: Int) -> Str {
    if cold == 0 { "clear" }
    else if cold == 1 { "one frost" }
    else { "repeated frost" }
}

effect fn main() {
    let mut cold = 0
    for temp in [2, -1, 0, -4, 3] {
        if temp < 0 { cold = cold + 1 }
    }

    let mut sum = 0
    for n in 1..=5 {
        if n == 3 { continue }
        sum = sum + n
    }

    let mut hits = Vec.new[Int]()
    hits.push(10)
    hits.push(20)
    let mut popped = 0
    while let #Ok(v) = hits.try_pop() {
        popped = popped + v
    }

    let mut step = 0
    let label = loop {
        step = step + 1
        if step == 4 { break "done at {step}" }
    }

    io.println("{cold}: {classify(cold)} | sum={sum} | popped={popped} | {label}")
}
