// @error E_TYPE_MISMATCH
fn bad(values: [u16; 3]) -> Array[u8] {
    Array.from[u8](values)
}
