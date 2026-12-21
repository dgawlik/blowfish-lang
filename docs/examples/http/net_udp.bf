use std::{http, io, net}

effect fn main() {
    let url = http.parse_url("https://api.example.org:8443/v1/readings?city=Oslo")?
    io.println("secure={url.secure} addr={url.address} target={url.target} ipv6={net.is_ipv6("::1")}")

    let rx = net.udp_bind("127.0.0.1:0")?
    let tx = net.udp_bind("127.0.0.1:0")?
    let dest = rx.local_addr()?
    rx.set_read_timeout(2000)?
    let sent = tx.send_to(dest, b"ping")?
    let got = rx.recv_from(64)?
    tx.close()?
    rx.close()?

    io.println("udp sent={sent} got={Str.from_utf8(got)?}")
    #Ok(())
}
