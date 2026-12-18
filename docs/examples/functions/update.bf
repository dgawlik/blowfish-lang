use std::io

fn add_reading(mut total: Int, value: Int) {
    total = total + value
}

effect fn main() {
    let mut total = 10
    add_reading(mut total, 4)
    io.println(total)
}
