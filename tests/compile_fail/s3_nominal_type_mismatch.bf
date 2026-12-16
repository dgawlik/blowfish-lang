// @error E_TYPE_MISMATCH
type User = { id: Int, name: Str }
type Admin = { id: Int, name: Str }

fn take_user(u: User) -> Int { u.id }

effect fn main() {
    let a = Admin { id: 1, name: "root" }
    let _ = take_user(a)
}
