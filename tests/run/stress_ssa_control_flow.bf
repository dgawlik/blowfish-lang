//! Stress test for Stage 4 SSA block-parameter construction across nested loops,
//! multiple `mut` variables, `break` values, `continue`, `match`, and local shadowing.
// @exit 0
// @stdout 125
// @stdout 288
// @stdout 100
// @stdout 200
// @stdout 300
// @stdout 70

fn ackermann(m: Int, n: Int) -> Int {
    if m == 0 {
        n + 1
    } else if n == 0 {
        ackermann(m - 1, 1)
    } else {
        ackermann(m - 1, ackermann(m, n - 1))
    }
}

fn nested_mut_matrix(rows: Int, cols: Int) -> Int {
    let mut r = 0
    let mut total = 0
    while r < rows {
        let mut c = 0
        let row_sum = loop {
            if c >= cols {
                break total
            }
            // Inner shadowing in same block
            let v = r * 10 + c
            let v = v + 1
            if c == 2 {
                c = c + 1
                continue
            }
            total = total + v
            c = c + 1
        }
        // Verify loop mutated `total` and returned it via `break`
        if row_sum != total {
            panic("SSA loop break mismatch")
        }
        r = r + 1
    }
    total
}

fn match_scalar_stress(x: Int) -> Int {
    match x {
        -1 => 100
        0 => 200
        1 => 300
        other => other * 10
    }
}

effect fn main() {
    io.println(ackermann(3, 4))
    io.println(nested_mut_matrix(4, 5))
    io.println(match_scalar_stress(-1))
    io.println(match_scalar_stress(0))
    io.println(match_scalar_stress(1))
    io.println(match_scalar_stress(7))
}
