use std::testing
use std::mem::{RawVal, Weak}

effect fn test_broadcast() {
    let mut grid = Vec.new[Vec[Str]]()
    let mut row = Vec.new[Str]()
    row.push("orig" + "inal")
    grid.push(row)
    let mut workers = Vec.new[Thread[Never, Vec[Vec[Str]]]]()
    for i in 0..12 {
        let w = spawn {
            let mut local = grid
            for j in 0..100 {
                local[0].push("payload" + j.to_str())
            }
            local
        }
        workers.push(w)
    }
    for i in 0..12 {
        let changed = workers[i].join()
        testing.assert_eq(changed[0].len(), 101)?
        testing.assert_eq(changed[0][0], "original")?
    }
    testing.assert_eq(grid[0].len(), 1)?
    #Ok(())
}

effect fn test_shared_weak() {
    let mut cell = RawVal.alloc("old" + "!")
    let weak = Weak.new(cell)
    let keep = cell
    let mut workers = Vec.new[Thread[Never, Int]]()
    for i in 0..8 {
        workers.push(spawn {
            let mut n = 0
            for j in 0..1000 {
                let v = weak.upgrade()
                if v != null and v.read() == "old!" {
                    n = n + 1
                }
            }
            n
        })
    }
    cell.write("new")
    for i in 0..8 {
        testing.assert_eq(workers[i].join(), 1000)?
    }
    testing.assert_eq(keep.read(), "old!")?
    testing.assert_eq(cell.read(), "new")?
    #Ok(())
}

effect fn test_concurrent_first_weak_install() {
    let source = "shared" + "!"
    let mut tasks = Vec.new[Thread[Never, Weak[Str]]]()
    for i in 0..12 {
        tasks.push(spawn {
            let w = Weak.new(source)
            for j in 0..1000 {
                let v = w.upgrade()
            }
            w
        })
    }
    let identity = Weak.new(source)
    for i in 0..12 {
        let w = tasks[i].join()
        testing.assert_eq(w, identity)?
        testing.assert_eq(w.upgrade() ?? "", source)?
    }
    #Ok(())
}

effect fn test_promoted_observer_detaches() {
    let mut cell = RawVal.alloc(1)
    let w = Weak.new(cell)
    let task = spawn { w.is_alive() }
    testing.assert(task.join())?
    // Even after the worker exits, the shared counter stays negative.
    cell.write(2)
    testing.assert(not w.is_alive())?
    testing.assert_eq(cell.read(), 2)?
    #Ok(())
}
