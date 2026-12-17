use std::testing
use std::meta

/// Specialization chooses the effects.
interface Report {
    /// Return the current value.
    effect fn report(self) -> Int
}
impl[r] Report for { n: Int, ..r } {
    fn report(self) -> Int { self.n }
}
type Verbose = { n: Int }
impl Report for Verbose {
    effect fn report(self) -> Int {
        io.println("verbose")
        self.n + 1
    }
}
fn quiet(v: { n: Int, ..r }) -> Int { v.report() }
effect<io> fn loud(v: { n: Int, ..r }) -> Int { v.report() }

interface Send {
    effect<io> fn send(self) -> Int
}
impl Send for Int {
    fn send(self) -> Int { self }
}
alias Local = Verbose

effect fn test_effects() {
    testing.assert_eq(quiet({ n: 1 }), 1)?
    testing.assert_eq(loud(Verbose { n: 1 }), 2)?
    let x: dyn Send = 4
    testing.assert_eq(x.send(), 4)?
    #Ok(())
}
fn test_interface_metadata() {
    testing.assert(meta.info[Report]().kind == #Interface)?
    testing.assert(meta.info[Local]().kind == #Alias)?
    testing.assert_eq(meta.name(Report.report), "report")?
    testing.assert(meta.field_info[Verbose]("missing") == null)?
    #Ok(())
}
