use std::testing
use std::json
use framed
use framed::{ToWire, FromWire}

alias Sample = { code: u64, name: Str }
alias Envelope = { label: Str, sample: Sample }

fn test_two_independent_codecs() {
    let v: Sample = {code: 42, name: "BF"}
    let bytes = framed.to_value(v)?
    testing.assert_eq(bytes, b"\x0C\x00\x00\x00\x14\x00\x00\x00\x16\x00\x00\x00\x2A\x00\x00\x00\x00\x00\x00\x00BF")?
    testing.assert_eq(framed.from_value[Sample](bytes)?, v)?
    testing.assert_eq(json.encode(v), "\{\"code\":42,\"name\":\"BF\"}")?
    testing.assert_eq(json.decode[Sample](json.encode(v))?, v)?

    // This codec supports the entire unsigned range, independent of JSON.
    let max: u64 = 18446744073709551615
    let nested: Envelope = {label: "Ω", sample: {code: max, name: ""}}
    let encoded = framed.to_value(nested)?
    testing.assert_eq(framed.from_value[Envelope](encoded)?, nested)?
    match json.try_encode(nested) {
        #Ok(_) => testing.fail("expected JSON integer overflow")
        #JsonError(_) => #Ok(())
    }
}

fn test_invalid_frames() {
    let v: Sample = {code: 0, name: "payload"}
    let bytes = framed.to_value(v)?
    for i in 0..bytes.len() {
        let short = bytes.slice(0..i)
        match framed.from_value[Sample](short) {
            #FrameError(_) => ()
            #Ok(_) => { return testing.fail("truncated frame accepted") }
        }
    }
    #Ok(())
}

opaque type PacketId = u64

impl ToWire for PacketId {
    fn pack(self) -> Array[u8] {
        let mut bytes = Buffer.with_capacity(8)
        bytes.write_u64_be(self.inner())
        bytes.to_array()
    }
}

impl FromWire for PacketId {
    fn unpack(raw: Array[u8]) -> [#Ok(Self) | #FrameError(Str)] {
        if raw.len() != 8 { return #FrameError("invalid id length") }
        match Buffer.from(raw).read_u64_be(0) {
            #Ok(n) => #Ok(PacketId(n))
            #OutOfBounds => #FrameError("invalid id")
        }
    }
}

fn test_opaque_codec_override() {
    let bytes = framed.to_value(PacketId(42))?
    testing.assert_eq(bytes, b"\x00\x00\x00\x00\x00\x00\x00\x2A")?
    testing.assert_eq((framed.from_value[PacketId](bytes)?).inner(), 42)?
    #Ok(())
}

fn test_binary_record_stress() {
    for i in 0..1024 {
        let n = i.trunc_to_u64()
        let record: Envelope = { label: "packet-{i}", sample: {code: n, name: "🦀\n{i}"} }
        let bytes = framed.to_value(record)?
        testing.assert_eq(framed.from_value[Envelope](bytes)?, record)?
    }
    #Ok(())
}

fn frame_error(bytes: Array[u8], expected: Str) -> [#Ok(()) | #Fail(Str)] {
    match framed.from_value[Sample](bytes) {
        #FrameError(e) => testing.assert_eq(e, expected)
        #Ok(_) => testing.fail("invalid frame accepted")
    }
}

fn test_binary_invalid_boundaries() {
    frame_error(b"\x08\x00\x00\x00", "wrong schema")?
    frame_error(b"\x0C\x00\x00\x00\x0B\x00\x00\x00\x0C\x00\x00\x00", "invalid offset")?
    frame_error(b"\x0C\x00\x00\x00\xFF\xFF\xFF\xFF\x0C\x00\x00\x00", "invalid offset")?
    frame_error(b"\x0C\x00\x00\x00\x0C\x00\x00\x00\x0C\x00\x00\x00x", "trailing data")?
    frame_error(b"\x0C\x00\x00\x00\x14\x00\x00\x00\x15\x00\x00\x0012345678\xFF", "invalid text")?
    #Ok(())
}
