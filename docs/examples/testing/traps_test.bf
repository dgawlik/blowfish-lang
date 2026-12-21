use std::testing

effect fn test_bounds_trap() {
    testing.expect_exit(101, effect fn() {
        let raw = b"abc"
        let _ = raw[3]
    })?
    #Ok(())
}
