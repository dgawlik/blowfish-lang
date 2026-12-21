use std::io

effect fn main() {
    let mut cached: Str? = "ready"
    if cached != null {
        let snapshot = cached        // Immutable `Str`
        cached = null                // Drops old RC and invalidates smart-cast on `cached`
        io.println("snapshot={snapshot} now={cached ?? "cleared"}")
    }
}
