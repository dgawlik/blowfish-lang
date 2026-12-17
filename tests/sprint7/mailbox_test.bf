use std::testing

effect fn test_mailbox() {
    let w = spawn(inbox, cap: 2) {
        let mut total = 0
        loop {
            match inbox.recv() {
                #Msg(#Add(v)) => { total = total + v }
                #Msg(#Stop) | #Closed => break total
            }
        }
    }
    w.send(#Add(41))?
    w.send(#Add(1))?
    w.close()
    testing.assert_eq(w.join(), 42)?
    #Ok(())
}

effect fn read_one(q: Inbox[Int]) -> Int {
    match q.recv() {
        #Msg(n) => n
        #Closed => 0
    }
}

effect fn test_local_inbox_borrow() {
    let w = spawn(q) {
        let local = q
        read_one(local)
    }
    w.send(7)?
    testing.assert_eq(w.join(), 7)?
    #Ok(())
}
