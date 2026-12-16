// @error E_ROW_LACKS
fn add_tag[r \ {tag}](x: { ..r }) -> { tag: Str, ..r } {
    { ..x, tag: "v1" }
}

effect fn main() {
    let _ = add_tag({ tag: "already_here", x: 1 })
}
