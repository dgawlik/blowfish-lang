use std::fs
use std::net
use std::rand
use std::testing

effect fn test_file_round_trip() {
    let path = "bf-transfer-" + rand.u64().to_str()
    let file = fs.create(path)?
    let payload = rand.fill(4096)?
    let task = spawn {
        file.write(payload)?
        #Ok(file)
    }
    let returned = task.join()?
    returned.close()?
    testing.assert_eq(fs.read_bytes(path)?, payload)?
    fs.delete(path)?
    #Ok(())
}

effect fn test_repeated_transfers() {
    for i in 0..32 {
        let s = net.udp_bind("127.0.0.1:0")?
        let addr = s.local_addr()?
        let worker = spawn { s }
        let returned = worker.join()
        testing.assert_eq(returned.local_addr()?, addr)?
        returned.close()?
        testing.assert_eq(returned.close(), #Closed)?
    }
    #Ok(())
}
