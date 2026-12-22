//! Thread, mailbox, and request/reply concurrency runtime for Blowfish.
//!
//! This module implements worker spawning, bounded message passing, one-shot
//! synchronous ask/reply exchanges, and the runtime `TypeOps` descriptors for
//! managed concurrency handles (`Thread`, `Reply`, `Exclusive`) as well as
//! borrowed worker-local `Inbox` handles.
//!
//! A [`Packet`] owns exactly one transferred value; only its inline
//! representation is copied into or out of the packet. Dropping a failed send,
//! an abandoned result, or a drained queue uses the same [`TypeOps`] descriptor
//! as a normal Perceus drop.
//!
//! Thread-shared heap handles ([`Worker`] and [`Reply`]) start with an atomic
//! inline header value of `-2` (representing one strong reference under the
//! runtime's negative-even shared RC encoding) and are released via
//! [`weak::release`].
use crate::*;
use std::collections::VecDeque;
use std::ptr;
use std::sync::atomic::AtomicI64;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Single-owner inline carrier for one transferred Blowfish value.
///
/// Ownership is tracked by `ops`: it is `Some` while the packet owns a live
/// initialized value, and cleared to `None` when moved out via [`Self::write`]
/// or destroyed in [`Drop::drop`] so the element destructor runs at most once.
struct Packet {
    /// Backing storage sized in 16-byte chunks so inline payloads satisfy up to
    /// 16-byte alignment requirements and `addr` stays valid for zero-sized types.
    words: Vec<u128>,
    /// Type descriptor for the contained value, or `None` after ownership transfer/drop.
    ops: Option<&'static TypeOps>,
}

impl Packet {
    /// Allocates a zero-initialized packet sized for a value described by `ops`.
    ///
    /// At least one 16-byte word is always allocated so [`Self::addr`] returns a
    /// valid, aligned pointer even when `ops.size == 0`.
    fn empty(ops: &'static TypeOps) -> Self {
        Self {
            words: vec![0; ops.size.div_ceil(16).max(1)],
            ops: Some(ops),
        }
    }

    /// Moves an initialized value out of `src` into a new owning [`Packet`].
    ///
    /// Only the inline representation (`ops.size` bytes) is copied; any
    /// heap-allocated payload ownership transfers into the packet.
    ///
    /// # Safety
    /// If `ops.size != 0`, `src` must be valid for reads of `ops.size` bytes
    /// and contain an initialized value matching `ops`. The caller relinquishes
    /// ownership of `src` and must not drop or reuse it afterward.
    unsafe fn take(src: *const u8, ops: &'static TypeOps) -> Self {
        let mut p = Self::empty(ops);
        if ops.size != 0 {
            unsafe { ptr::copy_nonoverlapping(src, p.addr(), ops.size) }
        }
        p
    }

    /// Returns a mutable byte pointer to the start of the packet's inline storage.
    fn addr(&mut self) -> *mut u8 {
        self.words.as_mut_ptr().cast()
    }

    /// Consumes the packet and moves its inline bytes into `out` without running `drop_elem`.
    ///
    /// # Safety
    /// If the packet's `ops.size != 0`, `out` must be valid for writes of
    /// `ops.size` bytes and must not overlap the packet's backing buffer.
    /// The caller assumes ownership of the transferred value.
    unsafe fn write(mut self, out: *mut u8) {
        let ops = self.ops.take().unwrap();
        if ops.size != 0 {
            unsafe { ptr::copy_nonoverlapping(self.addr(), out, ops.size) }
        }
    }
}
impl Drop for Packet {
    /// Runs the stored type descriptor's destructor if ownership was never moved out.
    fn drop(&mut self) {
        if let Some(ops) = self.ops.take() {
            unsafe { ops.drop_elem(self.addr()) }
        }
    }
}

/// Waiting strategy for mailbox operations and request/reply waits.
///
/// One absolute deadline covers both backpressure and waiting for a reply.
/// Callers always inspect the condition predicate before declaring timeout,
/// including when the requested duration is `0 ms`.
#[derive(Clone, Copy)]
enum Wait {
    /// Block indefinitely until the predicate changes.
    Block,
    /// Never sleep; fail immediately with the caller-supplied status tag.
    Poll,
    /// Wait until an absolute monotonic deadline.
    Until(Instant),
}
impl Wait {
    /// Builds a deadline `ms` milliseconds from now, falling back to [`Self::Block`]
    /// if adding the duration would overflow [`Instant`].
    fn timed(ms: u64) -> Self {
        Instant::now()
            .checked_add(Duration::from_millis(ms))
            .map(Self::Until)
            .unwrap_or(Self::Block)
    }

    /// Waits on `cv` according to this policy while holding `guard`.
    ///
    /// # Arguments
    /// * `cv` - Condition variable to sleep on.
    /// * `guard` - Mutex guard protecting the predicate being awaited.
    /// * `poll` - Status string returned immediately under [`Self::Poll`] (e.g., `"Full"` or `"Empty"`).
    ///
    /// # Errors
    /// Returns `Err(poll)` for [`Self::Poll`], or `Err("Timeout")` when a
    /// [`Self::Until`] deadline has already expired.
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

/// Mutable queue state guarded by [`Mailbox::queue`].
#[derive(Default)]
struct Queue {
    /// Once set, no new messages may be enqueued.
    closed: bool,
    /// Buffered packets in FIFO order.
    messages: VecDeque<Packet>,
}

/// Bounded message queue connecting senders to a worker's inbox.
///
/// Senders wait on `writable` when the queue reaches `cap`, and receivers wait
/// on `readable` while the queue is empty and open.
struct Mailbox {
    /// Maximum number of buffered packets before senders experience backpressure.
    cap: usize,
    /// Lock protecting queue closure state and buffered messages.
    queue: Mutex<Queue>,
    /// Signaled when a packet is enqueued or the mailbox is closed.
    readable: Condvar,
    /// Signaled when a packet is dequeued or the mailbox is closed.
    writable: Condvar,
}
impl Mailbox {
    /// Creates an open, empty mailbox with maximum capacity `cap`.
    fn new(cap: usize) -> Self {
        Self {
            cap,
            queue: Mutex::default(),
            readable: Condvar::new(),
            writable: Condvar::new(),
        }
    }

    /// Marks the mailbox closed and wakes all blocked senders and receivers.
    ///
    /// When `drain` is `true` (used on worker exit), all queued packets are
    /// extracted and dropped after releasing the lock. When `drain` is `false`
    /// (used by explicit close or dropping a [`Worker`] handle), previously
    /// enqueued packets remain readable by the worker.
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

    /// Enqueues `p` according to `wait`.
    ///
    /// # Errors
    /// Returns `Err("Closed")` if the mailbox is closed before or during the wait,
    /// `Err("Full")` on [`Wait::Poll`] when at capacity, or `Err("Timeout")` if
    /// the deadline expires. On error, `p` is dropped by this function.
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

    /// Dequeues the next packet in FIFO order according to `wait`.
    ///
    /// Packets already queued prior to [`Self::close`] with `drain == false`
    /// are still returned before `Err("Closed")` is reported.
    ///
    /// # Errors
    /// Returns `Err("Closed")` when the mailbox is closed and empty,
    /// `Err("Empty")` on [`Wait::Poll`] when empty, or `Err("Timeout")` if the
    /// deadline expires.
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

/// Lifecycle states of a one-shot [`Request`] reply slot.
enum Answer {
    /// No reply has been sent and the caller is still waiting (or about to wait).
    Pending,
    /// A reply packet was delivered and is awaiting collection by the caller.
    Ready(Packet),
    /// The caller abandoned the request (timed out or failed to enqueue).
    Gone,
    /// All [`Reply`] handles were dropped before sending a response.
    NoReply,
    /// The caller already consumed the delivered reply.
    Replied,
}

/// Shared rendezvous cell for a single request/reply (`Ask` / `AskTimeout`) call.
struct Request {
    /// Current state protected by a mutex.
    answer: Mutex<Answer>,
    /// Signaled whenever `answer` transitions out of [`Answer::Pending`].
    changed: Condvar,
}
impl Request {
    /// Attempts to fulfill the request with `value`.
    ///
    /// Returns `"Ok"` if delivered, `"CallerGone"` if the caller already timed
    /// out or failed to send, or `"AlreadyReplied"` if a reply was previously
    /// recorded or consumed. Unaccepted packets are dropped on return.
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

    /// Waits for the reply packet according to `wait`.
    ///
    /// Checks for [`Answer::Ready`] or [`Answer::NoReply`] before checking the
    /// deadline so an already-available answer wins over an expired timeout.
    /// Non-[`Wait::Until`] policies block indefinitely (request/reply calls only
    /// pass [`Wait::Block`] or [`Wait::Until`]).
    ///
    /// # Errors
    /// Returns `Err("NoReply")` if every [`Reply`] handle was dropped before
    /// replying, or `Err("Timeout")` if the deadline expires (transitioning the
    /// state to [`Answer::Gone`] so late senders observe `"CallerGone"`).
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

/// Managed Blowfish handle wrapping the responder side of a [`Request`].
///
/// The leading `header` field matches the runtime's `BfHeader` layout and is
/// initialized to `-2` (one strong shared reference) for cross-thread RC.
#[repr(C)]
struct Reply {
    /// Atomic inline reference count header (`-2` = 1 shared strong owner).
    header: AtomicI64,
    /// Shared request state completed via [`MailOp::Reply`].
    request: Arc<Request>,
}
impl Drop for Reply {
    /// Marks the request as [`Answer::NoReply`] if it was never answered, waking the caller.
    fn drop(&mut self) {
        let mut a = self.request.answer.lock().unwrap();
        if matches!(*a, Answer::Pending) {
            *a = Answer::NoReply;
            self.request.changed.notify_one();
        }
    }
}

/// Lifetime guard holding immutable compiled descriptors for a detached worker.
///
/// A detached worker can outlive the invoking compiler; holding an
/// `Arc<WorkerLease>` ensures those descriptors remain valid through the
/// destruction of the last unclaimed return [`Packet`].
pub type WorkerLease = std::sync::OnceLock<Box<dyn Send + Sync>>;

/// Completed worker return value paired with its descriptor lease.
///
/// Field declaration order matters: Rust drops `value` *before* `_guard`,
/// guaranteeing type descriptors stay alive while `value`'s destructor runs.
struct Output {
    /// Worker return packet (already passed through `bf_rt_mark_shared`).
    value: Packet,
    /// Keeps compiled immutable descriptors alive until after `value` drops.
    _guard: Arc<WorkerLease>,
}

/// Managed Blowfish handle representing a spawned worker thread.
///
/// The leading `header` field matches the runtime's `BfHeader` layout and is
/// initialized to `-2` (one strong shared reference) for cross-thread RC.
#[repr(C)]
struct Worker {
    /// Atomic inline reference count header (`-2` = 1 shared strong owner).
    header: AtomicI64,
    /// Optional bounded inbox if the worker was spawned with nonzero capacity.
    mailbox: Option<Arc<Mailbox>>,
    /// OS thread identifier used to reject self-joins and self-replies.
    id: thread::ThreadId,
    /// Join handle taken once by [`MailOp::Join`] or [`MailOp::TryJoin`].
    join: Mutex<Option<JoinHandle<Output>>>,
}
impl Worker {
    /// Aborts with `"DeadlockError"` if the caller is executing on this worker thread.
    fn check_self(&self) {
        if self.id == thread::current().id() {
            crate::panic_str("DeadlockError");
        }
    }

    /// Sends `p` to the worker's mailbox, or returns `Err("Closed")` if it has none.
    fn send(&self, p: Packet, wait: Wait) -> Result<(), &'static str> {
        self.mailbox.as_ref().ok_or("Closed")?.send(p, wait)
    }
}
impl Drop for Worker {
    /// Closes the mailbox without draining so the worker can finish reading already-queued messages.
    fn drop(&mut self) {
        if let Some(m) = &self.mailbox {
            m.close(false);
        }
    }
}

/// Allocates a heap slot via [`bf_alloc`] and writes `value` into it.
pub(crate) fn allocate<T>(value: T) -> *mut T {
    unsafe {
        let p = bf_alloc(size_of::<T>(), align_of::<T>()).cast::<T>();
        p.write(value);
        p
    }
}

/// Decrements one strong reference on a heap handle allocated with [`allocate`].
///
/// Safe for null pointers. When the last strong owner exits, `weak::release`
/// runs `T`'s destructor in place and frees the backing memory via [`bf_free`].
///
/// # Safety
/// `p` must be null or point to a live `T` starting with a valid Blowfish RC
/// header allocated by [`allocate`].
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

/// Constructs a [`TypeOps`] descriptor for a concurrency or OS resource handle.
///
/// `Trace::Exclusive`, `Trace::Thread`, and `Trace::Reply` are reference-counted
/// 8-byte pointer handles using identity equality and hashing (`OPS_U64`).
/// `Trace::Inbox` is a borrowed worker-local handle whose lifetime is tied to
/// the thread's `Arc<Mailbox>`, so its `dup_fn` and `drop_fn` are `None`.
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

/// Initializes a variant result slot with the tag for arm `name` and returns
/// the destination pointer for its payload (or the variant base for nullary arms).
///
/// Uses the same concrete tag order and padding as pattern matching, including
/// boxed results whose payload exceeds the inline layout limit. When boxed,
/// bytes past the 8-byte RC header are zeroed before writing the tag.
///
/// # Safety
/// `ops` must point to a valid variant [`TypeOps`] whose `extra` field points
/// to a [`VariantOpsDesc`]. `out` must be writable and sized to match `ops`.
/// Panics (exits) if no arm matches `name`.
pub(crate) unsafe fn arm(out: *mut u8, ops: *const TypeOps, name: &str) -> *mut u8 {
    unsafe {
        let d = &*((*ops).extra as *const VariantOpsDesc);
        let base = if d.is_boxed {
            let obj = bf_rt_alloc_box(d.alloc_size, 16);
            // Zero the boxed body while keeping the 8-byte RC header set to 1.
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

/// C ABI entry thunk invoked on the newly spawned worker thread.
///
/// Arguments are `(code, env, inbox_ptr, out_ptr)`.
type Entry = unsafe extern "C" fn(usize, usize, usize, *mut u8);

/// RAII wrapper ensuring a spawned closure's environment is released on exit or spawn failure.
struct Environment(usize);
impl Drop for Environment {
    fn drop(&mut self) {
        unsafe { bf_rt_closure_drop(self.0 as *mut u8) }
    }
}

/// Spawns a Blowfish worker thread running the closure `(entry, code, env)`.
///
/// # Arguments
/// * `entry` - C adapter thunk invoking the worker closure.
/// * `code` - Function pointer / code payload passed to `entry`.
/// * `env` - Owned Blowfish closure environment pointer (always dropped on
///   validation failure, spawn failure, or worker completion).
/// * `cap` - Mailbox capacity. When `0`, no mailbox is allocated unless `mailbox`
///   is nonzero, in which case spawning fails with `"SpawnFailed"`.
/// * `ret` - Type descriptor for the worker's return value.
/// * `out` - Destination slot receiving either `*mut Worker` (infallible) or an
///   `Ok` / `SpawnFailed` variant (when `fallible` is non-null).
/// * `fallible` - Optional variant [`TypeOps`] describing a fallible spawn result;
///   when null, errors abort via [`panic_str`].
/// * `lease` - Raw `Arc<WorkerLease>` pointer cloned before spawning so compiled
///   descriptors outlive the worker's return packet.
/// * `mailbox` - Nonzero if the worker expects a mailbox, enforcing `cap > 0`.
///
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
    // Acquire an independent Arc clone before handing ownership to the OS thread.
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
                    // Negative-even header encodes 1 strong atomic RC owner.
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

/// Allocates a fresh one-shot [`Request`] pair for an upcoming `Ask` or `AskTimeout`.
///
/// Writes a raw `Arc<Request>` pointer to `*waiter` for the caller to pass to
/// [`bf_rt_conc_call`] and returns a newly allocated [`Reply`] handle pointer
/// (`usize`) to be embedded in the outbound message.
///
/// Aborts with `"DeadlockError"` if called from inside `worker` itself.
///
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
        // Negative-even header encodes 1 strong atomic RC owner.
        header: AtomicI64::new(-2),
        request,
    }) as usize
}

/// Operation tag selecting the runtime action in [`bf_rt_conc_call`].
#[repr(u64)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MailOp {
    /// Blocking send to a worker's mailbox.
    Send,
    /// Non-blocking send; fails with `"Full"` if at capacity.
    TrySend,
    /// Blocking send paired with an unbounded wait on a `waiter` request.
    Ask,
    /// Timed send and reply wait sharing a single absolute deadline (`ms`).
    AskTimeout,
    /// Closes a worker's mailbox without draining already-queued messages.
    Close,
    /// Joins a worker thread, panicking if already joined or if the worker panicked.
    Join,
    /// Joins a worker thread, returning an `"AlreadyJoined"` arm if previously joined.
    TryJoin,
    /// Blocking receive from a borrowed [`Mailbox`].
    Recv,
    /// Non-blocking receive; fails with `"Empty"` if empty and open.
    TryRecv,
    /// Timed receive with deadline `ms`.
    RecvTimeout,
    /// Delivers a reply packet to a [`Reply`] handle.
    Reply,
}

/// Dispatches all mailbox, worker-control, and request/reply runtime operations.
///
/// # Arguments
/// * `op` - Operation selector determining how all remaining arguments are interpreted.
/// * `handle` - Borrowed pointer to a [`Mailbox`] (`Recv*`), [`Reply`] (`Reply`),
///   or [`Worker`] (all other operations).
/// * `input` - Source slot for outbound payloads (`Send`, `TrySend`, `Ask`, `AskTimeout`, `Reply`).
/// * `input_ops` - Type descriptor matching `input`.
/// * `ms` - Timeout in milliseconds for `RecvTimeout` and `AskTimeout`.
/// * `waiter` - Raw `Arc<Request>` pointer produced by [`bf_rt_reply_new`] for
///   `Ask`/`AskTimeout`, or `0` otherwise.
/// * `out` - Destination slot for the result value or variant tag.
/// * `ops` - Variant [`TypeOps`] describing `out` (unused for `Close` and infallible `Join`).
///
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
