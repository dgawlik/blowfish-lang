// @error E_CONST_EVAL
fn bad(data: Bytes, count: usize) {
    data.try_to_array[count]()
}
