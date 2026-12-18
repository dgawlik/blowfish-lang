use std::io

alias Result = [#Ok(Int) | #Busy | #Broken]

fn recovery(problem: [#Busy | #Broken]) -> Str {
    match problem {
        #Busy => "retry later"
        #Broken => "replace sensor"
    }
}

fn display(result: Result) -> Str {
    match result {
        #Ok(n) => "value {n}"
        other => recovery(other)
    }
}

effect fn main() {
    io.println(display(#Busy))
}
