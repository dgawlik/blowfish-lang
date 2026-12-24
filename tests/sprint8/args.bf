use std::io

effect fn main(args: Array[Str]) {
    io.println(args.len())
    io.println(args[0])
    io.println(args[1])
    io.println(io.read_line()?)
    #Ok(())
}
