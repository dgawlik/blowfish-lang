use std::testing

const BASE_LEN: usize = 4
const DOUBLE_LEN: usize = BASE_LEN * 2
const EXPR_LEN: usize = (BASE_LEN + 2) * 2 - 4

// Immortal `.rodata` constants (header == 0, zero runtime heap allocations!)
const GREETING: Str = "hello immortal rodata"
const MAGIC_BYTES: Array[u8] = b"\x89PNG\r\n"
const SMALL_BYTES: [u8; 4] = [1, 2, 3, 4]
const PRIMES: [Int; 5] = [2, 3, 5, 7, 11]
const BIG_ZEROS: [u8; 64] = [0; 64]
const OPT_NONE: Int? = null
const OPT_SOME: Int? = 99

type Point = { x: Int, y: Int }
const ORIGIN: Point = Point { x: 0, y: 0 }

type Config = {
    host: Str,
    port: Int,
    tags: [Str; 2],
}
const DEFAULT_CFG: Config = Config {
    host: "127.0.0.1",
    port: 8080,
    tags: ["prod", "v4"],
}

type Matrix[T, const R: usize, const C: usize] = {
    rows: [[T; C]; R],
}

alias Vec3[T] = [T; 3]
alias SquareGrid[T, const N: usize] = [[T; N]; N]

fn zeros[const N: usize]() -> [Int; N] {
    [0; N]
}

fn fill[T, const N: usize](val: T) -> [T; N] {
    [val; N]
}

fn sum_array[const N: usize](arr: [Int; N]) -> Int {
    let mut total = 0
    for i in 0..N {
        total = total + arr[i]
    }
    total
}

fn prepend[T, const N: usize](head: T, tail: [T; N]) -> [T; N + 1] {
    let mut out = [head; N + 1]
    for i in 0..N {
        out[i + 1] = tail[i]
    }
    out
}

fn concat_arrays[T, const A: usize, const B: usize](a: [T; A], b: [T; B]) -> [T; A + B] {
    let mut out = [a[0]; A + B]
    for i in 0..A {
        out[i] = a[i]
    }
    for j in 0..B {
        out[A + j] = b[j]
    }
    out
}

fn array_len_generic[T, const N: usize](arr: [T; N]) -> usize {
    arr.len()
}

fn Matrix.filled[T, const R: usize, const C: usize](val: T) -> Matrix[T, R, C] {
    Matrix { rows: [[val; C]; R] }
}

fn trace[const N: usize](g: SquareGrid[Int, N]) -> Int {
    let mut acc = 0
    for i in 0..N {
        acc = acc + g[i][i]
    }
    acc
}

effect fn test_const_generics_basic_and_arithmetic() {
    let a = zeros[4]()
    testing.assert_eq(a.len(), 4)?
    testing.assert_eq(sum_array(a), 0)?

    let b = fill[Int, DOUBLE_LEN](3)
    testing.assert_eq(b.len(), 8)?
    testing.assert_eq(sum_array(b), 24)?

    let c: [Int; EXPR_LEN] = fill(5)
    testing.assert_eq(c.len(), 8)?
    testing.assert_eq(sum_array(c), 40)?

    let p = prepend(10, [20, 30, 40])
    testing.assert_eq(p.len(), 4)?
    testing.assert_eq(p[0], 10)?
    testing.assert_eq(p[3], 40)?
    testing.assert_eq(sum_array(p), 100)?

    let joined = concat_arrays([1, 2], [3, 4, 5])
    testing.assert_eq(joined.len(), 5)?
    testing.assert_eq(sum_array(joined), 15)?

    let empty: [Int; 0] = []
    testing.assert_eq(array_len_generic(empty), 0)?
    testing.assert(empty.is_empty())?
    let one = prepend(77, empty)
    testing.assert_eq(one.len(), 1)?
    testing.assert_eq(one[0], 77)?

    // Const-generic nominal type & aliases
    let mut m: Matrix[Int, 2, 3] = Matrix.filled(1)
    m.rows[1][2] = 99
    testing.assert_eq(m.rows[0][0], 1)?
    testing.assert_eq(m.rows[1][2], 99)?

    let v3: Vec3[Int] = [10, 20, 30]
    testing.assert_eq(sum_array(v3), 60)?

    let g: SquareGrid[Int, 3] = [[1, 0, 0], [0, 5, 0], [0, 0, 9]]
    testing.assert_eq(trace(g), 15)?
    #Ok(())
}

effect fn test_rodata_consts_zero_allocs_and_cow() {
    testing.assert_eq(GREETING, "hello immortal rodata")?
    testing.assert_eq(MAGIC_BYTES.len(), 6)?
    testing.assert_eq(MAGIC_BYTES[0], 0x89)?
    testing.assert_eq(SMALL_BYTES[3], 4)?
    testing.assert_eq(PRIMES[4], 11)?
    testing.assert_eq(BIG_ZEROS.len(), 64)?
    testing.assert_eq(BIG_ZEROS[63], 0)?
    testing.assert(OPT_NONE == null)?
    testing.assert_eq(OPT_SOME ?? 0, 99)?
    testing.assert_eq(ORIGIN.x, 0)?
    testing.assert_eq(DEFAULT_CFG.host, "127.0.0.1")?
    testing.assert_eq(DEFAULT_CFG.port, 8080)?
    testing.assert_eq(DEFAULT_CFG.tags[1], "v4")?

    // Reading immortal `.rodata` constants 100 times must incur ZERO runtime heap allocations!
    let stats = testing.rc_stats(fn() {
        let mut sum: usize = 0
        for _ in 0..100 {
            let s = GREETING
            let b = MAGIC_BYTES
            let p = PRIMES
            let z = BIG_ZEROS
            let cfg = DEFAULT_CFG
            sum = sum + s.len() + b.len() + p.len() + z.len() + cfg.host.len()
        }
        let _ = sum
    })
    testing.assert_eq(stats.allocs, 0)?
    testing.assert_eq(stats.frees, 0)?
    testing.assert_eq(stats.live_bytes, 0)?

    // Mutating a local copy of an immortal `.rodata` boxed array triggers CoW without touching `.rodata`!
    let cow_stats = testing.rc_stats(fn() {
        let mut local_copy = BIG_ZEROS
        local_copy[0] = 42
        local_copy[63] = 7
        let _ = local_copy[0]
    })
    testing.assert_eq(cow_stats.live_bytes, 0)?
    testing.assert_eq(cow_stats.allocs, cow_stats.frees)?
    testing.assert_eq(BIG_ZEROS[0], 0)?
    testing.assert_eq(BIG_ZEROS[63], 0)?
    #Ok(())
}
