use std::testing

effect fn test_request() {
    let w = spawn(inbox) {
        let mut count = 0
        loop {
            match inbox.recv() {
                #Msg(#Get(s, reply)) => {
                    let _ = reply.send(s + "!")
                    if let #AlreadyReplied = reply.send("late") {
                        count = count + 1
                    }
                }
                #Msg(#Ignore(r)) => {}
                #Closed => break count
            }
        }
    }
    let body = "hello" + " world"
    let got = w.ask(fn(reply) { #Get(body, reply) })
    testing.assert_eq(got, #Ok("hello world!"))?
    let ignored = w.ask_timeout(5000, fn(r: Reply[Str]) { #Ignore(r) })
    testing.assert_eq(ignored, #NoReply)?
    w.close()
    testing.assert_eq(w.ask(fn(r) { #Get("a", r) }), #Closed)?
    testing.assert_eq(w.join(), 1)?
    #Ok(())
}

effect fn test_many_asks() {
    let server = spawn(q, cap: 2) {
        loop {
            match q.recv() {
                #Msg(#Next(n, r)) => { let _ = r.send(n + 1) }
                #Closed => break ()
            }
        }
    }
    let mut clients = Vec.new[Thread[Never, Int]]()
    for i in 0..6 {
        clients.push(spawn {
            let mut ok = 0
            for j in 0..100 {
                let response = server.ask(fn(r) { #Next(j, r) })
                if let #Ok(value) = response {
                    if value == j + 1 { ok = ok + 1 }
                }
            }
            ok
        })
    }
    for i in 0..6 {
        testing.assert_eq(clients[i].join(), 100)?
    }
    server.close()
    server.join()
    #Ok(())
}

// A builder can publish a second reference before enqueue fails.
effect fn test_forwarded_reply_after_failed_enqueue() {
    let closed: Thread[Int, Int] = spawn(q) { 0 }
    let _ = closed.join()
    let relay: Thread[Reply[Int], [#Msg(Reply[Int]) | #Closed]] = spawn(q) { q.recv() }
    let result = closed.ask(effect fn(r: Reply[Int]) {
        let _ = relay.send(r)
        1
    })
    testing.assert_eq(result, #Closed)?
    relay.close()
    match relay.join() {
        #Msg(r) => testing.assert_eq(r.send(2), #CallerGone)
        #Closed => testing.assert(false)
    }
}
