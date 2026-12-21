use std::io

effect fn main() {
    let word = "aé日🙂"
    let second: Char = word[1]
    io.println(second)
    io.println(word.get(4) ?? '!')
    io.println(word.slice(1..3)?)
    for c in word { io.println(c) }
    #Ok(())
}
