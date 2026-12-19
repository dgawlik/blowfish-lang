//! Wall clock, monotonic timers, and sleep.

/// Milliseconds elapsed since the Unix epoch.
pub effect fn now() -> u64 {
    std::__os::time_now()
}

/// Milliseconds elapsed since the Unix epoch.
pub effect fn now_ms() -> u64 {
    now()
}

/// Read a monotonic millisecond clock suitable for measuring durations.
pub effect fn monotonic() -> u64 {
    std::__os::time_monotonic()
}

/// Read a monotonic millisecond clock suitable for measuring durations.
pub effect fn monotonic_ms() -> u64 {
    monotonic()
}

/// Suspend the current thread for the given number of milliseconds.
pub effect fn sleep(ms: u64) -> Unit {
    std::__os::time_sleep(ms)
}

/// Suspend the current thread for the given number of milliseconds.
pub effect fn sleep_ms(ms: u64) -> Unit {
    sleep(ms)
}

/// Return the non-negative difference between two timestamps in milliseconds.
pub fn elapsed_ms(start_ms: u64, end_ms: u64) -> u64 {
    if end_ms >= start_ms {
        end_ms - start_ms
    } else {
        0
    }
}
