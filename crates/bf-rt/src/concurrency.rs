//! A packet owns exactly one transferred value. Only its inline representation
//! is copied. Dropping a failed send, an abandoned result or a drained queue
//! uses the same descriptor as a normal Perceus drop.
use crate::*;
use std::collections::VecDeque;
use std::ptr;
use std::sync::atomic::AtomicI64;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

struct Packet {
    words: Vec<u128>,
    ops: Option<&'static TypeOps>,
}

impl Packet {
    fn empty(ops: &'static TypeOps) -> Self {
        Self {
            words: vec![0; ops.size.div_ceil(16).max(1)],
            ops: Some(ops),
        }
    }
    unsafe fn take(src: *const u8, ops: &'static TypeOps) -> Self {
        let mut p = Self::empty(ops);
        if ops.size != 0 {
            unsafe { ptr::copy_nonoverlapping(src, p.addr(), ops.size) }
        }
        p
    }
    fn addr(&mut self) -> *mut u8 {
        self.words.as_mut_ptr().cast()
    }
    unsafe fn write(mut self, out: *mut u8) {
        let ops = self.ops.take().unwrap();
        if ops.size != 0 {
            unsafe { ptr::copy_nonoverlapping(self.addr(), out, ops.size) }
        }
    }
}
impl Drop for Packet {
    fn drop(&mut self) {
        if let Some(ops) = self.ops.take() {
            unsafe { ops.drop_elem(self.addr()) }
        }
    }
}

// One absolute deadline covers both backpressure and waiting for a reply.
// Always inspect the predicate before declaring timeout, including for 0 ms.
#[derive(Clone, Copy)]
enum Wait {
    Block,
    Poll,
    Until(Instant),
}
impl Wait {
    fn timed(ms: u64) -> Self {
        Instant::now()
            .checked_add(Duration::from_millis(ms))
            .map(Self::Until)
            .unwrap_or(Self::Block)
    }
    fn sleep<'a, T>(
        self,
        cv: &Condvar,
        guard: MutexGuard<'a, T>,
        poll: &'static str,
    ) -> Result<MutexGuard<'a, T>, &'static str> {
        match self {
            Self::Block => Ok(cv.wait(guard).unwrap()),
            Self::Poll => Err(poll),
            Self::Until(end) => {
                let Some(left) = end.checked_duration_since(Instant::now()) else {
                    return Err("Timeout");
                };
                Ok(cv.wait_timeout(guard, left).unwrap().0)
            }
        }
    }
}

#[derive(Default)]
struct Queue {
    closed: bool,
    messages: VecDeque<Packet>,
}
struct Mailbox {
    cap: usize,
    queue: Mutex<Queue>,
    readable: Condvar,
    writable: Condvar,
}
impl Mailbox {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            queue: Mutex::default(),
            readable: Condvar::new(),
            writable: Condvar::new(),
        }
    }
    fn close(&self, drain: bool) {
        let mut q = self.queue.lock().unwrap();
        q.closed = true;
        let pending = drain.then(|| std::mem::take(&mut q.messages));
        drop(q);
        self.readable.notify_all();
        self.writable.notify_all();
        // Destructors can themselves close mailboxes. Never run one under this lock.
        drop(pending);
    }
    fn send(&self, p: Packet, wait: Wait) -> Result<(), &'static str> {
        let mut q = self.queue.lock().unwrap();
        while !q.closed && q.messages.len() >= self.cap {
            q = wait.sleep(&self.writable, q, "Full")?;
        }
        if q.closed {
            return Err("Closed");
        }
        q.messages.push_back(p);
        self.readable.notify_one();
        Ok(())
    }
    fn recv(&self, wait: Wait) -> Result<Packet, &'static str> {
        let mut q = self.queue.lock().unwrap();
        while !q.closed && q.messages.is_empty() {
            q = wait.sleep(&self.readable, q, "Empty")?;
        }
        let msg = q.messages.pop_front().ok_or("Closed")?;
        self.writable.notify_one();
        Ok(msg)
    }
}

enum Answer {
    Pending,
    Ready(Packet),
    Gone,
    NoReply,
    Replied,
}
struct Request {
    answer: Mutex<Answer>,
    changed: Condvar,
}
impl Request {
    fn send(&self, value: Packet) -> &'static str {
        let mut a = self.answer.lock().unwrap();
        match *a {
            Answer::Pending => {
                *a = Answer::Ready(value);
                self.changed.notify_one();
                "Ok"
            }
            Answer::Gone => "CallerGone",
            _ => "AlreadyReplied",
        }
    }
    fn wait(&self, wait: Wait) -> Result<Packet, &'static str> {
        let mut a = self.answer.lock().unwrap();
        loop {
            match *a {
                Answer::Ready(_) => {
                    let Answer::Ready(p) = std::mem::replace(&mut *a, Answer::Replied) else {
                        unreachable!()
                    };
                    return Ok(p);
                }
                Answer::NoReply => return Err("NoReply"),
                _ => {}
            }
            if let Wait::Until(end) = wait {
                let Some(left) = end.checked_duration_since(Instant::now()) else {
                    *a = Answer::Gone;
                    return Err("Timeout");
                };
                a = self.changed.wait_timeout(a, left).unwrap().0;
            } else {
                a = self.changed.wait(a).unwrap();
            }
        }
    }
}

#[repr(C)]
struct Reply {
    header: AtomicI64,
    request: Arc<Request>,
}
impl Drop for Reply {
    fn drop(&mut self) {
        let mut a = self.request.answer.lock().unwrap();
        if matches!(*a, Answer::Pending) {
            *a = Answer::NoReply;
            self.request.changed.notify_one();
        }
    }
}

// A detached worker can outlive the invoking compiler. Hold its immutable
// descriptors through destruction of the last unclaimed return packet.
pub type WorkerLease = std::sync::OnceLock<Box<dyn Send + Sync>>;
struct Output {
    value: Packet,
    _guard: Arc<WorkerLease>,
}
#[repr(C)]
struct Worker {
    header: AtomicI64,
    mailbox: Option<Arc<Mailbox>>,
    id: thread::ThreadId,
    join: Mutex<Option<JoinHandle<Output>>>,
}
impl Worker {
    fn check_self(&self) {
        if self.id == thread::current().id() {
            crate::panic_str("DeadlockError");
        }
    }
    fn send(&self, p: Packet, wait: Wait) -> Result<(), &'static str> {
        self.mailbox.as_ref().ok_or("Closed")?.send(p, wait)
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(m) = &self.mailbox {
            m.close(false);
        }
    }
}

pub(crate) fn allocate<T>(value: T) -> *mut T {
    unsafe {
        let p = bf_alloc(size_of::<T>(), align_of::<T>()).cast::<T>();
        p.write(value);
        p
    }
}
pub(crate) unsafe fn release_handle<T>(p: *mut u8) {
    if !p.is_null() {
        unsafe {
            weak::release(p.cast(), || {
                ptr::drop_in_place(p.cast::<T>());
                bf_free(p, size_of::<T>());
            })
        }
    }
}

pub fn handle_ops(kind: Trace) -> TypeOps {
    unsafe extern "C" fn dup(p: *const u8, _: *const TypeOps) {
        unsafe { bf_rt_rc_dup(*p.cast()) }
    }
    unsafe extern "C" fn release(p: *mut u8, ops: *const TypeOps) {
        unsafe {
            let obj = *p.cast::<*mut u8>();
            match (*ops).trace {
                Trace::Exclusive => release_handle::<crate::os::Resource>(obj),
                Trace::Thread => release_handle::<Worker>(obj),
                Trace::Reply => release_handle::<Reply>(obj),
                _ => unreachable!(),
            }
        }
    }
    unsafe extern "C" fn display(_: *const u8, ops: *const TypeOps) -> *mut BfBufHeader {
        alloc_str_from_rust(match unsafe { (*ops).trace } {
            Trace::Exclusive => "<OS handle>",
            Trace::Thread => "<Thread>",
            Trace::Reply => "<Reply>",
            _ => "<Inbox>",
        })
    }
    let managed = kind != Trace::Inbox;
    TypeOps {
        trace: kind,
        size: 8,
        align: 8,
        dup_fn: if managed { Some(dup) } else { None },
        drop_fn: if managed { Some(release) } else { None },
        eq_fn: OPS_U64.eq_fn,
        hash_fn: OPS_U64.hash_fn,
        to_str_fn: display,
        inner_a: ptr::null(),
        inner_b: ptr::null(),
        extra: 0,
    }
}

// Use the same concrete tag order and padding as pattern matching, including
// boxed results whose payload is larger than the inline layout limit.
pub(crate) unsafe fn arm(out: *mut u8, ops: *const TypeOps, name: &str) -> *mut u8 {
    unsafe {
        let d = &*((*ops).extra as *const VariantOpsDesc);
        let base = if d.is_boxed {
            let obj = bf_rt_alloc_box(d.alloc_size, 16);
            ptr::write_bytes(obj.add(8), 0, d.alloc_size - 8);
            *out.cast::<*mut u8>() = obj;
            obj
        } else {
            out
        };
        for i in 0..d.arms_len {
            let a = &*d.arms_ptr.add(i);
            if std::slice::from_raw_parts(a.name_ptr, a.name_len) == name.as_bytes() {
                *base.add(d.tag_offset) = i as u8;
                if a.payloads_len == 0 {
                    return base;
                }
                return base.add(d.payload_offset + (*a.payloads_ptr).offset);
            }
        }
        crate::panic_str("invalid mailbox result layout")
    }
}

type Entry = unsafe extern "C" fn(usize, usize, usize, *mut u8);
struct Environment(usize);
impl Drop for Environment {
    fn drop(&mut self) {
        unsafe { bf_rt_closure_drop(self.0 as *mut u8) }
    }
}

/// # Safety
/// Entry is a C adapter for the owned closure. Its result and the output
/// slot must match the supplied descriptors for the lifetime of the worker.
/// The caller must hold a strong Arc for the supplied WorkerLease pointer
/// throughout this call. The worker acquires its own reference before launch.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_conc_spawn(
    entry: Entry,
    code: usize,
    env: usize,
    cap: usize,
    ret: *const TypeOps,
    out: *mut u8,
    fallible: *const TypeOps,
    lease: *const WorkerLease,
    mailbox: u64,
) {
    let env = Environment(env);
    if mailbox != 0 && cap == 0 {
        if fallible.is_null() {
            crate::panic_str("SpawnFailed: mailbox capacity must be positive");
        }
        unsafe {
            *arm(out, fallible, "SpawnFailed").cast() =
                alloc_str_from_rust("mailbox capacity must be positive");
        }
        return;
    }
    let inbox = (cap != 0).then(|| Arc::new(Mailbox::new(cap)));
    let receiver = inbox.clone();
    let ret = unsafe { &*ret };
    let guard = unsafe {
        Arc::increment_strong_count(lease);
        Arc::from_raw(lease)
    };
    let task = thread::Builder::new().spawn(move || {
        let mut value = Packet::empty(ret);
        let addr = receiver.as_ref().map_or(0, |m| Arc::as_ptr(m) as usize);
        unsafe {
            entry(code, env.0, addr, value.addr());
        }
        // Release the worker's snapshots before measuring outgoing aliases.
        drop(env);
        unsafe { bf_rt_mark_shared(value.addr(), ret) };
        if let Some(m) = receiver {
            m.close(true);
        }
        Output {
            value,
            _guard: guard,
        }
    });
    unsafe {
        match task {
            Ok(j) => {
                let id = j.thread().id();
                let worker = allocate(Worker {
                    header: AtomicI64::new(-2),
                    mailbox: inbox,
                    id,
                    join: Mutex::new(Some(j)),
                });
                let dst = if fallible.is_null() {
                    out
                } else {
                    arm(out, fallible, "Ok")
                };
                *dst.cast() = worker;
            }
            Err(e) => {
                if fallible.is_null() {
                    crate::panic_str(&format!("SpawnFailed: {e}"));
                }
                *arm(out, fallible, "SpawnFailed").cast() = alloc_str_from_rust(&e.to_string());
            }
        }
    }
}

/// # Safety
/// The caller borrows a live Thread and must pass the returned waiter
/// exactly once to bf_rt_conc_call together with the constructed message.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_reply_new(worker: *const u8, waiter: *mut usize) -> usize {
    unsafe { (&*worker.cast::<Worker>()).check_self() };
    let request = Arc::new(Request {
        answer: Mutex::new(Answer::Pending),
        changed: Condvar::new(),
    });
    unsafe {
        *waiter = Arc::into_raw(request.clone()) as usize;
    }
    allocate(Reply {
        header: AtomicI64::new(-2),
        request,
    }) as usize
}

#[repr(u64)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MailOp {
    Send,
    TrySend,
    Ask,
    AskTimeout,
    Close,
    Join,
    TryJoin,
    Recv,
    TryRecv,
    RecvTimeout,
    Reply,
}

/// # Safety
/// The operation determines the borrowed handle type, input and output
/// layouts. A send consumes its packet even on timeout or close.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_conc_call(
    op: MailOp,
    handle: *const u8,
    input: *const u8,
    input_ops: *const TypeOps,
    ms: u64,
    waiter: usize,
    out: *mut u8,
    ops: *const TypeOps,
) {
    use MailOp::*;
    let wait = match op {
        TryRecv | TrySend => Wait::Poll,
        RecvTimeout | AskTimeout => Wait::timed(ms),
        _ => Wait::Block,
    };
    unsafe {
        let status = |name: &str| {
            arm(out, ops, name);
        };
        let receive = |tag: &str, r: Result<Packet, &str>| match r {
            Ok(p) => p.write(arm(out, ops, tag)),
            Err(e) => status(e),
        };
        match op {
            Recv | TryRecv | RecvTimeout => receive("Msg", (&*handle.cast::<Mailbox>()).recv(wait)),
            Reply => {
                let p = Packet::take(input, &*input_ops);
                status(
                    (&*handle.cast::<crate::concurrency::Reply>())
                        .request
                        .send(p),
                );
            }
            _ => {
                let worker = &*handle.cast::<Worker>();
                match op {
                    Close => {
                        if let Some(m) = &worker.mailbox {
                            m.close(false);
                        }
                    }
                    Join | TryJoin => {
                        worker.check_self();
                        let j = worker.join.lock().unwrap().take();
                        if let Some(j) = j {
                            let output = j
                                .join()
                                .unwrap_or_else(|_| crate::panic_str("worker panicked"));
                            let dst = if op == TryJoin {
                                arm(out, ops, "Ok")
                            } else {
                                out
                            };
                            output.value.write(dst);
                        } else if op == TryJoin {
                            status("AlreadyJoined");
                        } else {
                            crate::panic_str("AlreadyJoinedError");
                        }
                    }
                    Send | TrySend | Ask | AskTimeout => {
                        let caller = (waiter != 0).then(|| Arc::from_raw(waiter as *const Request));
                        let p = Packet::take(input, &*input_ops);
                        match worker.send(p, wait) {
                            Err(e) => {
                                // An effectful builder can forward a reply before
                                // enqueue. Surviving aliases must see CallerGone.
                                if let Some(caller) = caller {
                                    let mut answer = caller.answer.lock().unwrap();
                                    if matches!(*answer, Answer::Pending) {
                                        *answer = Answer::Gone;
                                    }
                                }
                                status(e);
                            }
                            Ok(()) => {
                                if let Some(caller) = caller {
                                    receive("Ok", caller.wait(wait));
                                } else {
                                    status("Ok");
                                }
                            }
                        }
                    }
                    _ => unreachable!(),
                }
            }
        }
    }
}
