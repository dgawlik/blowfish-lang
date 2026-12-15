// @error E_INVALID_TRY

fn bad(x: Int?) -> [#Ok(Int) | #Fail(Str)] {
    let v = x?
    #Ok(v)
}
