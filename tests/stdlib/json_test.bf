use std::testing
use std::json
use std::json::{Json, ParseResult, parse, stringify}
use std::meta
use std::str

fn test_json_primitives_and_escapes() {
    let v_null = json.parse("  null \r\n ")?
    testing.assert(json.is_null(v_null))?
    testing.assert_eq(json.stringify(v_null), "null")?

    let v_true = json.parse("true")?
    testing.assert_eq(json.as_bool(v_true) ?? false, true)?
    let v_false = json.parse("false")?
    testing.assert_eq(json.as_bool(v_false) ?? true, false)?

    let v_int = json.parse("-42")?
    testing.assert_eq(json.as_int(v_int) ?? 0, -42)?
    testing.assert_eq(json.as_float(v_int) ?? 0.0, -42.0)?
    testing.assert_eq(json.stringify(v_int), "-42")?

    let v_zero = json.parse("0")?
    testing.assert_eq(json.as_int(v_zero) ?? 1, 0)?

    let v_flt = json.parse("3.5")?
    testing.assert_eq(json.as_float(v_flt) ?? 0.0, 3.5)?
    testing.assert_eq(json.stringify(v_flt), "3.5")?

    let v_sci = json.parse("1.25e2")?
    testing.assert_eq(json.as_float(v_sci) ?? 0.0, 125.0)?
    testing.assert_eq(json.stringify(v_sci), "125.0")?

    let v_neg_exp = json.parse("-25e-2")?
    testing.assert_eq(json.as_float(v_neg_exp) ?? 0.0, -0.25)?

    // String escapes, BMP \uXXXX, and UTF-16 surrogate pair (\uD83D\uDC1F -> fish emoji)
    let v_str = json.parse("\"hi\\n\\t\\\"\\\\\\/\\u0041\\u03BB\\uD83D\\uDC1F\"")?
    testing.assert_eq(json.as_str(v_str) ?? "", "hi\n\t\"\\/Aλ🐟")?
    testing.assert_eq(json.stringify(v_str), "\"hi\\n\\t\\\"\\\\/Aλ🐟\"")?

    // Control char serialization (\u0001) and round-trip
    let v_ctrl = json.parse("\"\\u0001\\b\\f\\r\"")?
    let s_ctrl = json.stringify(v_ctrl)
    testing.assert_eq(s_ctrl, "\"\\u0001\\b\\f\\r\"")?
    let v_ctrl2 = json.parse(s_ctrl)?
    testing.assert_eq(json.as_str(v_ctrl2) ?? "", json.as_str(v_ctrl) ?? "x")?
    #Ok(())
}

fn test_json_nested_objects_arrays_and_pretty() {
    let raw = " \{ \"name\": \"blowfish\", \"version\": 2, \"ok\": true, \"tags\": [\"rc\", \"fast\", null], \"meta\": \{ \"year\": 2026, \"year\": 2027 }, \"empty_arr\": [], \"empty_obj\": \{} } "
    let doc = json.parse(raw)?

    testing.assert_eq(json.len(doc), 7)?
    testing.assert(json.has_key(doc, "name"))?
    testing.assert(not json.has_key(doc, "missing"))?
    testing.assert_eq(json.as_str(json.get(doc, "name") ?? json.null_val()) ?? "", "blowfish")?
    testing.assert_eq(json.as_int(json.get(doc, "version") ?? json.null_val()) ?? 0, 2)?

    // Duplicate key last-wins
    let meta = json.get(doc, "meta") ?? json.null_val()
    testing.assert_eq(json.len(meta), 1)?
    testing.assert_eq(json.as_int(json.get(meta, "year") ?? json.null_val()) ?? 0, 2027)?

    // Array indexing
    let tags = json.get(doc, "tags") ?? json.null_val()
    testing.assert_eq(json.len(tags), 3)?
    testing.assert_eq(json.as_str(json.get_index(tags, 0) ?? json.null_val()) ?? "", "rc")?
    testing.assert(json.is_null(json.get_index(tags, 2) ?? json.int_val(0)))?
    testing.assert(json.get_index(tags, 9) == null)?

    // Key ordering preserved
    let ks = json.keys(doc)
    testing.assert_eq(ks.len(), 7)?
    testing.assert_eq(ks[0], "name")?
    testing.assert_eq(ks[1], "version")?

    // Round-trip compact & pretty stringify
    let compact = json.stringify(doc)
    testing.assert_eq(compact, "\{\"name\":\"blowfish\",\"version\":2,\"ok\":true,\"tags\":[\"rc\",\"fast\",null],\"meta\":\{\"year\":2027},\"empty_arr\":[],\"empty_obj\":\{}}")?

    let pretty = json.stringify_pretty(doc, 2)
    let reparsed = json.parse(pretty)?
    testing.assert_eq(json.stringify(reparsed), compact)?

    // `parse_bytes` directly from a bytes literal (no `{` escaping required)
    let from_bytes = json.parse_bytes(b"{\"city\":\"Oslo\",\"temp\":7}")?
    testing.assert_eq(json.as_str(json.get(from_bytes, "city") ?? json.null_val()) ?? "", "Oslo")?
    testing.assert_eq(json.as_int(json.get(from_bytes, "temp") ?? json.null_val()) ?? 0, 7)?
    #Ok(())
}

fn test_json_builders_and_cow_mutation() {
    let mut obj = json.empty_object()
    testing.assert(json.set(mut obj, "a", json.int_val(1)))?
    testing.assert(json.set(mut obj, "b", json.str_val("two")))?
    let snap = obj
    testing.assert(json.set(mut obj, "a", json.int_val(99)))?

    // CoW isolation: snapshot retains a = 1
    testing.assert_eq(json.as_int(json.get(snap, "a") ?? json.null_val()) ?? 0, 1)?
    testing.assert_eq(json.as_int(json.get(obj, "a") ?? json.null_val()) ?? 0, 99)?

    let mut arr = json.empty_array()
    testing.assert(json.push(mut arr, json.bool_val(true)))?
    testing.assert(json.push(mut arr, json.float_val(2.0)))?
    testing.assert(json.set(mut obj, "list", arr))?
    testing.assert_eq(json.stringify(obj), "\{\"a\":99,\"b\":\"two\",\"list\":[true,2.0]}")?

    // Non-object `set` and non-array `push` safely return false
    let mut num = json.int_val(5)
    testing.assert(not json.set(mut num, "k", json.null_val()))?
    testing.assert(not json.push(mut num, json.null_val()))?

    // Pattern matching directly on exported `Json` ADT
    let label = match json.get(obj, "b") ?? json.null_val() {
        Json(#Str(s)) => s
        _ => "wrong"
    }
    testing.assert_eq(label, "two")?
    #Ok(())
}

fn expect_json_err(input: Str) -> [#Ok(()) | #Fail(Str)] {
    match json.parse(input) {
        #JsonError(_) => #Ok(())
        #Ok(v) => testing.fail("expected JSON parse error for `" + input + "`, got " + json.stringify(v))
    }
}

fn test_json_rfc8259_rejects_invalid_inputs() {
    expect_json_err("")?
    expect_json_err("   \t\r\n ")?
    expect_json_err("123 456")?
    expect_json_err("\{}[]")?
    expect_json_err("[1,]")?
    expect_json_err("\{\"a\":1,}")?
    expect_json_err("01")?
    expect_json_err("-01")?
    expect_json_err("+1")?
    expect_json_err("1.")?
    expect_json_err(".5")?
    expect_json_err("1e")?
    expect_json_err("1e+")?
    expect_json_err("tru")?
    expect_json_err("nul")?
    expect_json_err("\"unterminated")?
    expect_json_err("\"bad\nline\"")?
    expect_json_err("\"\\x41\"")?
    expect_json_err("\"\\u123\"")?
    expect_json_err("\"\\uZZZZ\"")?
    expect_json_err("\"\\uD83D\"")?
    expect_json_err("\"\\uDC1F\"")?
    expect_json_err("\"\\uD83D\\u0041\"")?
    expect_json_err("\{1: 2}")?
    expect_json_err("[1, 2")?
    expect_json_err("\{\"a\": 1")?

    // Adversarial nesting beyond MAX_DEPTH (128) must return #JsonError without stack overflow
    let deep = str.repeat("[", 140) + str.repeat("]", 140)
    expect_json_err(deep)?
    #Ok(())
}

fn test_json_cursor_boundaries() {
    // Only JSON's four ASCII whitespace bytes may surround a value.
    for invalid in ["\u{a0}null", "true\u{2003}", "[1,\u{b}2]", "[1e+-1]", "1.-1"] {
        expect_json_err(invalid)?
    }
    for (wire, expected) in [
        (b"\"\\n\xff\"", "invalid UTF-8 at byte 3"),
        (b"\"\\u0061\xff\"", "invalid UTF-8 at byte 7"),
        (b"\"\xc3\xa9\\u0G00\"", "invalid hex digit in \\uXXXX escape at byte 6"),
        (b"\"\xf0\x9f\x99\x82\"x", "unexpected trailing content at byte 6")
    ] {
        match json.parse_bytes(wire) {
            #JsonError(e) => testing.assert_eq(e, expected)?
            #Ok(_) => { return testing.fail("malformed input accepted") }
        }
    }
    let deep = str.repeat("[", 128) + "0" + str.repeat("]", 128)
    testing.assert_eq(json.stringify(json.parse(deep)?), deep)?
    expect_json_err("[" + deep + "]")?
    #Ok(())
}

fn test_json_unicode_runs_and_duplicate_keys() {
    let doc = json.parse("\{\"é\":1,\"b\":2,\"\\u00e9\":3}")?
    testing.assert_eq(json.stringify(doc), "\{\"é\":3,\"b\":2}")?
    let raw = str.repeat("é🙂\0\t\"\\日\u{1f}", 10000)
    let encoded = json.stringify(json.str_val(raw))
    testing.assert_eq(json.as_str(json.parse(encoded)?) ?? "", raw)?
    let limits = json.parse("\"\\u0000\\uD7FF\\uE000\\uD800\\uDC00\\uDBFF\\uDFFF\"")?
    testing.assert_eq(json.as_str(limits) ?? "", "\0\u{d7ff}\u{e000}\u{10000}\u{10ffff}")?
    #Ok(())
}

fn test_json_wide_object() {
    let mut fields = Vec.new[Str]()
    for i in 0..4096 { fields.push("\"key{i}\":{i}") }
    let wire = "\{" + str.join(fields, ",") + "}"
    let value = json.parse(wire)?
    testing.assert_eq(json.len(value), 4096)?
    testing.assert_eq(json.stringify(value), wire)?
    #Ok(())
}

fn test_json_number_edge_cases() {
    // Leading fractional zeros must not burn significant-digit precision.
    let tiny = json.parse("0.000000000000000000001")?
    let tiny_f = json.as_float(tiny) ?? 0.0
    testing.assert(tiny_f > 0.5e-21 and tiny_f < 1.5e-21)?

    // Excess integer digits paired with a negative exponent must not overflow mantissa.
    let scaled = json.parse("10000000000000000000000000e-25")?
    let scaled_f = json.as_float(scaled) ?? 0.0
    testing.assert(scaled_f > 0.999999 and scaled_f < 1.000001)?

    // Large valid exponents and overflow rejection.
    let small = json.parse("1e-300")?
    testing.assert((json.as_float(small) ?? 0.0) > 0.0)?
    let huge = json.parse("1e308")?
    testing.assert((json.as_float(huge) ?? 0.0) > 1e307)?
    expect_json_err("1e309")?
    expect_json_err("-1e309")?

    // Non-finite floats serialize to `null` per RFC 8259.
    let inf = 1.0 / 0.0
    let nan = 0.0 / 0.0
    testing.assert_eq(json.stringify(json.float_val(inf)), "null")?
    testing.assert_eq(json.stringify(json.float_val(nan)), "null")?

    // `stringify_pretty` with indent == 0 matches compact `stringify`.
    let doc = json.parse_bytes(b"{\"a\":[1,2],\"b\":true}")?
    testing.assert_eq(json.stringify_pretty(doc, 0), json.stringify(doc))?
    #Ok(())
}

fn expect_json_bytes_err(input: Array[u8]) -> [#Ok(()) | #Fail(Str)] {
    let res: ParseResult = json.parse_bytes(input)
    match res {
        #JsonError(_) => #Ok(())
        #Ok(v) => testing.fail("expected JSON bytes parse error, got " + json.stringify(v))
    }
}

fn test_json_invalid_utf8_and_bulk_escaping() {
    // Invalid UTF-8 rejected in both unescaped fast path and escaped slow path.
    expect_json_bytes_err(b"\"\xFF\"")?
    expect_json_bytes_err(b"\"\\n\xFF\"")?

    // Long string with contiguous unescaped runs around quotes, backslashes, and control bytes.
    let long_run = str.repeat("abcdefghij", 16)
    let raw = long_run + "\"\\" + long_run + "\n\t" + long_run
    let encoded = json.stringify(json.str_val(raw))
    let decoded = json.parse(encoded)?
    testing.assert_eq(json.as_str(decoded) ?? "", raw)?
    #Ok(())
}

fn test_json_fbip_and_metadata() {
    // Pre-sized unique array updates in place with zero heap allocations (FBIP).
    let mut arr = json.array_val(Vec.with_capacity[Json](16))
    let arr_stats = testing.rc_stats(fn() {
        for i in 0..8 {
            let _ = json.push(mut arr, json.int_val(i))
        }
    })
    testing.assert_eq(json.len(arr), 8)?
    testing.assert_eq(json.as_int(json.get_index(arr, 7) ?? json.null_val()) ?? -1, 7)?
    testing.assert_eq(arr_stats.allocs, 0)?
    testing.assert(arr_stats.fbip_reuses >= 8)?

    // Pre-sized unique object updates and inserts reuse the backing `Vec` array in place (FBIP).
    // Note: `Slot[(Str, Json)]` is 40B (> 32B), so each of the 3 `Slot(#Some(...))` values boxes
    // once (`allocs == 3`), while the backing array performs zero clones/reallocations (`fbip_reuses >= 3`).
    let mut obj = json.object_val(Vec.with_capacity[(Str, Json)](8))
    let obj_stats = testing.rc_stats(fn() {
        let _ = json.set(mut obj, "a", json.int_val(1))
        let _ = json.set(mut obj, "b", json.int_val(2))
        let _ = json.set(mut obj, "a", json.int_val(42))
    })
    testing.assert_eq(json.len(obj), 2)?
    testing.assert_eq(json.as_int(json.get(obj, "a") ?? json.null_val()) ?? 0, 42)?
    testing.assert_eq(obj_stats.allocs, 3)?
    testing.assert(obj_stats.fbip_reuses >= 3)?

    // Documentation metadata is preserved on public types, aliases, and functions.
    testing.assert(meta.info[Json]().doc != null)?
    testing.assert(meta.info[ParseResult]().doc != null)?
    testing.assert(meta.doc(parse) != null)?
    testing.assert(meta.doc(stringify) != null)?
    #Ok(())
}

