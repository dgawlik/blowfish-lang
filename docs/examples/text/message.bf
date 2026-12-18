use std::io

effect fn main() {
    let city = "Zürich"
    let count = 2
    io.println("{city} has {count + 1} readings")
    io.println("UTF-8 length: {city.len()}")
    io.println("Literal braces: \{ok}")
}
