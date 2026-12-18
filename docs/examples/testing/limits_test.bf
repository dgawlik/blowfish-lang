use std::testing

fn allowed(port: Int) -> Bool {
    port >= 1 and port <= 65535
}

fn test_port_limits() {
    testing.assert(not allowed(0))?
    testing.assert(allowed(1))?
    testing.assert(allowed(65535))?
    testing.assert_eq(allowed(65536), false)?
    #Ok(())
}

fn test_checked_conversion() {
    let n: Int = 256
    let overflow = match n.try_to_u8() {
        #Ok(_) => false
        #Overflow => true
    }
    testing.assert(overflow)?
    #Ok(())
}
