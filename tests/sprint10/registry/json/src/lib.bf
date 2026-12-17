// Decode the single JSON string returned by the local reference server.
pub fn forecast(response: Bytes) {
    let header = b"HTTP/1.0 200 OK\r\n\r\n"
    if response.len() < header.len() + 2 { return #Err("Short response") }
    for i in 0..header.len() {
        if response[i] != header[i] { return #Err("Bad HTTP status") }
    }
    let end = response.len() - 1
    if response[header.len()] != 34 or response[end] != 34 { return #Err("Expected JSON string") }
    match response.slice((header.len() + 1)..end) {
        #Ok(body) => match Str.from_utf8(body) {
            #Ok(text) => #Ok(text)
            _ => #Err("Invalid encoding")
        }
        _ => #Err("Invalid response")
    }
}
