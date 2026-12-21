use std::io

fn double_all(nums: [Int; 3]) -> [Int; 3] {
    nums.map(fn(x) { x * 2 })
}

effect<io> fn log_all(nums: [Int; 3]) {
    let _ = nums.map(effect fn(x) { io.println("item={x}") })
}

effect fn main() {
    log_all(double_all([2, 4, 6]))
}
