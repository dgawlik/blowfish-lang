//! Example of a positional binary codec outside the standard library.
//! Each record has a header length and one u32 end offset per field, then field data.
//! The schema supplies the field count. Offsets are relative to the record.
use std::meta

pub alias Result[T] = [#Ok(T) | #FrameError(Str)]

pub interface ToWire {
    fn pack(self) -> Bytes
}

pub interface FromWire {
    fn unpack(raw: Bytes) -> [#Ok(Self) | #FrameError(Str)]
}

pub fn to_value[T](value: T) -> Result[Bytes] {
    meta.project[Bytes](value)
}

pub fn from_value[T](value: Bytes) -> Result[T] {
    meta.construct[T](value)
}

fn encode_u64(value: u64) -> Result[Bytes] {
    let mut out = Bytes.with_capacity(8)
    out.write_u64_le(value)
    #Ok(out)
}

fn decode_u64(value: Bytes) -> Result[u64] {
    if value.len() != 8 { return #FrameError("expected eight bytes") }
    match value.read_u64_le(0) {
        #Ok(n) => #Ok(n)
        #OutOfBounds => #FrameError("invalid u64")
    }
}

fn encode_str(value: Str) -> Result[Bytes] { #Ok(Bytes.from(value)) }

fn decode_str(value: Bytes) -> Result[Str] {
    match Str.from_utf8(value) {
        #Ok(text) => #Ok(text)
        #InvalidUtf8(_) => #FrameError("invalid text")
    }
}

fn encode_record(fields: Vec[(Str, Bytes)]) -> Result[Bytes] {
    let mut end = (fields.len() + 1) * 4
    let mut out = Bytes.with_capacity(end)
    match end.try_to_u32() {
        #Ok(n) => out.write_u32_le(n)
        #Overflow => { return #FrameError("header too large") }
    }
    for (_, data) in fields {
        end = end + data.len()
        match end.try_to_u32() {
            #Ok(n) => out.write_u32_le(n)
            #Overflow => { return #FrameError("record too large") }
        }
    }
    for (_, data) in fields { out.append(data) }
    #Ok(out)
}

fn offset(value: Bytes, index: usize) -> Result[usize] {
    match value.read_u32_le(index * 4) {
        #Ok(n) => {
            let end: usize = n
            #Ok(end)
        }
        #OutOfBounds => #FrameError("short header")
    }
}

// Check the whole offset table before exposing any views of this record.
fn check_record(value: Bytes, count: usize) -> Result[()] {
    let mut start = (count + 1) * 4
    if offset(value, 0)? != start { return #FrameError("wrong schema") }
    for i in 0..count {
        let end = offset(value, i + 1)?
        if end < start or end > value.len() { return #FrameError("invalid offset") }
        start = end
    }
    if start != value.len() { return #FrameError("trailing data") }
    #Ok(())
}

fn decode_field[T](value: Bytes, name: Str, index: usize, optional: Bool) -> Result[T] {
    let _ = optional
    let start = offset(value, index)?
    let end = offset(value, index + 1)?
    match value.slice(start..end) {
        #Ok(data) => from_value[T](data)
        #OutOfBounds => #FrameError("invalid field {name}")
    }
}
