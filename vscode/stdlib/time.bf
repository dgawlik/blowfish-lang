//! Wall clock and elapsed time.
/// Milliseconds since the Unix epoch.
pub effect fn now() -> u64
/// Milliseconds since the Unix epoch.
pub effect fn now_ms() -> u64
/// Read a monotonic millisecond clock.
pub effect fn monotonic() -> u64
/// Read a monotonic millisecond clock.
pub effect fn monotonic_ms() -> u64
/// Suspend execution for the specified milliseconds.
pub effect fn sleep(ms: u64) -> Unit
/// Suspend execution for the specified milliseconds.
pub effect fn sleep_ms(ms: u64) -> Unit
