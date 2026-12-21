use std::io

type StationId = Int
type Reading = { station: StationId, value: Int, note?: Str }
type Summary = { label: Str }

impl From[Reading] for Summary {
    fn from(r: Reading) -> Summary {
        let extra = r.note ?? "ok"
        Summary { label: "S{r.station.inner()}={r.value} ({extra})" }
    }
}

effect fn main() {
    let base = Reading { station: StationId(7), value: 18 }
    let revised = Reading { ..base, value: 21, note: "calibrated" }
    let s1 = Summary.from(base)
    let s2 = revised.to[Summary]()
    io.println(s1.label)
    io.println(s2.label)
}
