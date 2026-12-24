//! Child process management.
pub opaque type ChildProcess = {}
/// Start a process. The argument array may be omitted.
pub effect fn spawn(command: Str, args: Array[Str]) -> [#Ok(ChildProcess) | #IoError(Str) | #NotFound]
/// Wait for termination and read the exit code.
pub effect fn ChildProcess.wait(self) -> [#Ok(Int) | #IoError(Str) | #Closed]
/// Terminate the child.
pub effect fn ChildProcess.kill(self) -> [#Ok(()) | #IoError(Str) | #Closed]
/// Close the handle.
pub effect fn ChildProcess.close(self) -> [#Ok(()) | #IoError(Str) | #Closed]
