// @error E_OPT_CHAIN_NON_NULLABLE
type BoxRec = { val: Int }

effect fn main() {
    let b = BoxRec { val: 42 }
    let _ = b?.val
}
