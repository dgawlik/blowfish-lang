use model::{Show, render, Secret, secret}
use std::testing
use std::meta

type Special = { name: Str }
impl Show for Special {
    fn show(self) -> Str { "special" }
}
fn test_across_module() {
    testing.assert_eq(Special { name: "X" }.formatted(), "[special]")?
    testing.assert_eq(render(Special { name: "X" }), "special")?
    testing.assert_eq(render({ name: "Y" }), "Y")?
    testing.assert_eq(secret().show(), "hidden")?
    testing.assert(meta.field_info[Secret]("name") == null)?
    testing.assert_eq(meta.info[Secret]().module, "model")?
    #Ok(())
}
fn test_vtable_stress() {
    let mut list = Vec.with_capacity[dyn Show](2000)
    for i in 0..1000 {
        list.push(Special { name: "X" + i.to_str() })
        list.push(secret())
    }
    let old = list
    list.clear()
    let mut count = 0
    for v in old {
        if v.show() == "special" {
            testing.assert_eq(meta.type_name(v), "Special")?
            count = count + 1
        } else {
            testing.assert_eq(meta.name(v), "Secret")?
        }
    }
    testing.assert_eq(count, 1000)?
    #Ok(())
}
