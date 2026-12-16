// @error E_OPAQUE_ACCESS
use secret_mod::{Token, make_token}

fn read_id(x: { id: Int, ..r }) -> Int {
    x.id
}

effect fn main() {
    let t = make_token(1, "abc")
    let _ = read_id(t)
}
