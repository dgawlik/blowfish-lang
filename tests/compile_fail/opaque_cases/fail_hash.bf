// @error E_OPAQUE_HASH
use secret_mod::{Token, make_token}

effect fn main() {
    let a = make_token(1, "abc")
    let _ = hash(a)
}
