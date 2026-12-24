use std::{io, meta}

alias WireResult[T] = [#Ok(T) | #WireError(Str)]

fn pack[T](value: T) -> WireResult[Buffer] {
    meta.dispatch[T](value, {
        bool: pack_bool,
        u32: pack_u32,
        record: pack_record,
        otherwise: pack_unsupported,
    })
}

fn pack_bool(b: Bool) -> WireResult[Buffer] {
    #Ok(Buffer.from(if b { b"\x01" } else { b"\x00" }))
}

fn pack_u32(n: u32) -> WireResult[Buffer] {
    let mut buf = Buffer.with_capacity(4)
    buf.write_u32_be(n)
    #Ok(buf)
}

fn pack_field[F](name: Str, index: usize, value: F) -> WireResult[Buffer] {
    let _ = name
    let _ = index
    pack[F](value)
}

fn pack_record[T](rec: T) -> WireResult[Buffer] {
    let parts = meta.try_map_fields[Buffer](rec, pack_field)
    let mut out = Buffer.with_capacity(16)
    for part in parts { out.append(part) }
    #Ok(out)
}

fn pack_unsupported[T](_: T) -> WireResult[Buffer] {
    #WireError("unsupported wire type")
}

effect fn main() {
    let id: u32 = 513
    let ok = pack({ active: true, id: id })?
    io.println("len={ok.len()} flag={ok[0]} id={ok.read_u32_be(1)?}")
    #Ok(())
}
