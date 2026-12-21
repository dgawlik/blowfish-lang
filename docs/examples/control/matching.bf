use std::io

const ZERO: Int = 0

type Point = { x: Int, y: Int }

fn describe_point(p: Point) -> Str {
    match p {
        Point { x: ZERO, y: ZERO } => "origin"
        Point { x, y } if x == y => "diagonal ({x})"
        Point { x: 0, y } => "y-axis ({y})"
        Point { x, .. } => "x={x}"
    }
}

fn describe_triple(arr: [Int; 3]) -> Str {
    match arr {
        [0, 0, 0] => "all zero"
        [first, ..rest] if first < 0 => "neg {first} + {rest.len()} more"
        [a, b, c] => "{a}+{b}+{c}={a + b + c}"
    }
}

fn narrow_error(res: [#Ok(Int) | #Empty | #Bad(Str)]) -> [#Ok(Int) | #Bad(Str)] {
    match res {
        #Empty => #Ok(0)
        other => other
    }
}

effect fn main() {
    io.println(describe_point(Point { x: 0, y: 0 }))
    io.println(describe_point(Point { x: 5, y: 5 }))
    io.println(describe_triple([-2, 3, 4]))
    io.println(describe_triple([1, 2, 3]))
    io.println(narrow_error(#Empty))
}
