use std::io
use stations::{station, label}

effect fn main() {
    let s = station("Oslo")
    io.println(label(s))
}
