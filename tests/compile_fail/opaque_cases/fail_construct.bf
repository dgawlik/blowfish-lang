// @error E_OPAQUE_ACCESS
use secret_mod::{Token}

effect fn main() {
    let _ = Token { id: 1, key: "forged" }
}
