use std::io

extern "rust" from "bridge" {
    effect fn greet(name: Str) -> [#Ok(Str) | #Err(Str)]
}

effect fn main() {
    for name in ["Ada", ""] {
        match greet(name) {
            #Ok(text) => io.println(text)
            #Err(reason) => io.println("Cannot greet: {reason}")
        }
    }
}
