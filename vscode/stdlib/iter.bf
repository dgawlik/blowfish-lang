//! Pure generic sequence and higher-order utilities written in Blowfish.

/// Sum all integers in `items`.
pub fn sum(items: Vec[Int]) -> Int {
    let mut acc: Int = 0
    for x in items {
        acc = acc + x
    }
    acc
}

/// Multiply all integers in `items` (returns `1` for an empty vector).
pub fn product(items: Vec[Int]) -> Int {
    let mut acc: Int = 1
    for x in items {
        acc = acc * x
    }
    acc
}

/// Return `true` if `pred` returns `true` for at least one element in `items`.
pub fn any[T](items: Vec[T], pred: fn(T) -> Bool) -> Bool {
    for x in items {
        if pred(x) {
            return true
        }
    }
    false
}

/// Return `true` if `pred` returns `true` for every element in `items`.
pub fn all[T](items: Vec[T], pred: fn(T) -> Bool) -> Bool {
    for x in items {
        if not pred(x) {
            return false
        }
    }
    true
}

/// Count how many elements in `items` satisfy `pred`.
pub fn count[T](items: Vec[T], pred: fn(T) -> Bool) -> usize {
    let mut n: usize = 0
    for x in items {
        if pred(x) {
            n = n + 1
        }
    }
    n
}

/// Return the first element in `items` satisfying `pred`, or `null`.
pub fn find[T](items: Vec[T], pred: fn(T) -> Bool) -> T? {
    for x in items {
        if pred(x) {
            return x
        }
    }
    null
}

/// Return `true` if `items` contains an element equal to `target`.
pub fn contains[T](items: Vec[T], target: T) -> Bool {
    for x in items {
        if x == target {
            return true
        }
    }
    false
}

/// Return a new vector with elements of `items` in reverse order.
pub fn reverse[T](items: Vec[T]) -> Vec[T] {
    let n = items.len()
    let mut out = Vec.with_capacity[T](n)
    let mut i = n
    while i > 0 {
        i = i - 1
        out.push(items[i])
    }
    out
}
