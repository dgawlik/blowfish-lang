use std::io

effect fn main() {
    let word = "aé日"
    for (offset, ch) in word.char_indices() {
        io.println("{offset} {ch}")
    }
    io.println(word.is_char_boundary(2))
    io.println("Straße".to_uppercase())
    let count = "12".parse[Int]()?
    let rate = "1.25".parse[Float]()?
    io.println("{count} at {rate}")
    #Ok(())
}
