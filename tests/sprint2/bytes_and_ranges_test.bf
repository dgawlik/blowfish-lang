//! Sprint 2 `Buffer`, All 6 First-Class Ranges on `Array[u8]`, Sub-Slice CoW Isolation,
//! In-Place `truncate`/`clear`, Endian Readers/Writers & Packet Example.

use std::testing

/// Binary packet parser & builder using pure-Blowfish `Buffer`.
fn parse_and_build_packet(raw: Buffer) {
    let magic = raw.read_u32_be(0)?
    if magic != 0x4246_0001 {
        return #InvalidHeader
    }
    let payload_len: usize = raw.read_u32_be(4)?
    let payload = raw.slice(8, 8 + payload_len)?
    let name = Str.from_utf8(payload.to_array())?

    let mut reply = Buffer.with_capacity(16)
    reply.write_u32_be(0x4246_0002)
    reply.push_str("hi " + name)
    #Ok(reply)
}

fn test_language_spec_packet_roundtrip() {
    let mut pkt = Buffer.with_capacity(32)
    pkt.write_u32_be(0x4246_0001)
    pkt.write_u32_be(4)
    pkt.extend_from_array(b"fish")

    let reply = parse_and_build_packet(pkt)?
    let reply_magic = reply.read_u32_be(0)?
    testing.assert_eq(reply_magic, 0x4246_0002)?
    let msg_slice = reply.slice(4, reply.len())?
    let msg = Str.from_utf8(msg_slice.to_array())?
    testing.assert_eq(msg, "hi fish")?

    // Bad header triggers #InvalidHeader
    let mut bad = Buffer.new()
    bad.write_u32_be(0xDEADBEEF)
    bad.write_u32_be(0)
    let is_invalid = match parse_and_build_packet(bad) {
        #InvalidHeader => true,
        _ => false,
    }
    testing.assert(is_invalid)?
    #Ok(())
}

fn test_all_six_ranges_and_bounds() {
    let raw = b"0123456789"

    // 1. Half-open `a..b`
    let r1 = 2..5
    testing.assert_eq(raw.slice(r1), b"234")?

    // 2. Inclusive `a..=b`
    let r2 = 2..=5
    testing.assert_eq(raw.slice(r2), b"2345")?

    // 3. From `a..`
    let r3 = 7..
    testing.assert_eq(raw.slice(r3), b"789")?

    // 4. To `..b`
    let r4 = ..3
    testing.assert_eq(raw.slice(r4), b"012")?

    // 5. ToInclusive `..=b`
    let r5 = ..=3
    testing.assert_eq(raw.slice(r5), b"0123")?

    // 6. Full `..`
    let r6 = ..
    testing.assert_eq(raw.slice(r6), b"0123456789")?

    // Out-of-bounds checks on `Buffer.slice`
    let buf = Buffer.from(raw)
    let oob1 = match buf.slice(5, 11) {
        #OutOfBounds => true,
        _ => false,
    }
    let oob2 = match buf.slice(6, 3) {
        #OutOfBounds => true,
        _ => false,
    }
    testing.assert(oob1)?
    testing.assert(oob2)?
    #Ok(())
}

fn test_bytes_subslice_cow_isolation_and_compact() {
    let mut orig = Buffer.from_str("abcdefghij")
    let mut sub = orig.slice(2, 7)?
    testing.assert_eq(sub.to_array(), b"cdefg")?

    // Mutating sub-buffer leaves `orig` untouched!
    sub[0] = 0x58 // 'X'
    sub.push(0x21) // '!'
    testing.assert_eq(sub.to_array(), b"Xdefg!")?
    testing.assert_eq(orig.to_array(), b"abcdefghij")?

    // Mutating `orig` while another buffer holds an earlier slice
    let kept_slice = orig.slice(0, 4)?
    orig[0] = 0x5A // 'Z'
    testing.assert_eq(orig.to_array(), b"Zbcdefghij")?
    testing.assert_eq(kept_slice.to_array(), b"abcd")?

    // `shrink_to_fit` compacts backing storage
    let mut c = kept_slice
    c.shrink_to_fit()
    testing.assert_eq(c.to_array(), b"abcd")?
    testing.assert_eq(c.len(), 4)?
    #Ok(())
}

fn test_bytes_in_place_truncate_clear_and_self_append() {
    let mut buf = Buffer.with_capacity(64)
    buf.extend_from_array(b"hello world")

    // Unique `truncate`, `push`, `clear`, and `extend_from_array` reuse backing array via FBIP!
    let stats = testing.rc_stats(fn() {
        buf.truncate(5)
        buf.push(0x21)
        buf.clear()
        buf.extend_from_array(b"reused")
    })
    testing.assert_eq(stats.allocs, 0)?
    testing.assert_eq(stats.frees, 0)?
    testing.assert_eq(buf.to_array(), b"reused")?

    // Read-only self-append (`b.append(b)`) is legal and doubles bytes safely!
    buf.append(buf)
    testing.assert_eq(buf.to_array(), b"reusedreused")?
    #Ok(())
}

fn test_bytes_endian_and_zero_copy_from_vec_u8() {
    let mut b = Buffer.with_capacity(32)
    b.write_u16_be(0x1234)
    b.write_u16_le(0x1234)
    b.write_u32_be(0x89ABCDEF)
    b.write_u32_le(0x89ABCDEF)
    b.write_u64_be(0x0102030405060708)
    b.write_u64_le(0x0102030405060708)

    testing.assert_eq(b.read_u16_be(0)?, 0x1234)?
    testing.assert_eq(b.read_u16_le(2)?, 0x1234)?
    testing.assert_eq(b.read_u32_be(4)?, 0x89ABCDEF)?
    testing.assert_eq(b.read_u32_le(8)?, 0x89ABCDEF)?
    testing.assert_eq(b.read_u64_be(12)?, 0x0102030405060708)?
    testing.assert_eq(b.read_u64_le(20)?, 0x0102030405060708)?

    // `Buffer.from_vec(Vec[u8])`
    let mut vu8 = Vec.new[u8]()
    vu8.push(0x41)
    vu8.push(0x42)
    vu8.push(0x43)
    let from_vec = Buffer.from_vec(vu8)
    testing.assert_eq(from_vec.to_array(), b"ABC")?
    testing.assert_eq(from_vec[1], 0x42)?
    testing.assert_eq(from_vec.get(2) ?? 0, 0x43)?
    testing.assert_eq(from_vec.get(99) ?? 0xFF, 0xFF)?
    #Ok(())
}

fn test_checked_nested_views_and_word_probes() {
    let source = Buffer.from_str("!example?")
    let kept = source.slice(1, 8)
    let name = match kept {
        #Ok(bytes) => bytes
        _ => Buffer.new()
    }
    let nested = name.slice(1, 4)?
    testing.assert_eq(nested[0], b"x"[0])?
    testing.assert_eq(nested[2], b"m"[0])?
    testing.assert_eq(kept, #Ok(Buffer.from_str("example")))?
    let maximum: usize = 18446744073709551615
    testing.assert_eq(name.slice(0, maximum), #OutOfBounds)?
    testing.assert_eq(name.slice(2, 2)?, Buffer.new())?
    testing.assert_eq(name.slice(3, 1), #OutOfBounds)?

    let mut ids = Map.new[Buffer, Int]()
    testing.assert(ids.get(nested) == null)?
    ids.insert(Buffer.from_str("xam"), -42)
    testing.assert_eq(ids.get(nested) ?? 0, -42)?
    ids.insert(nested, 0)
    testing.assert_eq(ids.get(Buffer.from_str("xam")) ?? 1, 0)?
    testing.assert_eq(ids.remove(nested)?, 0)?
    testing.assert(ids.get(Buffer.from_str("xam")) == null)?
    #Ok(())
}

fn test_word_probes_after_cow_and_backward_shifts() {
    let mut ids = Map.new[Buffer, Int]()
    for i in 0..1024 {
        ids.insert(Buffer.from_str("prefix-{i}"), -i)
    }
    let snapshot = ids
    for i in 0..1024 {
        if i % 3 == 0 {
            testing.assert_eq(ids.remove(Buffer.from_str("prefix-{i}"))?, -i)?
        }
    }
    for i in 0..1024 {
        let full = Buffer.from_str("!prefix-{i}")
        let view = full.slice(1, full.len())?
        testing.assert_eq(snapshot.get(view) ?? 1, -i)?
        if i % 3 == 0 {
            testing.assert(ids.get(view) == null)?
        } else {
            testing.assert_eq(ids.get(view) ?? 1, -i)?
        }
    }
    #Ok(())
}
