// @error E_TYPE_MISMATCH
fn bad(values: [u16; 3]) -> Bytes {
    values.to[Bytes]()
}
