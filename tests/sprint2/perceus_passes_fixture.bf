//! Fixture for pass-by-pass `bf dump perceus --pass=pre-rc|post-borrow|post-rc|post-fbip` verification.

/// Read-only `Str` parameter: inferred `borrowed` in `post-borrow` (zero dup/drop).
fn str_byte_len(s: Str) -> usize {
    s.len()
}

/// Escaping `Str` parameter: stays `owned` (returned to caller).
fn identity_str(s: Str) -> Str {
    s
}

/// Updating a unique `RawVal[Int]` triggers `drop_reuse` + `alloc_reuse` in `post-fbip`!
fn inc_rawval(mut cell: RawVal[Int]) {
    let v = cell.read()
    cell.write(v + 1)
}
