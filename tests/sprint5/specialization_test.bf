use std::testing
interface Rank { fn rank(self) -> Int }
impl[T] Rank for T { fn rank(self) -> Int { 0 } }
impl[r] Rank for { name: Str, ..r } { fn rank(self) -> Int { 1 } }
impl[r] Rank for { name: Str, id: Int, ..r } { fn rank(self) -> Int { 2 } }
type Admin = { name: Str, id: Int }
impl Rank for Admin { fn rank(self) -> Int { 3 } }
fn lexical(r: { name: Str, ..r }) -> Int { 1 }
fn lexical(r: { name: Str, id: Int, ..r }) -> Int { 2 }
fn pair(x: { name: Str, ..r }) -> Int { x.rank() * 10 + x.lexical() }
fn test_order() {
    testing.assert_eq(pair({ name: "Ada" }), 11)?
    testing.assert_eq(pair({ name: "Ada", id: 1 }), 21)?
    testing.assert_eq(pair(Admin { name: "Ada", id: 1 }), 31)?
    testing.assert_eq(true.rank(), 0)?
    #Ok(())
}
interface Combine[A] { fn combine(self, x: A) -> Int }
impl[T,U] Combine[U] for T { fn combine(self, x: U) -> Int { 1 } }
impl[T] Combine[Str] for T { fn combine(self, x: Str) -> Int { 2 } }
impl Combine[Str] for Admin { fn combine(self, x: Str) -> Int { 3 } }
fn test_multi() {
    let a = Admin { name: "B", id: 2 }
    testing.assert_eq(a.combine(false), 1)?
    testing.assert_eq(true.combine("ok"), 2)?
    testing.assert_eq(a.combine("ok"), 3)?
    #Ok(())
}

interface EqualTypes[A] { fn same(self, a: A) -> Bool }
impl[T, U] EqualTypes[U] for T { fn same(self, a: U) -> Bool { false } }
impl[T] EqualTypes[T] for T { fn same(self, a: T) -> Bool { true } }
fn test_repeated_variables() {
    testing.assert(true.same(false))?
    testing.assert(not true.same("abc"))?
    let row = { name: "A", id: 2 }
    testing.assert_eq(row.rank(), 2)?
    #Ok(())
}
interface Get { type Item
    fn get_item(self) -> Self::Item
}
impl[T,r] Get for { value: T, ..r } {
    type Item = T
    fn get_item(self) -> T { self.value }
}
type Container = { value: Int }
impl Get for Container {
    type Item = Int
    fn get_item(self) -> Int { self.value + 1 }
}
fn project[T: Get](v: T) -> T::Item { v.get_item() }
fn test_associated_substitution() {
    testing.assert_eq(project(Container { value: 41 }), 42)?
    testing.assert_eq(project({ value: "hi" }), "hi")?
    #Ok(())
}
