use std::io
use framed
use framed::{ToWire, FromWire}

opaque type Switch = Bool

impl ToWire for Switch {
    fn pack(self) -> Bytes {
        if self.inner() { b"Y" } else { b"N" }
    }
}

impl FromWire for Switch {
    fn unpack(data: Bytes) -> [#Ok(Self) | #FrameError(Str)] {
        if data == b"Y" { return #Ok(Switch(true)) }
        if data == b"N" { return #Ok(Switch(false)) }
        #FrameError("expected Y or N")
    }
}

effect fn main() {
    io.println(framed.to_value(Switch(true)))
    match framed.from_value[Switch](b"N") {
        #Ok(setting) => io.println(setting.inner())
        #FrameError(message) => io.println(message)
    }
}
