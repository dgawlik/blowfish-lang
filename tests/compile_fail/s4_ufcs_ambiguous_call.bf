// @error E_AMBIGUOUS_CALL
fn tag_val(x: { a: Int, ..r }) -> Int {
    x.a
}

fn tag_val(x: { b: Int, ..r }) -> Int {
    x.b
}

fn main() -> Int {
    let rec = { a: 1, b: 2 }
    rec.tag_val()
}
