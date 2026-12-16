// @error E_CYCLIC_ALIAS
alias LoopA = LoopB
alias LoopB = LoopA

effect fn main() {
    let _ = 0
}
