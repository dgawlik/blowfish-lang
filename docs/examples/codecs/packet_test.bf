use std::testing
use framed

alias Label = { name: Str }

fn test_known_packet() {
    let packet = b"\x08\x00\x00\x00\x0A\x00\x00\x00BF"
    let label: Label = { name: "BF" }
    testing.assert_eq(framed.to_value(label)?, packet)?
    testing.assert_eq(framed.from_value[Label](packet)?, label)?
    #Ok(())
}

fn test_truncated_packet() {
    let short = b"\x08\x00\x00\x00\x0A\x00\x00\x00B"
    match framed.from_value[Label](short) {
        #FrameError(_) => #Ok(())
        #Ok(_) => testing.fail("accepted a truncated packet")
    }
}
