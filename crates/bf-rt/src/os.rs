//! OS runtime bridge: CLI arguments, environment, stdio, filesystem, networking,
//! child processes, clocks, and OS entropy.
//!
//! # Ownership & Concurrency Model
//! OS resources are ordinary thread-local RC objects ([`Resource`], initialized
//! with `header = 1`) tagged with [`Trace::Exclusive`]. During cross-thread
//! transfer, [`crate::transfer`] checks the complete reachable object graph for
//! external aliases so an OS handle can never be shared concurrently across
//! threads.
//!
//! Every handle method borrows the handle (`*mut Resource`), including
//! [`OsOp::Close`], which takes the inner [`Object`] out of `Option<Object>` so
//! subsequent operations observe `"Closed"` while the outer handle stays valid
//! until its reference count reaches zero.
//!
//! # ABI Surface
//! - [`set_args`]: Called once by the host/startup code (e.g., `bf-standalone`)
//!   before entering Blowfish code.
//! - [`bf_rt_args`]: C-ABI entry point returning CLI arguments as a `Vec[Str]`.
//! - [`bf_rt_os_call`]: Unified C-ABI dispatcher for every [`bf_hir::OsOp`]
//!   variant emitted by `bf-codegen::rt_abi`. Fallible operations populate a
//!   caller-provided variant slot via [`concurrency::arm`] (`"Ok"`, `"NotFound"`,
//!   `"Timeout"`, `"Closed"`, or `"IoError"`); infallible operations
//!   ([`OsOp::Now`], [`OsOp::Monotonic`], [`OsOp::Random`], [`OsOp::Sleep`], and
//!   [`OsOp::Exists`]) write directly to `out`.

use crate::*;
use bf_hir::OsOp;
use std::{
    fs,
    io::{self, Read, Write},
    net::{TcpListener, TcpStream, ToSocketAddrs, UdpSocket},
    process::{Child, Command},
    sync::OnceLock,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Process-wide command-line arguments captured once at startup by [`set_args`].
static ARGS: OnceLock<Vec<String>> = OnceLock::new();

/// Stores the process command-line arguments returned by [`bf_rt_args`].
///
/// Only the first call takes effect; subsequent calls are silently ignored.
pub fn set_args(args: &[String]) {
    let _ = ARGS.set(args.to_vec());
}

/// Materializes an iterator of Rust `String` values into a newly allocated
/// Blowfish `Array[Str]` (`*mut BfBufHeader`).
fn strings(items: impl IntoIterator<Item = String>) -> *mut BfBufHeader {
    let ptrs: Vec<*mut BfBufHeader> = items.into_iter().map(|s| alloc_str_from_rust(&s)).collect();
    unsafe { crate::array_rt::alloc_str_array(&ptrs) }
}

/// C-ABI entry point returning the configured CLI arguments as a fresh `Array[Str]`.
///
/// Returns an empty `Array[Str]` if [`set_args`] has not been called.
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_args() -> *mut BfBufHeader {
    strings(ARGS.get().cloned().unwrap_or_default())
}

/// Live OS object stored inside a [`Resource`] handle.
enum Object {
    /// Open filesystem handle (read-only or read/write).
    File(fs::File),
    /// Connected plaintext TCP stream.
    Tcp(TcpStream),
    /// Connected TLS stream, boxed to keep `Object` compact.
    Tls(Box<tls::Tls>),
    /// Bound TCP listening socket (accepts plaintext or TLS connections).
    Listener(TcpListener),
    /// Bound UDP datagram socket.
    Udp(UdpSocket),
    /// Spawned child process handle.
    Process(Child),
}

/// Heap-allocated, thread-local RC wrapper around an optional OS [`Object`].
///
/// # Layout & Invariants
/// - The leading `header: i64` matches [`BfHeader`] so Perceus RC helpers and
///   [`concurrency::release_handle`] can manage the handle uniformly. Because
///   OS handles carry [`Trace::Exclusive`], `header` remains thread-local
///   (`>= 1`) rather than transitioning to negative shared/atomic RC.
/// - `object` is `Some` while open and `None` after [`OsOp::Close`] or during
///   drop. Keeping the handle shell alive after close preserves borrowed-handle
///   semantics for any remaining local aliases.
#[repr(C)]
pub(crate) struct Resource {
    /// Thread-local Perceus reference count header (initialized to `1`).
    header: i64,
    /// Owned OS object, or `None` once closed or taken for destruction.
    object: Option<Object>,
}

impl Drop for Resource {
    /// Reaps any still-running child process on a detached thread to avoid
    /// blocking the caller or leaving a zombie process on Unix.
    fn drop(&mut self) {
        if let Some(Object::Process(mut child)) = self.object.take() {
            // Dropping a running child must not block or leave a zombie on Unix.
            if child.try_wait().ok().flatten().is_none() {
                let _ = std::thread::Builder::new().spawn(move || {
                    let _ = child.wait();
                });
            }
        }
    }
}

/// Internal result representation produced by [`bf_rt_os_call`] before
/// marshaling into the caller's `out` slot.
enum Output {
    /// UTF-8 string allocated as a Blowfish `Str`.
    Text(String),
    /// Owned Rust byte buffer copied into a fresh `Array[u8]` allocation on return.
    Bytes(Vec<u8>),
    /// Pre-built `Array[u8]` (`*mut BfBufHeader`) already backed by a final RC buffer.
    Buffer(*mut BfBufHeader),
    /// List of UTF-8 strings converted into a Blowfish `Array[Str]`.
    List(Vec<String>),
    /// 64-bit unsigned scalar (timestamps, durations, byte counts, exit codes, RNG output).
    Num(u64),
    /// Newly created OS object wrapped into a `header = 1` [`Resource`].
    Handle(Object),
    /// No payload (used for side-effecting ops and [`OsOp::Exists`], which writes `out` directly).
    Unit,
}

/// Reads up to `cap` bytes from `file` directly into a final [`BfBufHeader`] RC
/// allocation, returning an `Array[u8]` (`*mut BfBufHeader`) spanning the bytes actually read.
///
/// On EOF (`len == 0`) or heavily under-filled reads (`len < cap / 4`), the
/// bytes are compacted via [`crate::array_rt::alloc_u8_array`] (which returns the immortal empty
/// sentinel at EOF) and the oversized temporary buffer is freed so short reads
/// do not pin large allocations.
///
/// # Errors
/// Returns an `io::Error` if `cap + size_of::<BfBufHeader>()` exceeds
/// `isize::MAX`, if [`try_alloc`] fails (avoiding a process abort on OOM), or
/// if `file.read` fails (in which case the temporary allocation is freed).
// Read directly into the final RC allocation. Read requires initialized
// memory, even when the OS usually overwrites the entire destination.
fn read_buffer(file: &mut fs::File, cap: usize) -> io::Result<*mut BfBufHeader> {
    let header = size_of::<BfBufHeader>();
    let size = cap
        .checked_add(header)
        .filter(|&n| n <= isize::MAX as usize)
        .ok_or_else(|| io::Error::other("read buffer too large"))?;
    unsafe {
        let raw = try_alloc(size, align_of::<BfBufHeader>())
            .ok_or_else(|| io::Error::other("read buffer allocation failed"))?;
        let data = raw.add(header);
        data.write_bytes(0, cap);
        let len = match file.read(std::slice::from_raw_parts_mut(data, cap)) {
            Ok(n) => n,
            Err(e) => {
                bf_free(raw, size);
                return Err(e);
            }
        };
        // Keep EOF immortal and avoid pinning large allocations on short reads.
        let buf = if len == 0 || len < cap / 4 {
            let compact = crate::array_rt::alloc_u8_array(data, len);
            bf_free(raw, size);
            compact
        } else {
            let buf = raw.cast::<BfBufHeader>();
            buf.write(BfBufHeader {
                header: 1,
                cap,
                len,
            });
            buf
        };
        Ok(buf)
    }
}

/// Allocates a zero-initialized `Vec<u8>` of exactly `n` bytes, turning
/// reservation failures into recoverable `io::Error` values instead of aborting.
fn buffer(n: usize) -> io::Result<Vec<u8>> {
    let mut b = Vec::new();
    b.try_reserve_exact(n).map_err(io::Error::other)?;
    b.resize(n, 0);
    Ok(b)
}

/// C-ABI dispatcher for all runtime [`OsOp`] operations.
///
/// # Arguments
/// - `op`: Operation discriminant selecting both the OS call and the expected
///   layouts of `a`, `b`, `c`, and `out`.
/// - `a`, `b`, `c`: Pointers to live borrowed input slots (`Str` pointer,
///   `BfBytes`, `usize`, `*mut Resource`, or nullable `Vec[Str]` for
///   [`OsOp::Spawn`]). Unused pointers may be null.
/// - `out`: Destination slot for the result value. For infallible operations
///   ([`OsOp::Now`], [`OsOp::Monotonic`], [`OsOp::Random`], [`OsOp::Sleep`],
///   and [`OsOp::Exists`]), the result is written directly here; for all other
///   operations, `out` receives a tagged variant initialized via
///   [`concurrency::arm`].
/// - `ops`: Variant [`TypeOps`] descriptor matching `out` (ignored for
///   infallible operations).
///
/// # Error Mapping
/// I/O errors are classified into operation-specific variant tags so callers
/// can match common failure modes structurally:
/// - `"NotFound"`: `ErrorKind::NotFound` on lookup/path/spawn ops.
/// - `"Timeout"`: `WouldBlock`/`TimedOut` on blocking socket/TLS ops.
/// - `"Closed"`: `NotConnected` (including already-closed handles) on handle ops.
/// - `"IoError"`: all other failures, carrying `e.to_string()` as a `Str` payload.
///
/// # Panics
/// Calls [`panic_str`] (exiting with code `101`) if [`OsOp::Random`] cannot
/// obtain OS entropy, because `Random` is infallible at the ABI boundary
/// (unlike [`OsOp::Fill`], which returns `"IoError"`).
///
/// # Safety
/// Inputs must point at live borrowed slots with layouts selected by `op`.
/// `out` must be writable and sized for the result, and `ops` must describe the
/// compiler's corresponding variant layout for every fallible operation.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_os_call(
    op: OsOp,
    a: *const u8,
    b: *const u8,
    c: *const u8,
    out: *mut u8,
    ops: *const TypeOps,
) {
    use OsOp::*;
    use Output::{Bytes, Handle, Num, Text, Unit};
    unsafe {
        let text = |p: *const u8| str_as_rust(*p.cast());
        let data = |p: *const u8| {
            let hdr = *p.cast::<*const BfBufHeader>();
            if hdr.is_null() || (*hdr).len == 0 {
                &[][..]
            } else {
                std::slice::from_raw_parts(hdr.add(1).cast::<u8>(), (*hdr).len)
            }
        };
        let number = |p: *const u8| *p.cast::<usize>();
        let run = || -> io::Result<Output> {
            Ok(match op {
                Env => Text(std::env::var(text(a)).map_err(|e| match e {
                    std::env::VarError::NotPresent => io::ErrorKind::NotFound.into(),
                    _ => io::Error::other(e),
                })?),
                ReadLine => {
                    let mut s = String::new();
                    io::stdin().read_line(&mut s)?;
                    if s.ends_with('\n') {
                        s.pop();
                        if s.ends_with('\r') {
                            s.pop();
                        }
                    }
                    Text(s)
                }
                Print | Eprint => {
                    let mut stream: Box<dyn io::Write> = if op == Print {
                        Box::new(io::stdout())
                    } else {
                        Box::new(io::stderr())
                    };
                    stream.write_all(text(a).as_bytes())?;
                    stream.flush()?;
                    Unit
                }
                ReadText => Text(fs::read_to_string(text(a))?),
                WriteText => {
                    fs::write(text(a), text(b))?;
                    Unit
                }
                AppendText => {
                    fs::OpenOptions::new()
                        .append(true)
                        .create(true)
                        .open(text(a))?
                        .write_all(text(b).as_bytes())?;
                    Unit
                }
                ReadBytes => Bytes(fs::read(text(a))?),
                WriteBytes => {
                    fs::write(text(a), data(b))?;
                    Unit
                }
                Create => Handle(Object::File(
                    fs::OpenOptions::new()
                        .create(true)
                        .truncate(true)
                        .write(true)
                        .read(true)
                        .open(text(a))?,
                )),
                Open => Handle(Object::File(fs::File::open(text(a))?)),
                Delete => {
                    let path = text(a);
                    // Inspect symlink metadata so a link to a directory is unlinked rather than
                    // triggering remove_dir on its target.
                    if fs::symlink_metadata(path)?.is_dir() {
                        fs::remove_dir(path)?
                    } else {
                        fs::remove_file(path)?
                    }
                    Unit
                }
                Rename => {
                    fs::rename(text(a), text(b))?;
                    Unit
                }
                List => {
                    let mut names = fs::read_dir(text(a))?
                        .map(|e| e.map(|e| e.file_name().to_string_lossy().to_string()))
                        .collect::<io::Result<Vec<_>>>()?;
                    names.sort();
                    Output::List(names)
                }
                Mkdir => {
                    fs::create_dir_all(text(a))?;
                    Unit
                }
                Stat => Num(fs::metadata(text(a))?.len()),
                Exists => {
                    // Exists is infallible and writes a raw 0/1 byte directly to `out`.
                    *out = std::path::Path::new(text(a)).exists() as u8;
                    return Ok(Unit);
                }
                Dns => Output::List(
                    (text(a), 0)
                        .to_socket_addrs()?
                        .map(|s| s.ip().to_string())
                        .collect(),
                ),
                Connect => Handle(Object::Tcp(TcpStream::connect(text(a))?)),
                TlsConnect => Handle(Object::Tls(tls::Tls::connect(
                    text(a),
                    number(b) as u64,
                    data(c),
                )?)),
                Bind => Handle(Object::Listener(TcpListener::bind(text(a))?)),
                UdpBind => Handle(Object::Udp(UdpSocket::bind(text(a))?)),
                Spawn => {
                    let mut cmd = Command::new(text(a));
                    if !b.is_null() {
                        // Arguments arrive as a Blowfish Vec[Str]: 8-byte *mut BfBufHeader
                        // elements laid out immediately after the BfBufHeader prefix.
                        let v = *b.cast::<*const BfBufHeader>();
                        for i in 0..(*v).len {
                            cmd.arg(text(v.add(1).cast::<u8>().add(i * 8)));
                        }
                    }
                    Handle(Object::Process(cmd.spawn()?))
                }
                Now => Num(SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64),
                Monotonic => {
                    // Anchor elapsed milliseconds to the first call in this process.
                    static START: OnceLock<Instant> = OnceLock::new();
                    Num(START.get_or_init(Instant::now).elapsed().as_millis() as u64)
                }
                Sleep => {
                    std::thread::sleep(Duration::from_millis(number(a) as u64));
                    Unit
                }
                Random => {
                    Num(getrandom::u64().unwrap_or_else(|_| panic_str("OS entropy unavailable")))
                }
                Fill => {
                    let mut buf = buffer(number(a))?;
                    getrandom::fill(&mut buf)
                        .map_err(|_| io::Error::other("OS entropy unavailable"))?;
                    Bytes(buf)
                }
                _ => {
                    let handle = &mut **a.cast::<*mut Resource>();
                    let Some(obj) = handle.object.as_mut() else {
                        return Err(io::ErrorKind::NotConnected.into());
                    };
                    match (op, obj) {
                        (Close, _) => {
                            // Detach the object before attempting graceful TLS shutdown so an
                            // error from close_notify still leaves the handle closed and ensures
                            // the underlying socket is dropped immediately.
                            let mut closed = Resource {
                                header: 1,
                                object: handle.object.take(),
                            };
                            if let Some(Object::Tls(stream)) = closed.object.as_mut() {
                                stream.close()?;
                            }
                            drop(closed);
                            Unit
                        }
                        (TlsAccept, Object::Listener(l)) => {
                            Handle(Object::Tls(tls::Tls::accept(l, data(b), data(c))?))
                        }
                        (LocalAddr, Object::Tls(s)) => Text(s.socket.local_addr()?.to_string()),
                        (Timeout, Object::Tls(s)) => {
                            s.socket
                                .set_read_timeout(Some(Duration::from_millis(number(b) as u64)))?;
                            Unit
                        }
                        (Write, Object::Tls(s)) => {
                            s.write_all(data(b))?;
                            Unit
                        }
                        (Read, Object::Tls(s)) => {
                            let mut buf = buffer(number(b))?;
                            let n = s.read(&mut buf)?;
                            buf.truncate(n);
                            Bytes(buf)
                        }
                        (Accept, Object::Listener(l)) => Handle(Object::Tcp(l.accept()?.0)),
                        (LocalAddr, Object::Listener(l)) => Text(l.local_addr()?.to_string()),
                        (LocalAddr, Object::Tcp(s)) => Text(s.local_addr()?.to_string()),
                        (LocalAddr, Object::Udp(s)) => Text(s.local_addr()?.to_string()),
                        (Write, Object::Tcp(s)) => {
                            s.write_all(data(b))?;
                            Unit
                        }
                        (Write, Object::File(f)) => {
                            f.write_all(data(b))?;
                            Unit
                        }
                        (Read, Object::File(f)) => Output::Buffer(read_buffer(f, number(b))?),
                        (Read, Object::Tcp(s)) => {
                            let mut buf = buffer(number(b))?;
                            let n = s.read(&mut buf)?;
                            buf.truncate(n);
                            Bytes(buf)
                        }
                        (SendTo, Object::Udp(s)) => Num(s.send_to(data(c), text(b))? as u64),
                        (RecvFrom, Object::Udp(s)) => {
                            let mut buf = buffer(number(b))?;
                            let n = s.recv_from(&mut buf)?.0;
                            buf.truncate(n);
                            Bytes(buf)
                        }
                        (Timeout, Object::Udp(s)) => {
                            s.set_read_timeout(Some(Duration::from_millis(number(b) as u64)))?;
                            Unit
                        }
                        (Timeout, Object::Tcp(s)) => {
                            s.set_read_timeout(Some(Duration::from_millis(number(b) as u64)))?;
                            Unit
                        }
                        (Wait, Object::Process(child)) => {
                            // Signal-terminated processes lack a numeric exit code on Unix;
                            // encode that as -1 in the u64 result slot.
                            Num(child.wait()?.code().unwrap_or(-1) as u64)
                        }
                        (Kill, Object::Process(child)) => {
                            child.kill()?;
                            Unit
                        }
                        _ => return Err(io::Error::other("wrong OS handle")),
                    }
                }
            })
        };
        let result = run();
        let v = match result {
            Ok(v) => v,
            Err(e) => {
                // Only map ErrorKinds that are meaningful for the invoked operation; other
                // failures fall back to "IoError" with the OS diagnostic string.
                let tag = match e.kind() {
                    io::ErrorKind::NotFound
                        if matches!(
                            op,
                            Env | ReadText
                                | ReadBytes
                                | Open
                                | Delete
                                | Rename
                                | List
                                | Stat
                                | Spawn
                        ) =>
                    {
                        "NotFound"
                    }
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        if matches!(
                            op,
                            Read | RecvFrom
                                | Connect
                                | TlsConnect
                                | TlsAccept
                                | Accept
                                | Write
                                | SendTo
                        ) =>
                    {
                        "Timeout"
                    }
                    io::ErrorKind::NotConnected
                        if matches!(
                            op,
                            Read | Write
                                | Close
                                | Accept
                                | TlsAccept
                                | LocalAddr
                                | Timeout
                                | SendTo
                                | RecvFrom
                                | Wait
                                | Kill
                        ) =>
                    {
                        "Closed"
                    }
                    _ => "IoError",
                };
                let ptr = concurrency::arm(out, ops, tag);
                if tag == "IoError" {
                    *ptr.cast() = alloc_str_from_rust(&e.to_string())
                }
                return;
            }
        };
        let ptr = if matches!(op, Now | Monotonic | Random | Sleep | Exists) {
            out
        } else {
            concurrency::arm(out, ops, "Ok")
        };
        match v {
            Text(s) => *ptr.cast() = alloc_str_from_rust(&s),
            Output::Buffer(b) => *ptr.cast() = b,
            Bytes(b) => *ptr.cast() = crate::array_rt::alloc_u8_array(b.as_ptr(), b.len()),
            Output::List(v) => *ptr.cast() = strings(v),
            Num(n) => *ptr.cast::<u64>() = n,
            Handle(obj) => {
                *ptr.cast() = concurrency::allocate(Resource {
                    header: 1,
                    object: Some(obj),
                })
            }
            Unit => {}
        }
    }
}
