// @error E_TYPE_MISMATCH
fn endpoint(cfg: { host: Str, port?: Int, ..r }) -> Str {
    let p = cfg.port ?? 8080
    "{cfg.host}:{p}"
}

effect fn main() {
    let _ = endpoint({ host: "localhost", port: "not_an_int" })
}
