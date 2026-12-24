use std::{meta, testing}

alias Item = { active: Bool, id: Int, label: Str }

fn describe[T](name: Str, index: usize, value: T) -> Str {
    let _ = value
    let kind = meta.kind[T]()
    "{index}.{name}={kind}"
}

fn copy_field[T](source: Item, name: Str, index: usize, optional: Bool) -> T {
    let _ = name
    let _ = index
    let _ = optional
    meta.dispatch[T](source, { bool: get_active, i64: get_id, str: get_label })
}

fn get_active(source: Item) -> Bool { source.active }
fn get_id(source: Item) -> Int { source.id }
fn get_label(source: Item) -> Str { source.label }

fn test_reflection_without_formats() {
    let row: Item = { label: "Oslo", active: true, id: 21 }
    let fields = meta.map_fields[Str](row, describe)
    testing.assert_eq(fields.len(), meta.arity[Item]())?
    testing.assert_eq(fields[0], "0.active=bool")?
    testing.assert_eq(fields[1], "1.id=i64")?
    testing.assert_eq(fields[2], "2.label=str")?
    testing.assert_eq(meta.field[Str](row, "label"), "Oslo")?
    let copy = meta.build_fields[Item](row, copy_field)
    testing.assert_eq(copy, row)?
    #Ok(())
}

// A visitor can choose its result independently of the enclosing function.
fn score_bool(value: Bool) -> Int { if value { 1 } else { 0 } }
fn score_int(value: Int) -> Int { value }
fn skip[T](value: T) -> Int {
    let _ = value
    0
}

fn score[T](sum: Int, name: Str, index: usize, value: T) -> Int {
    let _ = name
    let _ = index
    sum + meta.dispatch[T, Int](value, { bool: score_bool, i64: score_int, otherwise: skip })
}

fn counted(mut count: Int) -> Item {
    count = count + 1
    { label: "fish", active: true, id: 41 }
}

fn test_static_fold() {
    let mut count = 0
    for i in 0..1024 {
        let n = meta.fold_fields[Int](counted(mut count), 0, score)
        testing.assert_eq(n, 42)?
    }
    testing.assert_eq(count, 1024)?
    #Ok(())
}

fn inspect[T](name: Str, index: usize, value: T) -> [#Ok(Str) | #Invalid(usize)] {
    let _ = value
    if index == 1 { return #Invalid(index) }
    #Ok("ok-{name}")
}

fn validate(row: Item) -> [#Ok(Array[Str]) | #Invalid(usize)] {
    #Ok(meta.try_map_fields[Str](row, inspect))
}

fn test_early_return_keeps_original() {
    for i in 0..256 {
        let row: Item = { active: true, label: "row-{i}", id: 1 }
        match validate(row) {
            #Invalid(n) => testing.assert_eq(n, 1)?
            #Ok(_) => { return testing.fail("expected early return") }
        }
        testing.assert_eq(row.label, "row-{i}")?
    }
    #Ok(())
}

fn tuple_kind[T](index: usize, value: T) -> Str {
    let _ = value
    let kind = meta.kind[T]()
    "{index}.{kind}"
}

fn test_tuple_and_array() {
    let kinds = meta.map_tuple[Str]((1, "hi", false), tuple_kind)
    testing.assert_eq(kinds[0], "0.i64")?
    testing.assert_eq(kinds[1], "1.str")?
    testing.assert_eq(kinds[2], "2.bool")?
    testing.assert_eq(meta.arity[[Int; 8]](), 8)?
    #Ok(())
}

alias Event = [#Idle | #Text(Str) | #Pair(Int, Bool)]

fn explain[T](tag: Str, value: T) -> Str {
    let _ = value
    let kind = meta.kind[T]()
    "{tag} has {kind}"
}

fn event_kind(event: Event) -> Str {
    meta.visit_variant[Str](event, explain)
}

fn test_variant_visitor() {
    testing.assert_eq(event_kind(#Idle), "Idle has unit")?
    testing.assert_eq(event_kind(#Text("ok")), "Text has str")?
    testing.assert_eq(event_kind(#Pair(1, true)), "Pair has tuple")?
    testing.assert_eq(meta.arity[Event](), 3)?
    let tags = meta.tag_names[Event]()
    testing.assert_eq(tags[0], "Idle")?
    testing.assert_eq(tags[1], "Pair")?
    testing.assert_eq(tags[2], "Text")?
    #Ok(())
}

type Station = { id: Int, name: Str }

fn test_nominal_fields() {
    let station = Station { name: "Oslo", id: 5 }
    let names = meta.field_names[Station]()
    let fields = meta.map_fields[Str](station, describe)
    testing.assert_eq(meta.field_count[Station](), 2)?
    testing.assert_eq(meta.field[Str](station, "name"), "Oslo")?
    testing.assert_eq(fields.len(), names.len())?
    testing.assert_eq(names[1], "name")?
    #Ok(())
}

type UserId = Int

fn take_number(value: Int) -> Int { value }

fn test_newtype_and_tuple_builders() {
    let user = meta.build_inner[UserId](42, take_number)
    testing.assert_eq(meta.visit_inner[Int](user, take_number), 42)?
    let pair = meta.build_tuple[(Int, Int)](7, indexed_number)
    testing.assert_eq(pair, (7, 8))?
    #Ok(())
}

fn indexed_number(base: Int, index: usize) -> Int {
    if index == 0 { base } else { base + 1 }
}

alias Action = [#Pause | #Resume]

fn no_payload(source: Str) { let _ = source }
fn unknown_action(source: Str) -> Action {
    let _ = source
    #Pause
}

fn test_variant_builder() {
    let action = meta.build_variant[Action]("ui", "Resume", no_payload, unknown_action)
    let fallback = meta.build_variant[Action]("ui", "invalid", no_payload, unknown_action)
    let resumed: Action = #Resume
    let paused: Action = #Pause
    testing.assert_eq(action, resumed)?
    testing.assert_eq(fallback, paused)?
    #Ok(())
}

fn inspect_array[T, const N: usize](items: [T; N]) -> usize {
    let _ = items
    N
}

fn dimensions[T](data: T) -> usize {
    meta.dispatch[T](data, { array: inspect_array })
}

fn test_specialization_lengths() {
    testing.assert_eq(dimensions([true, false]), 2)?
    testing.assert_eq(dimensions([7, 7, 7]), 3)?
    #Ok(())
}
