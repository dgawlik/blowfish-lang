use std::testing

effect fn test_invalid_index() {
    testing.expect_exit(101, effect fn() {
        let bytes = b"abc"
        let _ = bytes[3]
    })?
    #Ok(())
}
