use std::io

fn answer() -> Int { 6 * 7 }

effect<io> fn report(value: Int) {
    io.println("Result: {value}")
}

effect fn main() {
    report(answer())
}
