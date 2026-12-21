use std::io

type Pair[T] = { first: T, second: T }

fn first[T](p: Pair[T]) -> T { p.first }

fn sum_array[const N: usize](values: [Int; N]) -> Int {
    let mut total = 0
    for v in values { total = total + v }
    total
}

effect fn main() {
    let cities = Pair { first: "Oslo", second: "Riga" }
    let counts = Pair { first: 3, second: 7 }
    io.println("{first(cities)} {first[Int](counts)}")
    io.println("sum2={sum_array([3, 4])} sum5={sum_array([2; 5])}")
}
