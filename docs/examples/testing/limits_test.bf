use std::testing

fn allowed_port(port: Int) -> Bool {
    port >= 1 and port <= 65535
}

fn test_port_boundaries() {
    testing.assert(not allowed_port(0), "zero is not a valid port")?
    testing.assert(allowed_port(1))?
    testing.assert(allowed_port(65535))?
    testing.assert_eq(allowed_port(65536), false)?
    testing.assert_ne(1, 2)?
    #Ok(())
}

fn test_no_leaks_and_overflow() {
    testing.assert_no_leaks(fn() {
        let mut xs = Vec.with_capacity[Int](8)
        for i in 0..8 { xs.push(i) }
    })?
    let n: Int = 256
    let overflowed = match n.try_to_u8() {
        #Ok(_) => false
        #Overflow => true
    }
    testing.assert(overflowed)?
    #Ok(())
}
