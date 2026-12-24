use std::testing
type State = { grid: Vec[Vec[Int]] }

fn test_move_slot() {
    let stats = testing.rc_stats(fn() {
        let mut state = State { grid: Vec.with_capacity[Vec[Int]](1) }
        state.grid.push(Vec.with_capacity[Int](1000))
        for i in 0..1000 {
            state.grid[0].push(i)
        }
    })
    // 2 backing arrays (`grid` and `grid[0]`) + 1000 capturing `index_modify` closure
    // environments (`i`); zero backing-array clones (every inner push + slot swap reuses in place).
    testing.assert_eq(stats.allocs, 1002)?
    testing.assert_eq(stats.fbip_reuses, 3001)?
    testing.assert_eq(stats.live_bytes, 0)?
    // When the nested update captures nothing, zero heap allocations occur inside the loop.
    let zero_capture = testing.rc_stats(fn() {
        let mut state = State { grid: Vec.with_capacity[Vec[Int]](1) }
        state.grid.push(Vec.with_capacity[Int](1000))
        for _ in 0..1000 {
            state.grid[0].push(42)
        }
    })
    testing.assert_eq(zero_capture.allocs, 2)?
    testing.assert_eq(zero_capture.fbip_reuses, 3001)?
    testing.assert_eq(zero_capture.live_bytes, 0)?
    #Ok(())
}

fn test_snapshot() {
    let mut grid = Vec.new[Vec[Str]]()
    grid.push(Vec.new[Str]())
    grid[0].push("one" + "!")
    let snapshot = grid
    grid[0].push("two")
    testing.assert_eq(snapshot[0].len(), 1)?
    testing.assert_eq(grid[0].len(), 2)?
    testing.assert_eq(grid[0][0], "one!")?
    #Ok(())
}

fn update(mut v: Vec[Int], x: Int) { v.push(x) }

fn test_updates_move_instead_of_clone() {
    let stats = testing.rc_stats(fn() {
        let mut state = State { grid: Vec.with_capacity[Vec[Int]](1) }
        state.grid.push(Vec.with_capacity[Int](2))
        update(mut state.grid[0], 1)
        for i in 0..500 {
            state.grid[0][0] = i
            state.grid[0].index_modify(0, fn(mut x) { x = x + 1 })
        }
    })
    // 2 backing arrays + 500 capturing closure envs for `= i`; 0 clones and 0 allocs for
    // `update(mut state.grid[0], 1)` and `state.grid[0].index_modify(0, fn(mut x) { x = x + 1 })`.
    testing.assert_eq(stats.allocs, 502)?
    testing.assert_eq(stats.fbip_reuses, 3504)?
    testing.assert_eq(stats.live_bytes, 0)?
    #Ok(())
}
fn test_three_levels() {
    let mut v = Vec.new[Vec[Vec[Str]]]()
    v.push(Vec.new[Vec[Str]]())
    v[0].push(Vec.new[Str]())
    let old = v
    for i in 0..2000 {
        v[0][0].push("item" + i.to_str())
    }
    testing.assert_eq(old[0][0].len(), 0)?
    testing.assert_eq(v[0][0][1999], "item1999")?
    #Ok(())
}
