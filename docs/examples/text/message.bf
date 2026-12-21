use std::io

effect fn main() {
    let city = "Zürich"
    let count = 2
    io.println("{city} has {count + 1} readings")
    io.println("{city.len()} characters, {city.byte_len()} UTF-8 bytes")
    io.println("Literal braces: \{ok}")
}
