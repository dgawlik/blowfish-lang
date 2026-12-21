use std::{io, path}

effect fn main() {
    let full = path.join("data/logs", "station.json")
    io.println("full={full}")
    io.println("name={path.file_name(full) ?? ""} stem={path.stem(full) ?? ""} ext={path.extension(full) ?? ""}")
    io.println("parent={path.parent(full) ?? ""} is_json={path.has_extension(full, "json")}")
}
