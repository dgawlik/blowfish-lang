effect fn main() {
    let w: Thread[effect fn() -> Unit, Unit] = spawn(q) {
        if let #Msg(run) = q.recv() { run() }
    }
    let _ = w.send(effect fn() { w.join() })
    w.join()
}
