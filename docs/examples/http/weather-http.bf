use std::{http, io, json, net}

alias Reading = { degrees: Int, name: Str }

effect fn main() {
    let listener = net.bind("127.0.0.1:0")?
    let address = listener.local_addr()?
    let client = spawn {
        let reply = http.get("http://{address}/weather")?
        if reply.status == 200 {
            let r = json.decode_bytes[Reading](reply.body)?
            io.println("{r.name}: {r.degrees} degrees")
        } else {
            io.println("HTTP {reply.status}")
        }
        #Ok(())
    }

    let peer = listener.accept()?
    peer.set_read_timeout(2000)?
    let req = http.read_request(peer)?
    if req.method == "GET" and req.target == "/weather" {
        let reading: Reading = { degrees: 7, name: "Oslo" }
        let mut fields = http.headers()
        fields.push(("Content-Type", "application/json"))
        let body = (json.try_encode(reading)?).as_bytes()
        http.respond(peer, req, 200, fields, body)?
    } else {
        http.respond(peer, req, 404, http.headers(), b"Not found")?
    }
    peer.close()?
    listener.close()?
    client.join()?
    #Ok(())
}
