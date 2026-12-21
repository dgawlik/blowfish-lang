use std::mem::{RawVal, Weak}
use std::testing

fn test_fbip_and_weak_lifecycle() {
    let mut cell = RawVal.alloc(0)
    let stats = testing.rc_stats(fn() {
        for n in 1..=4 {
            cell.write(cell.read() + n)
        }
    })
    testing.assert_eq(cell.read(), 10)?
    testing.assert_eq(stats.allocs, 0)?
    testing.assert(stats.fbip_reuses >= 4)?

    // Weak observer expires immediately after the strong owner's last use.
    let expired = {
        let tmp = RawVal.alloc(99)
        Weak.new(tmp)
    }
    testing.assert(expired.upgrade() == null)?
    #Ok(())
}
