use std::io

type Pair[T] = { first: T, second: T }

fn first[T](pair: Pair[T]) -> T { pair.first }

effect fn main() {
    let cities = Pair { first: "Oslo", second: "Riga" }
    let counts = Pair { first: 3, second: 7 }
    io.println(first(cities))
    io.println(first[Int](counts))
}
