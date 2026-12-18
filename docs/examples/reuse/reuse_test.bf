use std::mem::RawVal
use std::testing

fn test_unique_updates() {
    let mut total = RawVal.alloc(0)
    let stats = testing.rc_stats(fn() {
        for n in 1..=4 {
            total.write(total.read() + n)
        }
    })
    testing.assert_eq(total.read(), 10)?
    testing.assert_eq(stats.allocs, 0)?
    testing.assert(stats.fbip_reuses >= 4)?
    #Ok(())
}
