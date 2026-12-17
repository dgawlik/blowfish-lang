use std::testing
use std::mem::Weak

effect fn test_thread_weak() {
    let worker = spawn { "owned" + " value" }
    let w = Weak.new(worker)
    let handle = w.upgrade() ?? worker
    testing.assert_eq(handle.join(), "owned value")?
    testing.assert_eq(worker.try_join(), #AlreadyJoined)?
    testing.assert(not w.is_alive())?
    #Ok(())
}

effect fn test_concurrent_join() {
    let w = spawn { 123 }
    let a = spawn { w.try_join() }
    let b = spawn { w.try_join() }
    let result1 = a.join()
    let result2 = b.join()
    testing.assert(result1 != result2)?
    testing.assert_eq(w.try_join(), #AlreadyJoined)?
    #Ok(())
}

effect fn test_zero_cap_failure() {
    let text = "captured" + "!"
    let failed = try_spawn(q, cap: 0) { text }
    let mut rejected = false
    if let #SpawnFailed(message) = failed {
        rejected = message.len() > 0
    }
    testing.assert(rejected)?
    #Ok(())
}

effect fn test_nested_spawn() {
    let s = "snapshot" + "!"
    let a = spawn {
        let b = spawn { s }
        b.join()
    }
    testing.assert_eq(a.join(), s)?
    #Ok(())
}
