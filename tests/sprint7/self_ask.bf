effect fn main() {
    let w: Thread[[#Run(effect fn() -> Unit) | #Ask(Reply[Int])], Unit] = spawn(q) {
        if let #Msg(#Run(run)) = q.recv() { run() }
    }
    let _ = w.send(#Run(effect fn() {
        let _ = w.ask(fn(reply) { #Ask(reply) })
    }))
    w.join()
}
