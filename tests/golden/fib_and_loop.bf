//! Golden IR snapshot test: arithmetic, widening, recursion, and control flow.

/// Computes Fibonacci recursively (pure).
fn fib(n: Int) -> Int {
    if n <= 1 {
        n
    } else {
        fib(n - 1) + fib(n - 2)
    }
}

/// Computes sum of 1..=n using a `while` loop with SSA block parameters.
fn sum_to(n: Int) -> Int {
    let mut i = 1
    let mut acc = 0
    while i <= n {
        acc = acc + i
        i = i + 1
    }
    acc
}

effect fn main() {
    io.println(fib(10))
    io.println(sum_to(10))
}
