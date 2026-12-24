use std::testing
use std::collections::Vec

type BoxedHolder = {
    label: Str,
    arr: [Int; 8],
}

type Cell = {
    x: Int,
    tag: Str,
}

fn pass_large_page(page: [u8; 4096], idx: usize) -> u8 {
    page[idx]
}

fn split_head[T, const N: usize](arr: [T; N + 1]) -> (T, [T; N]) {
    let [head, ..tail] = arr
    (head, tail)
}

effect fn test_array_inline_vs_boxed_boundaries() {
    // <= 32B stack-inline boundary: [u8; 32], [Int; 4], [i128; 2], [Int; 0], [Str; 0]
    let mut b32: [u8; 32] = [7; 32]
    b32[0] = 1
    b32[31] = 255
    testing.assert_eq(b32.len(), 32)?
    testing.assert_eq(b32[0], 1)?
    testing.assert_eq(b32[15], 7)?
    testing.assert_eq(b32[31], 255)?

    let mut i128_inline: [i128; 2] = [100, 200]
    i128_inline[1] = 300
    testing.assert_eq(i128_inline[0], 100)?
    testing.assert_eq(i128_inline[1], 300)?

    let empty_str: [Str; 0] = []
    testing.assert(empty_str.is_empty())?
    testing.assert_eq(empty_str.len(), 0)?
    testing.assert(empty_str.get(0) == null)?

    // > 32B heap-boxed boundary: [u8; 33], [u8; 4096], [Int; 5], [i128; 3], [Str; 16]
    let mut b33: [u8; 33] = [9; 33]
    b33[32] = 42
    testing.assert_eq(b33[0], 9)?
    testing.assert_eq(b33[32], 42)?

    let mut i128_boxed: [i128; 3] = [1, 2, 3]
    i128_boxed[2] = 999
    testing.assert_eq(i128_boxed[0], 1)?
    testing.assert_eq(i128_boxed[2], 999)?

    let mut strs: [Str; 16] = ["init"; 16]
    strs[0] = "hello" + " world"
    strs[15] = "tail-" + (15).to_str()
    testing.assert_eq(strs[0], "hello world")?
    testing.assert_eq(strs[7], "init")?
    testing.assert_eq(strs[15], "tail-15")?
    #Ok(())
}

effect fn test_repeat_single_eval_and_o1_cow() {
    // Repeat literal `[expr; N]` MUST evaluate `expr` strictly ONCE!
    let mut calls = 0
    let arr: [Int; 10] = [{ calls = calls + 1; 42 }; 10]
    testing.assert_eq(calls, 1)?
    testing.assert_eq(arr[0], 42)?
    testing.assert_eq(arr[9], 42)?

    // O(1) pass-by-value on `[u8; 4096]`: passing it 50 times allocates ZERO extra buffers!
    let page: [u8; 4096] = [123; 4096]
    let pass_stats = testing.rc_stats(fn() {
        let mut sum: Int = 0
        for i in 0..50 {
            sum = sum + pass_large_page(page, i)
        }
        let _ = sum
    })
    testing.assert_eq(pass_stats.allocs, 0)?
    testing.assert_eq(pass_stats.frees, 0)?
    testing.assert_eq(pass_stats.live_bytes, 0)?
    testing.assert_eq(page[0], 123)?

    // Unique in-place mutation vs shared CoW clone on boxed arrays of RC strings
    let mut a: [Str; 8] = ["base" + "_val"; 8]
    let snap = a
    a[2] = "changed" + "!"
    testing.assert_eq(snap[2], "base_val")?
    testing.assert_eq(a[2], "changed!")?
    testing.assert_eq(a[0], "base_val")?
    testing.assert_eq(snap[0], "base_val")?
    #Ok(())
}

effect fn test_nested_mixed_places_and_slicing() {
    // `mat[i][j] = v`
    let mut mat: [[Int; 5]; 5] = [[0; 5]; 5]
    let mat_snap = mat
    mat[2][3] = 777
    testing.assert_eq(mat[2][3], 777)?
    testing.assert_eq(mat_snap[2][3], 0)?

    // `s.arr[i] = v`
    let mut h = BoxedHolder { label: "buf" + "1", arr: [1; 8] }
    let h_snap = h
    h.arr[7] = 99
    testing.assert_eq(h.arr[7], 99)?
    testing.assert_eq(h_snap.arr[7], 1)?

    // `arr[i].f = v`
    let mut cells: [Cell; 4] = [Cell { x: 1, tag: "a" + "0" }; 4]
    let cells_snap = cells
    cells[3].x = 55
    cells[3].tag = "updated" + "!"
    testing.assert_eq(cells[3].x, 55)?
    testing.assert_eq(cells[3].tag, "updated!")?
    testing.assert_eq(cells_snap[3].x, 1)?
    testing.assert_eq(cells_snap[3].tag, "a0")?

    // `vec[i][j] = v`
    let mut v = Vec.new[[Int; 6]]()
    v.push([10; 6])
    v.push([20; 6])
    v[1][4] = 888
    testing.assert_eq(v[0][4], 10)?
    testing.assert_eq(v[1][4], 888)?

    // `.get()` / `.try_get()` / `Bytes.from([u8; N])`
    let inline_b: [u8; 4] = [65, 66, 67, 68]
    testing.assert_eq(inline_b.get(2) ?? 0, 67)?
    testing.assert(inline_b.get(4) == null)?
    let tg_ok = inline_b.try_get(1)
    let tg_err = inline_b.try_get(10)
    testing.assert(match tg_ok { #Ok(v) => v == 66, #OutOfBounds => false })?
    testing.assert(match tg_err { #Ok(_) => false, #OutOfBounds => true })?

    let bytes_inline = Array.from(inline_b)
    testing.assert_eq(Str.from_utf8(bytes_inline)?, "ABCD")?

    let boxed_b: [u8; 64] = [90; 64]
    let bytes_boxed = Array.from(boxed_b)
    testing.assert_eq(bytes_boxed.len(), 64)?
    testing.assert_eq(bytes_boxed[63], 90)?

    let empty_b: [u8; 0] = []
    let bytes_empty = Array.from(empty_b)
    testing.assert_eq(bytes_empty.len(), 0)?

    // Pattern rest slicing `[head, ..tail]` on boxed `[Int; 10]` and boxed `[Str; 6]`
    let big: [Int; 10] = [10, 20, 30, 40, 50, 60, 70, 80, 90, 100]
    let (h1, t1) = split_head(big)
    testing.assert_eq(h1, 10)?
    testing.assert_eq(t1.len(), 9)?
    testing.assert_eq(t1[0], 20)?
    testing.assert_eq(t1[8], 100)?

    let big_s: [Str; 7] = ["s0" + "!", "s1" + "!", "s2" + "!", "s3" + "!", "s4" + "!", "s5" + "!", "s6" + "!"]
    let [first_s, second_s, ..rest_s] = big_s
    testing.assert_eq(first_s, "s0!")?
    testing.assert_eq(second_s, "s1!")?
    testing.assert_eq(rest_s.len(), 5)?
    testing.assert_eq(rest_s[0], "s2!")?
    testing.assert_eq(rest_s[4], "s6!")?
    #Ok(())
}

effect fn test_array_bounds_trap_exit_101() {
    testing.expect_exit(101, effect fn() {
        let a: [Int; 3] = [1, 2, 3]
        let idx: usize = 3
        let _ = a[idx]
    })?
    testing.expect_exit(101, effect fn() {
        let b: [Int; 10] = [5; 10]
        let idx: usize = 10
        let _ = b[idx]
    })?
    testing.expect_exit(101, effect fn() {
        let mut c: [Int; 10] = [5; 10]
        let idx: usize = 12
        c[idx] = 9
    })?
    #Ok(())
}
