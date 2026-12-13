
// @exit 0
// @stdout 2000000


fn compute() -> Int {
    let mut i = 0
    let mut j = 0
    let mut k = 0

    loop {
        while j < 2 {
            k = k + 1
            j = j + 1
        }
        j = 0
        i = i + 1

        if i == 1000000 {
            return k
        }
    }
}


effect fn main() {
    io.println(compute())
}