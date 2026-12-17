// @error E_POLY_RECURSION
fn grow[const N: usize](arr: [Int; N]) -> Int {
    if N > 10 {
        0
    } else {
        grow([0; N + 1])
    }
}

fn main() -> Int {
    grow([1, 2])
}
