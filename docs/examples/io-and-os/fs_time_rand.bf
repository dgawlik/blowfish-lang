use std::{fs, io, rand, time}

effect fn main() {
    let start = time.monotonic()
    let token = rand.range(1000, 9999)
    let file = "bf_manual_demo_{token}.txt"

    fs.write_text(file, "hello ")?
    fs.append(file, "blowfish")?
    let content = fs.read_text(file)?
    let size = fs.stat(file)?
    fs.delete(file)?

    let elapsed = time.elapsed_ms(start, time.monotonic())
    io.println("content={content} size={size} exists={fs.exists(file)} elapsed_ok={elapsed < 60000}")
    #Ok(())
}
