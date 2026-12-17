// @error E_CONST_EVAL
const A: usize = B
const B: usize = A

fn main() -> usize {
    A
}
