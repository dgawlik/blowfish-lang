//! File and directory operations.

/// Open an existing file for reading.
pub effect fn open(path: Str) -> [#Ok(File) | #IoError(Str) | #NotFound] {
    std::__os::fs_open(path)
}

/// Create or truncate a file for writing.
pub effect fn create(path: Str) -> [#Ok(File) | #IoError(Str)] {
    std::__os::fs_create(path)
}

/// Read the entire file as UTF-8 text.
pub effect fn read_text(path: Str) -> [#Ok(Str) | #IoError(Str) | #NotFound] {
    std::__os::fs_read_text(path)
}

/// Read the entire file into a byte array.
pub effect fn read(path: Str) -> [#Ok(Array[u8]) | #IoError(Str) | #NotFound] {
    std::__os::fs_read_bytes(path)
}

/// Read the entire file into a byte array.
pub effect fn read_bytes(path: Str) -> [#Ok(Array[u8]) | #IoError(Str) | #NotFound] {
    read(path)
}

/// Write UTF-8 text to a file, creating or truncating it.
pub effect fn write_text(path: Str, text: Str) -> [#Ok(()) | #IoError(Str)] {
    std::__os::fs_write_text(path, text)
}

/// Write bytes to a file, creating or truncating it.
pub effect fn write(path: Str, bytes: Array[u8]) -> [#Ok(()) | #IoError(Str)] {
    std::__os::fs_write_bytes(path, bytes)
}

/// Write bytes to a file, creating or truncating it.
pub effect fn write_bytes(path: Str, bytes: Array[u8]) -> [#Ok(()) | #IoError(Str)] {
    write(path, bytes)
}

/// Append UTF-8 text to a file, creating it if absent.
pub effect fn append(path: Str, text: Str) -> [#Ok(()) | #IoError(Str)] {
    std::__os::fs_append_text(path, text)
}

/// Append UTF-8 text to a file, creating it if absent.
pub effect fn append_text(path: Str, text: Str) -> [#Ok(()) | #IoError(Str)] {
    append(path, text)
}

/// Move or rename a file or directory.
pub effect fn rename(from: Str, to: Str) -> [#Ok(()) | #IoError(Str) | #NotFound] {
    std::__os::fs_rename(from, to)
}

/// Delete a file or empty directory.
pub effect fn delete(path: Str) -> [#Ok(()) | #IoError(Str) | #NotFound] {
    std::__os::fs_delete(path)
}

/// Delete a file or empty directory.
pub effect fn remove(path: Str) -> [#Ok(()) | #IoError(Str) | #NotFound] {
    delete(path)
}

/// List directory entries by name.
pub effect fn list(path: Str) -> [#Ok(Array[Str]) | #IoError(Str) | #NotFound] {
    std::__os::fs_list(path)
}

/// List directory entries by name.
pub effect fn read_dir(path: Str) -> [#Ok(Array[Str]) | #IoError(Str) | #NotFound] {
    list(path)
}

/// Create a directory.
pub effect fn mkdir(path: Str) -> [#Ok(()) | #IoError(Str)] {
    std::__os::fs_mkdir(path)
}

/// Create a directory.
pub effect fn create_dir(path: Str) -> [#Ok(()) | #IoError(Str)] {
    mkdir(path)
}

/// Return the size of a file in bytes.
pub effect fn stat(path: Str) -> [#Ok(u64) | #IoError(Str) | #NotFound] {
    std::__os::fs_stat(path)
}

/// Check whether a path exists on disk.
pub effect fn exists(path: Str) -> Bool {
    std::__os::fs_exists(path)
}
