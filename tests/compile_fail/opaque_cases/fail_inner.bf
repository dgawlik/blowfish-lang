// @error E_OPAQUE_ACCESS
use secret_mod::{SecretId, make_secret}

effect fn main() {
    let s = make_secret(99)
    let _ = s.inner()
}
