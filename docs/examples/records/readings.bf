use std::io

type StationId = Int
alias Tenths = Int
type Reading = { station: StationId, value: Tenths }

fn adjust(reading: Reading, correction: Tenths) -> Reading {
    Reading { ..reading, value: reading.value + correction }
}

effect fn main() {
    let original = Reading { station: StationId(7), value: 181 }
    let revised = adjust(original, -2)
    io.println("Station {revised.station.inner()}")
    io.println("{original.value} becomes {revised.value}")
}
