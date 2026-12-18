//! Sprint 2 `Bytes` 24B View, All 6 First-Class Ranges, Sub-Slice CoW Isolation,
//! In-Place `truncate`/`clear`, Endian Readers/Writers & `LANGUAGE.md §3.1` Packet Example.

use std::testing

/// Exact `LANGUAGE.md §3.1` binary packet parser & builder.
fn parse_and_build_packet(raw: Bytes) {
    let magic = raw.read_u32_be(0)?
    if magic != 0x4246_0001 {
        return #InvalidHeader
    }
    let payload_len = raw.read_u32_be(4)?
    let payload = raw.slice(8..(8 + payload_len))?
    let name = Str.from_utf8(payload)?

    let mut reply = Bytes.with_capacity(16)
    reply.write_u32_be(0x4246_0002)
    reply.append(Bytes.from("hi " + name))
    #Ok(reply)
}

fn test_language_spec_packet_roundtrip() {
    let mut pkt = Bytes.with_capacity(32)
    pkt.write_u32_be(0x4246_0001)
    pkt.write_u32_be(4)
    pkt.append(b"fish")

    let reply = parse_and_build_packet(pkt)?
    let reply_magic = reply.read_u32_be(0)?
    testing.assert_eq(reply_magic, 0x4246_0002)?
    let msg_slice = reply.slice(4..)?
    let msg = Str.from_utf8(msg_slice)?
    testing.assert_eq(msg, "hi fish")?

    // Bad header triggers #InvalidHeader
    let mut bad = Bytes.new()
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
    testing.assert_eq(raw.slice(r1)?, b"234")?

    // 2. Inclusive `a..=b`
    let r2 = 2..=5
    testing.assert_eq(raw.slice(r2)?, b"2345")?

    // 3. From `a..`
    let r3 = 7..
    testing.assert_eq(raw.slice(r3)?, b"789")?

    // 4. To `..b`
    let r4 = ..3
    testing.assert_eq(raw.slice(r4)?, b"012")?

    // 5. ToInclusive `..=b`
    let r5 = ..=3
    testing.assert_eq(raw.slice(r5)?, b"0123")?

    // 6. Full `..`
    let r6 = ..
    testing.assert_eq(raw.slice(r6)?, b"0123456789")?

    // Out-of-bounds checks
    let oob1 = match raw.slice(5..11) {
        #OutOfBounds => true,
        _ => false,
    }
    let oob2 = match raw.slice(6..3) {
        #OutOfBounds => true,
        _ => false,
    }
    testing.assert(oob1)?
    testing.assert(oob2)?
    #Ok(())
}

fn test_bytes_subslice_cow_isolation_and_compact() {
    let mut orig = Bytes.from("abcdefghij")
    let mut sub = orig.slice(2..7)?
    testing.assert_eq(sub, b"cdefg")?

    // Mutating sub-slice must CoW-clone ONLY `[2..7]`, leaving `orig` untouched!
    sub[0] = 0x58 // 'X'
    sub.push(0x21) // '!'
    testing.assert_eq(sub, b"Xdefg!")?
    testing.assert_eq(orig, b"abcdefghij")?

    // Mutating `orig` now while another slice shares it
    let kept_slice = orig.slice(0..4)?
    orig[0] = 0x5A // 'Z'
    testing.assert_eq(orig, b"Zbcdefghij")?
    testing.assert_eq(kept_slice, b"abcd")?

    // Compact copies slice into independent tight buffer
    let c = kept_slice.compact()
    testing.assert_eq(c, b"abcd")?
    testing.assert_eq(c.len(), 4)?
    #Ok(())
}

fn test_bytes_in_place_truncate_clear_and_self_append() {
    let mut buf = Bytes.with_capacity(64)
    buf.append(b"hello world")

    // Unique full-slice `truncate` and `clear` stay in-place with zero extra allocations!
    let stats = testing.rc_stats(fn() {
        buf.truncate(5)
        buf.push(0x21)
        buf.clear()
        buf.append(b"reused")
    })
    testing.assert_eq(stats.allocs, 0)?
    testing.assert_eq(stats.frees, 0)?
    testing.assert_eq(buf, b"reused")?

    // Read-only self-append (`b.append(b)`) is legal and doubles bytes safely!
    buf.append(buf)
    testing.assert_eq(buf, b"reusedreused")?
    #Ok(())
}

fn test_bytes_endian_and_zero_copy_from_vec_u8() {
    let mut b = Bytes.with_capacity(32)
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

    // Zero-copy `Bytes.from(Vec[u8])`
    let mut vu8 = Vec.new[u8]()
    vu8.push(0x41)
    vu8.push(0x42)
    vu8.push(0x43)
    let from_vec = Bytes.from(vu8)
    testing.assert_eq(from_vec, b"ABC")?
    testing.assert_eq(from_vec[1], 0x42)?
    testing.assert_eq(from_vec.get(2) ?? 0, 0x43)?
    testing.assert_eq(from_vec.get(99) ?? 0xFF, 0xFF)?
    #Ok(())
}

fn test_checked_nested_views_and_word_probes() {
    let source = Bytes.from("!example?")
    let kept = source.slice(1..=7)
    let name = match kept {
        #Ok(bytes) => bytes
        _ => b""
    }
    let nested = name.slice(1..=3)?
    testing.assert_eq(nested[0], b"x"[0])?
    testing.assert_eq(nested[2], b"m"[0])?
    testing.assert_eq(kept, #Ok(b"example"))?
    let maximum: usize = 18446744073709551615
    testing.assert_eq(name.slice(..=maximum), #OutOfBounds)?
    testing.assert_eq(name.slice(2..=1)?, b"")?
    testing.assert_eq(name.slice(3..=1), #OutOfBounds)?

    let mut ids = Map.new[Bytes, Int]()
    testing.assert(ids.get(nested) == null)?
    ids.insert(b"xam", -42)
    testing.assert_eq(ids.get(nested) ?? 0, -42)?
    ids.insert(nested, 0)
    testing.assert_eq(ids.get(b"xam") ?? 1, 0)?
    testing.assert_eq(ids.remove(nested)?, 0)?
    testing.assert(ids.get(b"xam") == null)?
    #Ok(())
}

fn test_word_probes_after_cow_and_backward_shifts() {
    let mut ids = Map.new[Bytes, Int]()
    for i in 0..1024 {
        ids.insert(Bytes.from("prefix-{i}"), -i)
    }
    let snapshot = ids
    for i in 0..1024 {
        if i % 3 == 0 {
            testing.assert_eq(ids.remove(Bytes.from("prefix-{i}"))?, -i)?
        }
    }
    for i in 0..1024 {
        let view = Bytes.from("!prefix-{i}").slice(1..)?
        testing.assert_eq(snapshot.get(view) ?? 1, -i)?
        if i % 3 == 0 {
            testing.assert(ids.get(view) == null)?
        } else {
            testing.assert_eq(ids.get(view) ?? 1, -i)?
        }
    }
    #Ok(())
}
