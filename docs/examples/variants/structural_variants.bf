use std::io

alias SensorResult = [#Reading(Int) | #Offline | #Fault(Str)]

fn explain_problem(problem: [#Offline | #Fault(Str)]) -> Str {
    match problem {
        #Offline => "retry later"
        #Fault(reason) => "replace sensor ({reason})"
    }
}

fn report(status: SensorResult) -> Str {
    match status {
        #Reading(n) => "value {n}"
        other => explain_problem(other)
    }
}

effect fn main() {
    io.println(report(#Reading(19)))
    io.println(report(#Offline))
    io.println(report(#Fault("battery")))
}
