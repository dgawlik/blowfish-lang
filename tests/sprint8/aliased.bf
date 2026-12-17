use std::net

effect fn main() {
    let socket = net.udp_bind("127.0.0.1:0")?
    let worker = spawn { socket.local_addr() }
    let keep = socket.local_addr()?
    let address = worker.join()?
    #Ok(())
}
