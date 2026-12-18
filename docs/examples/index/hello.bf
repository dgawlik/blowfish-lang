use std::io

fn describe(city: Str, degrees: Int) -> Str {
    "{city} reports {degrees} degrees"
}

effect fn main() {
    io.println(describe("Oslo", 7))
}
