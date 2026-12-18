use std::testing
use std::io
use std::time
use std::rand
use std::net
use std::fs
use std::proc

effect fn test_os() {
    let path = io.env_get("PATH")?
    testing.assert(path.len() > 0)?
    let start = time.monotonic()
    time.sleep(2)
    testing.assert(time.monotonic() >= start)?
    testing.assert(time.now() > 0)?
    let x = rand.u64()
    let bytes = rand.fill(48)?
    testing.assert_eq(bytes.len(), 48)?
    #Ok(())
}

effect fn test_dns() {
    let addresses = net.dns("localhost")?
    testing.assert(addresses.len() > 0)?
    #Ok(())
}

effect fn test_files() {
    let dir = "bf-test-" + rand.u64().to_str()
    fs.mkdir(dir)?
    let f = dir + "/data"
    fs.write_text(f, "abc")?
    fs.append_text(f, "def")?
    testing.assert_eq(fs.read_text(f)?, "abcdef")?
    testing.assert_eq(fs.stat(f)?, 6)?
    let g = dir + "/new"
    fs.rename(f, g)?
    testing.assert_eq((fs.list(dir)?).len(), 1)?
    let file = fs.open(g)?
    let copy = file
    testing.assert_eq(copy.read(0)?, b"")?
    let bytes = copy.read(6)?
    testing.assert_eq(bytes.len(), 6)?
    testing.assert_eq(copy.read(4096)?, b"")?
    let again = fs.open(g)?
    let mut part = again.read(4)?
    let kept = part
    part[0] = 0x41
    testing.assert_eq(kept, b"abcd")?
    testing.assert_eq(part, b"Abcd")?
    testing.assert_eq(again.read(4096)?, b"ef")?
    again.close()?
    file.close()?
    testing.assert_eq(copy.read(1), #Closed)?
    fs.delete(g)?
    testing.assert_eq(fs.read_text(g), #NotFound)?
    fs.delete(dir)?
    #Ok(())
}

effect fn test_tcp() {
    let listener = net.tcp_bind("127.0.0.1:0")?
    let addr = listener.local_addr()?
    let child = spawn {
        let sock = net.connect(addr)?
        sock.write(Bytes.from("ping"))?
        #Ok(())
    }
    let peer = listener.accept()?
    peer.set_read_timeout(2000)?
    testing.assert_eq(peer.read(4)?, Bytes.from("ping"))?
    child.join()?
    #Ok(())
}

effect fn test_udp() {
    let reader = net.udp_bind("127.0.0.1:0")?
    let writer = net.udp_bind("127.0.0.1:0")?
    reader.set_read_timeout(20)?
    testing.assert_eq(reader.recv_from(32), #Timeout)?
    writer.send_to(reader.local_addr()?, Bytes.from("hello"))?
    testing.assert_eq(reader.recv_from(32)?, Bytes.from("hello"))?
    #Ok(())
}

effect fn test_proc_error() {
    let bad = proc.spawn("nonexistent-bf-test-executable-239071")
    if let #NotFound = bad { return #Ok(()) }
    testing.assert(false)
}

fn hidden_reader() {
    fs.read_text
}

effect fn test_first_class() {
    let read = hidden_reader()
    testing.assert_eq(read("missing-bf-test-file-98xy"), #NotFound)?
    #Ok(())
}

effect fn test_socket_transfer() {
    let s = net.udp_bind("127.0.0.1:0")?
    let address = s.local_addr()?
    let w = spawn { s.local_addr() }
    testing.assert_eq(w.join()?, address)?
    #Ok(())
}
