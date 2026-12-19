//! OS resources are ordinary local RC objects. Transfer checks the complete
//! graph for external aliases. All methods borrow the handle, including close.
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
static ARGS: OnceLock<Vec<String>> = OnceLock::new();
pub fn set_args(args: &[String]) {
    let _ = ARGS.set(args.to_vec());
}
fn strings(items: impl IntoIterator<Item = String>) -> *mut BfBufHeader {
    let mut v = bf_rt_vec_new();
    for s in items {
        let ptr = alloc_str_from_rust(&s);
        v = unsafe { bf_rt_vec_push(v, (&raw const ptr).cast(), &OPS_STR) }
    }
    v
}
#[unsafe(no_mangle)]
pub extern "C" fn bf_rt_args() -> *mut BfBufHeader {
    strings(ARGS.get().cloned().unwrap_or_default())
}
enum Object {
    File(fs::File),
    Tcp(TcpStream),
    Tls(Box<tls::Tls>),
    Listener(TcpListener),
    Udp(UdpSocket),
    Process(Child),
}
#[repr(C)]
pub(crate) struct Resource {
    header: i64,
    object: Option<Object>,
}
impl Drop for Resource {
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
enum Output {
    Text(String),
    Bytes(Vec<u8>),
    Buffer(BfBytes),
    List(Vec<String>),
    Num(u64),
    Handle(Object),
    Unit,
}
// Read directly into the final RC allocation. Read requires initialized
// memory, even when the OS usually overwrites the entire destination.
fn read_buffer(file: &mut fs::File, cap: usize) -> io::Result<BfBytes> {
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
            let compact = bf_alloc_bytes(data, len);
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
        Ok(BfBytes {
            buf,
            offset: 0,
            len,
        })
    }
}

fn buffer(n: usize) -> io::Result<Vec<u8>> {
    let mut b = Vec::new();
    b.try_reserve_exact(n).map_err(io::Error::other)?;
    b.resize(n, 0);
    Ok(b)
}
/// # Safety
/// Inputs point at live borrowed slots with layouts selected by the operation.
/// The output descriptor must describe the compiler's corresponding result.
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
        let data = |p: *const u8| bytes_as_slice(&*p.cast());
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
            Bytes(b) => {
                *ptr.cast() = BfBytes {
                    buf: bf_alloc_bytes(b.as_ptr(), b.len()),
                    offset: 0,
                    len: b.len(),
                }
            }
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
