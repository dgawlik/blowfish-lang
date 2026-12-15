// @error E_INVALID_UNICODE_SCALAR

fn bad() -> Str {
    "\u{D800}"
}
