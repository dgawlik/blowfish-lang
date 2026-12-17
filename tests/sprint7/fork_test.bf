use std::testing

effect fn test_fork() {
    let a = "hello" + "!"
    let thread = spawn { a + " world" }
    testing.assert_eq(thread.join(), "hello! world")?
    testing.assert_eq(a, "hello!")?
    testing.assert_eq(thread.try_join(), #AlreadyJoined)?
    #Ok(())
}
