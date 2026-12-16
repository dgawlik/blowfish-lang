// @error E_REDUNDANT_OPTIONAL_NULLABLE
type BadCfg = {
    host: Str,
    port?: Int?,
}

effect fn main() {
    let _ = 0
}
