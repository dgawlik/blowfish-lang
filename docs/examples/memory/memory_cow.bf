use std::io

effect fn main() {
    let mut items = Vec.with_capacity[Int](4)
    items.push(10)
    items.push(20)

    let snapshot = items         // O(1) dup (no copy)
    items.push(30)               // CoW-clones `items`; `snapshot` stays [10, 20]

    io.println("snapshot={snapshot} items={items}")
}
