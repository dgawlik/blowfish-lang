// @error E_OPAQUE_ACCESS
use secret_mod::{Token, make_token}

effect fn main() {
    let t = make_token(1, "abc")
    let _ = t.id
}
