use std::io

fn classify(cold: Int) -> Str {
    if cold == 0 { "clear" }
    else if cold == 1 { "one frost reading" }
    else { "repeated frost" }
}

effect fn main() {
    let readings = [1, -3, 0, -1, 4]
    let mut cold = 0
    for value in readings {
        if value < 0 { cold = cold + 1 }
    }
    io.println("{cold}: {classify(cold)}")
}
