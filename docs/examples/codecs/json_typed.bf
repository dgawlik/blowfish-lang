use std::{io, json}

type Station = { name: Str, degrees: f64, note?: Str }
type Status = [#Calm | #Frost(Int)]
type Report = { station: Station, status: Status, samples: Vec[u8] }

effect fn main() {
    let raw = b"{\"station\":{\"name\":\"Oslo\",\"degrees\":7.5,\"extra\":1},\"status\":{\"Frost\":-3},\"samples\":[10,20]}"
    let report = json.decode_bytes[Report](raw)?
    io.println("{report.station.name}: {report.station.degrees} note={report.station.note ?? "none"}")
    io.println(json.try_encode(report)?)

    // Invalid width is caught with a field-scoped error message:
    let bad = json.decode_bytes[{ id: u8 }](b"{\"id\":300}")
    match bad {
        #Ok(_) => io.println("unexpected")
        #JsonError(msg) => io.println("error: {msg}")
    }
    #Ok(())
}
