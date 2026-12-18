use std::io

alias Status = [#Reading(Int) | #Offline | #Fault(Str)]

fn explain(status: Status) -> Str {
    match status {
        #Reading(n) => "Reading: {n}"
        #Offline => "No connection"
        #Fault(reason) => "Sensor fault: {reason}"
    }
}

effect fn main() {
    io.println(explain(#Reading(0)))
    io.println(explain(#Offline))
    io.println(explain(#Fault("battery")))
}
