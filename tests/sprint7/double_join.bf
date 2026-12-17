effect fn main() {
    let worker = spawn { 123 }
    let _ = worker.join()
    let _ = worker.join()
}
