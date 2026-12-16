// @error E_TYPE_MISMATCH
type Profile = { name: Str, nick: Str? }

fn bad_field_write(mut p: Profile) -> Str {
    if p.nick != null {
        p.nick = null
        let s: Str = p.nick
        s
    } else {
        p.name
    }
}

effect fn main() {
    let mut p = Profile { name: "Ada", nick: "ada" }
    let _ = bad_field_write(mut p)
}
