use std::testing

effect fn test_empty_and_timeout() {
    let w: Thread[Int, Int] = spawn(inbox) {
        let mut n = 0
        if let #Empty = inbox.try_recv() { n = n + 1 }
        if let #Timeout = inbox.recv_timeout(2) { n = n + 1 }
        n
    }
    testing.assert_eq(w.join(), 2)?
    testing.assert_eq(w.try_send(42), #Closed)?
    #Ok(())
}

effect fn test_try_spawn() {
    let w = try_spawn { 1 + 2 }?
    let v = w.try_join()?
    testing.assert_eq(v, 3)?
    #Ok(())
}
