use std::{net, time}

// The harness supplies a loopback address and a bounded HTTP/1.0 response.
pub effect fn send_request(city: Str) {
    let _ = time.now()
    time.sleep(1)
    let _ = net.dns("localhost")?
    let address = "127.0.0.1:8080"
    let socket = net.connect(address)?
    socket.set_read_timeout(2000)?
    socket.write(("GET /{city} HTTP/1.0\r\n\r\n").as_bytes())?
    let mut response = Buffer.new()
    while response.len() < 4096 {
        let chunk = socket.read(512)?
        if chunk.len() == 0 { break }
        response.extend_from_array(chunk)
    }
    #Ok(response.to_array())
}
