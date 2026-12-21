use std::io

fn parse_port(raw: Str) {
    if raw == "" { return #Empty }
    let value = Int.parse(raw)?
    if value < 1 or value > 65535 {
        #OutOfRange(value)
    } else {
        #Ok(value)
    }
}

effect fn main() {
    for raw in ["80", "", "abc", "70000"] {
        let msg = match parse_port(raw) {
            #Ok(p) => "connect :{p}"
            #Empty => "missing port"
            #InvalidInt(s) => "bad digits: {s}"
            #OutOfRange(n) => "out of range: {n}"
        }
        io.println(msg)
    }
}
