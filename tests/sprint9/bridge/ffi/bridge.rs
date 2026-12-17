pub fn greet(s: &str) -> String {
    format!("Hello {s}")
}
pub fn reverse(b: &[u8]) -> Vec<u8> {
    b.iter().rev().copied().collect()
}
pub fn result(s: &str) -> Result<String, String> {
    if s.is_empty() {
        Err("empty".into())
    } else {
        Ok(s.to_uppercase())
    }
}
pub fn maybe(s: Option<i64>) -> Option<i64> {
    s.map(|x| x + 1)
}
pub fn explode() {
    panic!("bridge panic")
}

pub fn stamp(s: &mut String, b: &mut Vec<u8>) {
    s.push('!');
    b.push(b'!')
}
pub fn extract(result: Result<&str, &str>) -> String {
    result.unwrap_or_else(|e| e).to_owned()
}
