use std::io

effect fn main() {
    let server = spawn(q, cap: 4) {
        loop {
            match q.recv() {
                #Msg(#Double(n, reply)) => {
                    let _ = reply.send(n * 2)
                }
                #Closed => break ()
            }
        }
    }

    let result = server.ask_timeout(5000, fn(r) { #Double(21, r) })
    server.close()
    server.join()
    io.println(result?)
    #Ok(())
}
