// @error E_OPAQUE_EQUALITY
use secret_mod::{Token, make_token}

effect fn main() {
    let a = make_token(1, "abc")
    let b = make_token(1, "abc")
    let _ = a == b
}
