use std::testing
use std::collections::Vec
use std::io;


type User = {
    name: Str,
    age: Int
}

alias UserLike = {
    name: Str,
    age: Int,
    job: Char
}

effect fn handle_userlike(r: {name: Str, ..m}) {
    io::println(r.name)
    r.name
}


effect fn test_inference() {
    let mut x = Vec[Int].new()
    x.push(1)
    x.push(2)
    x.push(3)

    let y = x.map(fn(v) { (v + 1).to_str() + "__"})
    io::println(y)

    handle_userlike(User {name: "Dominik Gawlik", age: 35})
    let x = handle_userlike({name: "Guido Rosół", job: "Programmer"})
    io::println(x)
}