use std::io

type Countdown = { current: Int }

fn iter(c: Countdown) -> Countdown { c }

fn next(mut c: Countdown) -> [#Next(Int) | #Done] {
    if c.current <= 0 {
        #Done
    } else {
        let out = c.current
        c.current = c.current - 1
        #Next(out)
    }
}

effect fn main() {
    let mut parts = Vec.new[Int]()
    let countdown = Countdown { current: 4 }
    for n in countdown {
        parts.push(n)
    }
    let sum_sq = (1..=4).filter(fn(n) { n % 2 == 0 }).fold(0, fn(acc, n) { acc + n * n })
    io.println("countdown={parts} even_squares={sum_sq}")
}
