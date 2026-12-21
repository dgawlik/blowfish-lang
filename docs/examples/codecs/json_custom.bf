use std::{io, json}
use std::json::{Json, ToJson, FromJson}

opaque type Celsius = Int

impl ToJson for Celsius {
    fn to_json(self) -> Json { json.str_val("{self.inner()}C") }
}

impl FromJson for Celsius {
    fn from_json(val: Json) -> [#Ok(Celsius) | #JsonError(Str)] {
        let s = json.as_str(val)
        if s == null or s.len() < 2 { return #JsonError("expected temperature string") }
        let digits = match s.slice(0..(s.len() - 1)) {
            #Ok(d) => d
            #OutOfBounds => return #JsonError("invalid Celsius slice")
        }
        match Int.parse(digits) {
            #Ok(deg) => #Ok(Celsius(deg))
            #InvalidInt(_) => #JsonError("invalid Celsius value")
        }
    }
}

effect fn main() {
    let payload = { label: "roof", temp: Celsius(22) }
    let encoded = json.try_encode(payload)?
    let decoded = json.decode[{ label: Str, temp: Celsius }](encoded)?
    io.println("encoded={encoded} temp={decoded.temp.inner()}")
    #Ok(())
}
