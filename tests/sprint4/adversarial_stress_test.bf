use std::testing
use std::collections::Vec

const IMMORTAL_WORDS: [Str; 6] = ["alpha", "beta", "gamma", "delta", "epsilon", "zeta"]
const IMMORTAL_TABLE: [[Int; 4]; 4] = [
    [1, 2, 3, 4],
    [5, 6, 7, 8],
    [9, 10, 11, 12],
    [13, 14, 15, 16],
]

type Pipeline[const N: usize] = {
    name: Str,
    weights: [Int; N],
    transform: fn(Int) -> Int,
}

fn compose(f: fn(Int) -> Int, g: fn(Int) -> Int) -> fn(Int) -> Int {
    fn(x: Int) -> Int { f(g(x)) }
}

fn apply_all[const N: usize](vals: [Int; N], funcs: Vec[(fn(Int) -> Int)?]) -> [Int; N] {
    let mut cur = vals
    for opt_f in funcs {
        if opt_f != null {
            cur = cur.map(opt_f)
        }
    }
    cur
}

effect fn test_adversarial_closure_chain_and_nullable_fn_rc() {
    let stats = testing.rc_stats(fn() {
        // Build a 20-deep composed closure chain capturing heap Strings + boxed arrays!
        let mut f: fn(Int) -> Int = fn(x) { x }
        for i in 0..20 {
            let tag = "layer-" + i.to_str()
            let weights: [Int; 8] = [i; 8]
            let prev = f
            f = fn(x: Int) -> Int {
                prev(x) + weights[i.trunc_to_usize() % 8] + tag.len().trunc_to_int()
            }
        }
        let result = f(1)
        let _ = result

        // Vec of `Fn?` mixing `null`, capturing closures, and first-class named functions
        let mut stages = Vec.new[(fn(Int) -> Int)?]()
        stages.push(null)
        for k in 1..6 {
            let label = "k=" + k.to_str()
            let boxed: [Str; 5] = [label; 5]
            stages.push(fn(v: Int) -> Int { v + boxed[0].len().trunc_to_int() })
            stages.push(null)
        }
        let seed: [Int; 8] = [10; 8]
        let out = apply_all(seed, stages)
        let _ = out[7]
    })
    testing.assert_eq(stats.live_bytes, 0)?
    testing.assert_eq(stats.allocs, stats.frees)?
    testing.assert_eq(stats.sidecars_alloc, stats.sidecars_freed)?
    #Ok(())
}

effect fn test_adversarial_boxed_arrays_cow_and_rodata_mix() {
    let stats = testing.rc_stats(fn() {
        // Mix immortal `.rodata` arrays with heap-allocated strings & CoW clones in loops
        let mut words = IMMORTAL_WORDS
        let snap1 = words
        for i in 0..6 {
            words[i] = words[i] + "-" + i.to_str()
        }
        let _ = snap1[0]
        let _ = words[5]

        // Map over boxed array of strings -> produces another boxed array of strings!
        let prefixed = words.map(fn(w: Str) -> Str { "[" + w + "]" })
        let filtered = prefixed.filter(fn(s: Str) -> Bool { s.len() > 6 })
        let joined = filtered.fold("", fn(acc: Str, s: Str) -> Str { acc + s })
        let _ = joined.len()

        // Nested 3D-like mutation: Vec of Pipelines holding boxed arrays + capturing closures
        let mut pipes = Vec.new[Pipeline[6]]()
        for p in 0..5 {
            let bump = p * 10
            let pname = "pipe-" + p.to_str()
            pipes.push(Pipeline {
                name: pname,
                weights: [p; 6],
                transform: fn(x: Int) -> Int { x + bump },
            })
        }
        let pipes_snap = pipes
        pipes[2].weights[4] = 999
        let v_mut = pipes[2].transform(pipes[2].weights[4])
        let v_orig = pipes_snap[2].transform(pipes_snap[2].weights[4])
        let _ = v_mut + v_orig

        // Composed closures + `.rodata` 2D table iteration
        let c = compose(fn(x) { x * 2 }, fn(x) { x + 3 })
        let mut table_sum = 0
        for row in IMMORTAL_TABLE {
            for cell in row {
                table_sum = table_sum + c(cell)
            }
        }
        let _ = table_sum
    })
    testing.assert_eq(stats.live_bytes, 0)?
    testing.assert_eq(stats.allocs, stats.frees)?
    testing.assert_eq(stats.sidecars_alloc, stats.sidecars_freed)?

    // Immortal `.rodata` untouched after all mutations!
    testing.assert_eq(IMMORTAL_WORDS[0], "alpha")?
    testing.assert_eq(IMMORTAL_WORDS[5], "zeta")?
    testing.assert_eq(IMMORTAL_TABLE[3][3], 16)?
    #Ok(())
}
