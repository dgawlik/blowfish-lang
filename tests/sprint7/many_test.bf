use std::testing

effect fn test_many_producers() {
    let w: Thread[Int, Int] = spawn(q, cap: 3) {
        let mut total = 0
        loop {
            match q.recv() {
                #Msg(n) => { total = total + n }
                #Closed => break total
            }
        }
    }
    let mut senders = Vec.new[Thread[Never, Int]]()
    for i in 0..8 {
        senders.push(spawn {
            let mut ok = 0
            for j in 0..500 {
                if let #Ok(_) = w.send(1) { ok = ok + 1 }
            }
            ok
        })
    }
    for i in 0..8 {
        testing.assert_eq(senders[i].join(), 500)?
    }
    w.close()
    testing.assert_eq(w.join(), 4000)?
    #Ok(())
}
