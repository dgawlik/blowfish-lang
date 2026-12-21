use std::io

type Station = { name: Str, elevation: Int }
type Operator = { name: Str, active: Bool }

fn caption[r](item: { name: Str, ..r }) -> Str {
    "Name: {item.name}"
}

fn with_tag[r \ {tag}](item: { ..r }, tag: Str) -> { tag: Str, ..r } {
    { ..item, tag: tag }
}

effect fn main() {
    io.println(caption(Station { name: "Peak", elevation: 900 }))
    io.println(caption(Operator { name: "Ada", active: true }))

    let tagged = with_tag({ host: "localhost", port: 8080 }, "dev")
    io.println("{tagged.host}:{tagged.port} [{tagged.tag}]")

    let mut pair = ("Oslo", 7)
    pair.1 = 9
    io.println("{pair.0} -> {pair.1}")
}
