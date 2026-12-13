// @exit 17
// @stderr error line
effect fn main() {
    io.eprintln("error line")
    io.exit(17)
}
