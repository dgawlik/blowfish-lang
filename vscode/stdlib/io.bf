//! Console I/O and environment variables.
/// Print a value followed by a newline.
pub effect fn println(value) -> Unit
/// Print a value and newline to standard error.
pub effect fn eprintln(value) -> Unit
/// Terminate the process with a status code.
pub effect fn exit(code: Int) -> Never
/// Read an environment variable.
pub effect fn env_get(name: Str) -> [#Ok(Str) | #IoError(Str) | #NotFound]
/// Read one line from standard input.
pub effect fn read_line() -> [#Ok(Str) | #IoError(Str)]
/// Read one line from standard input.
pub effect fn stdin() -> [#Ok(Str) | #IoError(Str)]
/// Write text to standard output.
pub effect fn print(text: Str) -> [#Ok(()) | #IoError(Str)]
/// Write text to standard output.
pub effect fn stdout(text: Str) -> [#Ok(()) | #IoError(Str)]
/// Write text to standard error.
pub effect fn eprint(text: Str) -> [#Ok(()) | #IoError(Str)]
/// Write text to standard error.
pub effect fn stderr(text: Str) -> [#Ok(()) | #IoError(Str)]
