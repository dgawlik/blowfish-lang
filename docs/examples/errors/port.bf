use std::io

fn port(raw: Str) {
    if raw == "" { return #Empty }
    let value = Int.parse(raw)?
    if value < 1 or value > 65535 {
        #OutOfRange(value)
    } else {
        #Ok(value)
    }
}

effect fn main() {
    for input in ["80", "", "abc", "70000"] {
        let message = match port(input) {
            #Ok(n) => "connect to {n}"
            #Empty => "missing port"
            #InvalidInt(text) => "invalid digits: {text}"
            #OutOfRange(n) => "out of range: {n}"
        }
        io.println(message)
    }
}
