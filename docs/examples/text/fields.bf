use std::io
use std::str::{split_once, split, trim, find, replace, join}

effect fn main() {
    let line = "city = Zürich, Oslo"
    let (key, value) = line.split_once('=') ?? ("", "")
    let cities = value.split(',').map(fn(city) { city.trim() })
    io.println(key.trim())
    io.println(cities.join(" / "))
    io.println(cities[0].find('r') ?? 99)
    io.println(cities[0].replace("ü", "ue"))
}
