use std::testing

// The gate holds the receiver until the sender has filled its queue.
effect fn test_backpressure_and_fifo() {
    let gate: Thread[Int, Unit] = spawn(g) { let _ = g.recv() }
    let capacity: usize = 2
    let w: Thread[Str, Str] = spawn(q, cap: capacity) {
        gate.join()
        let mut s = ""
        loop {
            match q.recv() {
                #Msg(v) => { s = s + v }
                #Closed => break s
            }
        }
    }
    testing.assert_eq(w.try_send("a" + "b"), #Ok(()))?
    testing.assert_eq(w.try_send("c" + "d"), #Ok(()))?
    testing.assert_eq(w.try_send("too" + " many"), #Full)?
    w.close()
    w.close()
    testing.assert_eq(w.send("closed" + "!"), #Closed)?
    gate.close()
    testing.assert_eq(w.join(), "abcd")?
    #Ok(())
}

effect fn test_exit_drains_queued_values() {
    let gate: Thread[Int, Unit] = spawn(g) { let _ = g.recv() }
    let w: Thread[Str, Int] = spawn(q) {
        gate.join()
        5
    }
    for i in 0..64 {
        w.try_send("item" + i.to_str())?
    }
    testing.assert_eq(w.try_send("full"), #Full)?
    let sender = spawn { w.send("pending" + "!") }
    gate.close()
    testing.assert_eq(sender.join(), #Closed)?
    testing.assert_eq(w.join(), 5)?
    #Ok(())
}

effect fn test_timeout_and_late_reply() {
    let gate: Thread[Int, Unit] = spawn(g) { let _ = g.recv() }
    let w = spawn(inbox, cap: 1) {
        gate.join()
        match inbox.recv() {
            #Msg(#Request(r)) => r.send("late" + "!")
            #Closed => #Ok(())
        }
    }
    testing.assert_eq(w.ask_timeout(1, fn(r) { #Request(r) }), #Timeout)?
    testing.assert_eq(w.ask_timeout(1, fn(r) { #Request(r) }), #Timeout)?
    gate.close()
    testing.assert_eq(w.join(), #CallerGone)?
    #Ok(())
}

effect fn test_forward_and_no_reply() {
    let target: Thread[Reply[Str], Unit] = spawn(q) {
        if let #Msg(r) = q.recv() {
            let _ = r.send("sent" + "!")
        }
    }
    let proxy = spawn(q) {
        if let #Msg(#Forward(r)) = q.recv() {
            let _ = target.send(r)
        }
    }
    let got = proxy.ask(fn(r) { #Forward(r) })
    testing.assert_eq(got, #Ok("sent!"))?
    proxy.join()
    target.join()
    let silent = spawn(i) { let _ = i.recv() }
    let missing = silent.ask(fn(r) { #Silent(r) })
    testing.assert_eq(missing, #NoReply)?
    silent.join()
    #Ok(())
}

effect fn test_close_releases_blocked_sender() {
    let gate: Thread[Int, Unit] = spawn(g) { let _ = g.recv() }
    let w: Thread[Int, Int] = spawn(q, cap: 1) {
        gate.join()
        read_first(q)
    }
    w.send(10)?
    let blocked = spawn { w.send(20) }
    w.close()
    testing.assert_eq(blocked.join(), #Closed)?
    gate.close()
    testing.assert_eq(w.join(), 10)?
    #Ok(())
}

effect fn read_first(q: Inbox[Int]) -> Int {
    match q.recv() {
        #Msg(n) => n
        #Closed => 0
    }
}
