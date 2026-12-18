//! Assertions and isolated test helpers.
/// Fail the test when the condition is false.
pub fn assert(condition: Bool)
/// Require two values to compare equal.
pub fn assert_eq(actual, expected)
/// Require two values to compare unequal.
pub fn assert_ne(actual, expected)
/// Fail the current test with a message.
pub fn fail(message: Str)
/// Measure allocation and reference-count statistics for a call.
pub fn rc_stats(body)
/// Check for leaked allocations after the supplied call.
pub fn assert_no_leaks(body)
/// Run a callback in isolation and check its exit code.
pub effect fn expect_exit(code: i32, body)
