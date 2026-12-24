pub fn greet(name: &str) -> Result<String, String> {
    if name.is_empty() {
        return Err("name required".to_owned());
    }
    Ok(format!("Hello, {name}"))
}
