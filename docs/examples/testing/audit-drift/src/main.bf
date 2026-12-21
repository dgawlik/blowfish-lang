use std::{io, fs}
use stations::{station, label}

effect fn main() {
    io.println(label(station("Oslo")))
    io.println(fs.exists("station.txt"))
}
