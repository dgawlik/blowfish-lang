//! File and directory operations.
pub opaque type File = {}
/// Open a file for reading.
pub effect fn open(path: Str) -> [#Ok(File) | #IoError(Str) | #NotFound]
/// Create a writable file.
pub effect fn create(path: Str) -> [#Ok(File) | #IoError(Str)]
/// Read the entire file as UTF-8.
pub effect fn read_text(path: Str) -> [#Ok(Str) | #IoError(Str) | #NotFound]
/// Read the entire file into a byte array.
pub effect fn read(path: Str) -> [#Ok(Array[u8]) | #IoError(Str) | #NotFound]
/// Read the entire file into a byte array.
pub effect fn read_bytes(path: Str) -> [#Ok(Array[u8]) | #IoError(Str) | #NotFound]
/// Write UTF-8 text to a file.
pub effect fn write_text(path: Str, text: Str) -> [#Ok(()) | #IoError(Str)]
/// Write bytes to a file.
pub effect fn write(path: Str, bytes: Array[u8]) -> [#Ok(()) | #IoError(Str)]
/// Write bytes to a file.
pub effect fn write_bytes(path: Str, bytes: Array[u8]) -> [#Ok(()) | #IoError(Str)]
/// Append UTF-8 text.
pub effect fn append(path: Str, text: Str) -> [#Ok(()) | #IoError(Str)]
/// Append UTF-8 text.
pub effect fn append_text(path: Str, text: Str) -> [#Ok(()) | #IoError(Str)]
/// Move or rename an entry.
pub effect fn rename(from: Str, to: Str) -> [#Ok(()) | #IoError(Str) | #NotFound]
/// Remove a file or directory.
pub effect fn delete(path: Str) -> [#Ok(()) | #IoError(Str) | #NotFound]
/// Remove a file or directory.
pub effect fn remove(path: Str) -> [#Ok(()) | #IoError(Str) | #NotFound]
/// List directory entries.
pub effect fn list(path: Str) -> [#Ok(Array[Str]) | #IoError(Str) | #NotFound]
/// List directory entries.
pub effect fn read_dir(path: Str) -> [#Ok(Array[Str]) | #IoError(Str) | #NotFound]
/// Create a directory.
pub effect fn mkdir(path: Str) -> [#Ok(()) | #IoError(Str)]
/// Create a directory.
pub effect fn create_dir(path: Str) -> [#Ok(()) | #IoError(Str)]
/// Read the file length in bytes.
pub effect fn stat(path: Str) -> [#Ok(u64) | #IoError(Str) | #NotFound]
/// Check whether a path exists.
pub effect fn exists(path: Str) -> Bool
/// Read up to count bytes. At EOF the result is empty.
pub effect fn File.read(self, count: usize) -> [#Ok(Array[u8]) | #IoError(Str) | #Closed | #Timeout]
/// Write the supplied bytes.
pub effect fn File.write(self, bytes: Array[u8]) -> [#Ok(()) | #IoError(Str) | #Closed | #Timeout]
/// Close the shared file handle.
pub effect fn File.close(self) -> [#Ok(()) | #IoError(Str) | #Closed]
