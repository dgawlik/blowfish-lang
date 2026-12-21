use std::io

effect fn main() {
    let worker = spawn(inbox, cap: 2) {
        let mut total = 0
        loop {
            match inbox.recv() {
                #Msg(#Add(n)) => { total = total + n }
                #Closed => break total
            }
        }
    }

    worker.send(#Add(15))?
    worker.send(#Add(27))?
    worker.close()
    io.println(worker.join())
    #Ok(())
}
