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
    List(Vec<String>),
    Num(u64),
    Handle(Object),
    Unit,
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
                            let closed = Resource {
                                header: 1,
                                object: handle.object.take(),
                            };
                            drop(closed);
                            Unit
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
                        (Read, Object::File(f)) => {
                            let mut buf = buffer(number(b))?;
                            let n = f.read(&mut buf)?;
                            buf.truncate(n);
                            Bytes(buf)
                        }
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
                        if matches!(op, Read | RecvFrom | Connect | Accept | Write | SendTo) =>
                    {
                        "Timeout"
                    }
                    io::ErrorKind::NotConnected
                        if matches!(
                            op,
                            Read | Write
                                | Close
                                | Accept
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
