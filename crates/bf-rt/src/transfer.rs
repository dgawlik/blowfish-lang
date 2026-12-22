//! Cross-thread transfer preparation and shared-ownership promotion for Blowfish values.
//!
//! Before a value crosses a thread boundary (for example, being sent through a mailbox or returned
//! from a worker thread), [`bf_rt_mark_shared`] walks its entire reachable object graph using the
//! monomorphized [`TypeOps`] descriptors (including closure capture environments and recursive
//! nominal types). It enforces ownership invariants and transitions thread-local Perceus reference
//! counts to thread-safe atomic encodings:
//!
//! - **Inline RC promotion**: Reachable heap objects with `header > 1` (or enclosed within an
//!   already-aliased or weak-backed ancestor) are recorded in [`Transfer::aliases`] and converted
//!   to negative even atomic inline counts (`count * -2`) in [`Transfer::finish`]. Publication of
//!   those inline headers happens only after the entire reachable graph passes exclusivity checks.
//! - **Weak sidecars**: Immortal objects (`header == 0`) and already-shared inline objects
//!   (`header < 0`, even) are publication boundaries and are not traversed. A thread-local
//!   [`SideTableEntry`] (`header < 0`, odd, with positive `weak_rc`) is flipped negative with
//!   `Release` ordering and traversed with `force = true` and sentinel ancestor `usize::MAX`,
//!   because a weak observer may upgrade after publication and reach any descendant concurrently.
//! - **Exclusive handles & non-escaping handles**: [`Trace::Inbox`] always traps with
//!   `"InboxEscapeError"`. [`Trace::Exclusive`] handles (such as OS file handles) may transfer
//!   only when every enclosing potentially aliased ancestor has all of its strong references
//!   contained inside the transferred graph (`hits == count`) and no weak-sidecar ancestor
//!   exists; otherwise transfer traps with `"AliasedHandleError"`. Qualifying exclusive nodes
//!   and their strictly internal ancestors retain positive thread-local headers.

use crate::*;
use std::collections::HashMap;
use std::sync::atomic::Ordering::{Acquire, Release};

/// Structural traversal tag stored in [`TypeOps::trace`] describing how a value layout is walked
/// during cross-thread transfer preparation.
///
/// Paired with [`TypeOps::inner_a`], [`TypeOps::inner_b`], and [`TypeOps::extra`], each variant
/// identifies whether a slot holds immediate data, an unboxed aggregate, a heap-allocated box
/// with a leading [`BfHeader`], or a special concurrency/weak-reference handle.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Trace {
    /// Immediate or opaque value containing no managed heap references; skipped during traversal.
    Plain,
    /// Raw backing buffer (`Str` or `Bytes`) whose leading pointer refers to a [`BfBufHeader`]
    /// with no traced child values.
    Buffer,
    /// Growable `Vec[T]` buffer ([`BfBufHeader`]) with element descriptor in `inner_a`.
    Vector,
    /// Open-addressed `Map[K, V]` buffer ([`BfBufHeader`]) laid out via [`map_layout`], with key
    /// and value descriptors in `inner_a` and `inner_b`.
    Map,
    /// Single-value boxed cell (`BfHeader` followed by aligned `inner_a` payload, used by
    /// `make_rawval_ops`).
    Cell,
    /// Optional value `T?` with payload descriptor in `inner_a`. `extra == 1` selects the null
    /// pointer niche at offset 0; otherwise a leading `u8` tag byte precedes the aligned payload.
    Nullable,
    /// Sum type or structural variant described by [`VariantOpsDesc`] in `extra` (boxed or
    /// inline).
    Variant,
    /// Nominal record, structural record, or tuple described by [`RecordOpsDesc`] in `extra`
    /// (boxed or inline).
    Record,
    /// Fixed-size array `[T; N]` described by [`ArrayOpsDesc`] in `extra` (boxed or inline).
    Array,
    /// Nominal newtype wrapper described by [`NewtypeOpsDesc`] in `extra` (boxed or inline).
    Newtype,
    /// Non-owning weak handle (`0` = null, odd = tagged immortal pointer, even non-null =
    /// [`SideTableEntry`] pointer) with target descriptor in `inner_a`.
    Weak,
    /// Dynamically typed object value whose managed [`BfClosureEnvHeader`] pointer sits at slot
    /// offset `0` (serving as the null niche).
    Dynamic,
    /// First-class function value `{ fn_ptr, env_ptr }` whose managed [`BfClosureEnvHeader`]
    /// pointer sits at slot offset `8`.
    Function,
    /// Managed worker thread handle; already atomically refcounted and skipped during traversal.
    Thread,
    /// Thread-local mailbox receiver handle; attempting to transfer it traps with
    /// `"InboxEscapeError"`.
    Inbox,
    /// Managed one-shot reply handle; already atomically refcounted and skipped during traversal.
    Reply,
    /// Non-shareable resource handle (e.g., an OS file handle) that cannot be aliased externally
    /// or reached via a weak sidecar across a thread boundary.
    Exclusive,
}

/// Per-object alias accounting entry tracked while traversing a transfer graph.
///
/// Recorded for every visited thread-local heap object with `header > 1`, reached under
/// forced-sharing propagation, or tagged [`Trace::Exclusive`].
#[derive(Default)]
struct Aliases {
    /// Positive thread-local strong reference count observed at visit time.
    count: i64,
    /// Number of incoming edges discovered within the transferred value graph.
    hits: i64,
    /// Nearest potentially aliased enclosing ancestor addresses (or `usize::MAX` if reached
    /// through a weak-backed sidecar root).
    parents: Vec<usize>,
    /// Marked `true` during [`Transfer::finish`] when this node is required to stay exclusively
    /// owned (not promoted to a negative shared atomic header).
    exclusive: bool,
}

/// Stateful graph walker backing [`bf_rt_mark_shared`].
///
/// Separates discovery ([`Transfer::visit`]) from verification and inline-header publication
/// ([`Transfer::finish`]).
#[derive(Default)]
struct Transfer {
    /// Map from heap object address to its alias/exclusivity metadata.
    aliases: HashMap<usize, Aliases>,
    /// Worklist of enclosing ancestor addresses (or sentinel `0` / `usize::MAX`) collected from
    /// every [`Trace::Exclusive`] leaf encountered during traversal.
    exclusive: Vec<usize>,
}

/// Aborts the transfer with `"AliasedHandleError"`.
///
/// Invoked whenever a [`Trace::Exclusive`] handle is already shared/immortal, reachable through
/// a weak sidecar, or enclosed by an ancestor with external references outside the transferred
/// graph; also triggered if a weak entry unexpectedly points to a local positive header.
fn aliased() -> ! {
    crate::panic_str("AliasedHandleError")
}

impl Transfer {
    /// Records one inbound traversal edge to `obj` and returns whether this is the first visit.
    ///
    /// `count` is the object's observed positive inline RC, and `parent` is the address of the
    /// nearest potentially aliased enclosing ancestor (`0` if none, `usize::MAX` if enclosed by a
    /// weak sidecar root). An exclusive leaf requires every such ancestor to be entirely internal
    /// (`hits == count`). Returning `true` only when `hits == 1` ensures each node's children are
    /// traversed once even in DAGs and cyclic graphs, while subsequent hits still accumulate in
    /// `hits` and `parents`.
    fn hit(&mut self, obj: usize, count: i64, parent: usize) -> bool {
        let node = self.aliases.entry(obj).or_default();
        node.count = count;
        node.hits += 1;
        if parent != 0 {
            node.parents.push(parent);
        }
        node.hits == 1
    }

    /// Validates exclusivity constraints and publishes inline shared-atomic RC headers.
    ///
    /// Propagates exclusivity upward from every recorded [`Trace::Exclusive`] ancestor worklist
    /// entry: each ancestor must account for all of its strong references internally
    /// (`hits == count`) and must not carry the `usize::MAX` weak-sidecar sentinel. Nodes that
    /// survive as non-exclusive are rewritten to `count * -2` (the biased shared-immutable atomic
    /// RC encoding), completing publication only after all checks succeed.
    ///
    /// # Panics
    /// - Panics with `"AliasedHandleError"` if any exclusive handle has an external alias or a
    ///   weak-sidecar ancestor.
    /// - Panics with `"RC overflow"` if `count * -2` overflows `i64`.
    fn finish(mut self) {
        while let Some(key) = self.exclusive.pop() {
            if key == 0 {
                continue;
            }
            // Reachable through a weak sidecar: an external weak observer could upgrade after
            // publication, violating exclusive ownership.
            if key == usize::MAX {
                aliased();
            }
            let n = self.aliases.get_mut(&key).unwrap();
            if n.exclusive {
                continue;
            }
            if n.hits != n.count {
                aliased();
            }
            n.exclusive = true;
            self.exclusive.extend_from_slice(&n.parents);
        }
        for (addr, n) in self.aliases {
            if !n.exclusive {
                let shared = n
                    .count
                    .checked_mul(-2)
                    .unwrap_or_else(|| crate::panic_str("RC overflow"));
                unsafe {
                    *(addr as *mut i64) = shared;
                }
            }
        }
    }

    /// Recursively traverses the value at `slot` described by `ops`, recording alias edges,
    /// promoting local weak sidecars, and collecting [`Trace::Exclusive`] ancestors.
    ///
    /// # Arguments
    /// - `slot`: pointer to the value slot matching `ops`.
    /// - `ops`: immutable monomorphized layout descriptor for `slot`.
    /// - `force`: when `true`, forces every reachable boxed descendant to be entered into
    ///   [`Self::aliases`] even if its inline RC is `1`, so it will be promoted to shared atomic RC
    ///   unless claimed as strictly exclusive.
    /// - `parent`: nearest potentially aliased ancestor address (`0` for none, `usize::MAX` for a
    ///   weak-sidecar root).
    /// - `from_weak`: `true` only on the immediate hop from a local [`SideTableEntry`] to its
    ///   target object; guards against unexpectedly encountering a local positive header there.
    ///
    /// # Safety
    /// All pointers must be borrowed from a live value matching `ops` and its immutable `TypeOps`
    /// arena. Positive inline headers and positive sidecar `weak_rc` counts must remain confined
    /// to the calling thread throughout traversal. Negative even inline headers and negative
    /// sidecar `weak_rc` values act as already-published boundaries and are never traversed.
    ///
    /// # Panics
    /// - Panics with `"InboxEscapeError"` if a [`Trace::Inbox`] value is reachable.
    /// - Panics with `"AliasedHandleError"` if a [`Trace::Exclusive`] object has `header <= 0`,
    ///   or if `from_weak` observes a positive inline header.
    unsafe fn visit(
        &mut self,
        slot: *const u8,
        ops: &TypeOps,
        mut force: bool,
        mut parent: usize,
        from_weak: bool,
    ) {
        use Trace::*;
        unsafe {
            match ops.trace {
                Plain | Thread | Reply => return,
                Inbox => crate::panic_str("InboxEscapeError"),
                Nullable => {
                    let child = &*ops.inner_a;
                    // `extra == 1` encodes null via a zero pointer/word niche at offset 0;
                    // otherwise a leading `u8` tag byte precedes the aligned payload.
                    let present = if ops.extra == 1 {
                        *slot.cast::<usize>() != 0
                    } else {
                        *slot != 0
                    };
                    if present {
                        let offset = if ops.extra == 1 {
                            0
                        } else {
                            align_up(1, child.align)
                        };
                        self.visit(slot.add(offset), child, force, parent, false);
                    }
                    return;
                }
                Weak => {
                    let handle = *slot.cast::<usize>();
                    // Ignore null handles (`0`) and tagged immortal pointers (`handle & 1 != 0`).
                    if handle == 0 || handle & 1 != 0 {
                        return;
                    }
                    let entry = &*(handle as *const SideTableEntry);
                    // A shared entry may die concurrently. Only a local entry
                    // can safely expose its object without a strong upgrade.
                    if entry.weak_rc.load(Acquire) < 0 {
                        return;
                    }
                    let obj = entry.obj_ptr.load(Acquire);
                    if obj.is_null() {
                        // Target is already dead; publish the sidecar's weak count as atomic so
                        // other threads can safely drop the remaining weak handle.
                        entry.weak_rc.store(-entry.weak_rc.load(Acquire), Release);
                    } else {
                        self.visit((&raw const obj).cast(), &*ops.inner_a, true, parent, true);
                    }
                    return;
                }
                _ => {}
            }
            let boxed = match ops.trace {
                Record => (*(ops.extra as *const RecordOpsDesc)).is_boxed,
                Variant => (*(ops.extra as *const VariantOpsDesc)).is_boxed,
                Array => (*(ops.extra as *const ArrayOpsDesc)).is_boxed,
                Newtype => (*(ops.extra as *const NewtypeOpsDesc)).is_boxed,
                _ => true,
            };
            let mut base = slot;
            if boxed {
                // Function values store `{ fn_ptr, env_ptr }`, whereas Dynamic values place the
                // managed environment pointer at offset 0 for null-niche compatibility.
                let ptr_slot = if ops.trace == Function {
                    slot.add(8)
                } else {
                    slot
                };
                let obj = *ptr_slot.cast::<*mut BfHeader>();
                if obj.is_null() {
                    return;
                }
                base = obj.cast();
                let h = weak::header(obj);
                if h <= 0 && ops.trace == Exclusive {
                    aliased();
                }
                if h == 0 {
                    return;
                }
                if h < 0 {
                    // Even negative headers are already shared inline atomic RCs (boundaries).
                    if h & 1 == 0 {
                        return;
                    }
                    let side = &*weak::side(h);
                    let weak = side.weak_rc.load(Acquire);
                    if weak < 0 {
                        return;
                    }
                    let strong = side.strong_rc.load(Acquire);
                    side.strong_rc.store(-strong, Release);
                    side.weak_rc.store(-weak, Release);
                    // A weak observer can upgrade after publication, so all
                    // descendants must be safe to access concurrently.
                    force = true;
                    parent = usize::MAX;
                } else if h > 1 || force || ops.trace == Exclusive {
                    if !self.hit(obj as usize, h, parent) {
                        return;
                    }
                    parent = obj as usize;
                    force = true;
                }
                // A live sidecar-backed target must already carry a negative tagged header.
                if from_weak && h > 0 {
                    aliased();
                }
            }
            let mut child =
                |p: *const u8, t: *const TypeOps| self.visit(p, &*t, force, parent, false);
            match ops.trace {
                Buffer => {}
                Exclusive => self.exclusive.push(parent),
                Cell => child(base.add(align_up(8, (*ops.inner_a).align)), ops.inner_a),
                Vector => {
                    let elem = &*ops.inner_a;
                    if elem.trace == Plain {
                        return;
                    }
                    let data = base.add(align_up(size_of::<BfBufHeader>(), elem.align));
                    for i in 0..(*base.cast::<BfBufHeader>()).len {
                        child(data.add(i * elem.size), elem);
                    }
                }
                Map => {
                    let m = base.cast::<BfBufHeader>();
                    let (k, v) = (&*ops.inner_a, &*ops.inner_b);
                    let lay = map_layout((*m).cap, k, v);
                    for i in 0..(*m).cap {
                        if *state_ptr(m, i, &lay) != 0 {
                            child(key_ptr(m, i, &lay, k), k);
                            child(val_ptr(m, i, &lay, v), v);
                        }
                    }
                }
                Function | Dynamic => {
                    let env = &*base.cast::<BfClosureEnvHeader>();
                    let d = &*((*env.env_ops).extra as *const ClosureEnvOpsDesc);
                    for i in 0..d.fields_len {
                        let f = &*d.fields_ptr.add(i);
                        child(base.add(f.offset), f.ops);
                    }
                }
                Record => {
                    let d = &*(ops.extra as *const RecordOpsDesc);
                    for i in 0..d.fields_len {
                        let f = &*d.fields_ptr.add(i);
                        child(base.add(d.payload_offset + f.offset), f.ops);
                    }
                }
                Variant => {
                    let d = &*(ops.extra as *const VariantOpsDesc);
                    let tag = *base.add(d.tag_offset) as usize;
                    let arm = &*d.arms_ptr.add(tag);
                    for i in 0..arm.payloads_len {
                        let f = &*arm.payloads_ptr.add(i);
                        child(base.add(d.payload_offset + f.offset), f.ops);
                    }
                }
                Array => {
                    let d = &*(ops.extra as *const ArrayOpsDesc);
                    for i in 0..d.len {
                        child(base.add(d.payload_offset + i * d.stride), d.elem_ops);
                    }
                }
                Newtype => {
                    let d = &*(ops.extra as *const NewtypeOpsDesc);
                    child(base.add(d.payload_offset), d.inner_ops);
                }
                _ => unreachable!(),
            }
        }
    }
}

/// Prepares the value at `slot` for cross-thread publication according to its [`TypeOps`].
///
/// Traverses every reachable object in the value graph, promotes thread-local weak sidecars and
/// aliased (or weak-reachable) inline reference counts to atomic encodings, and rejects escaping
/// [`Trace::Inbox`] values or externally aliased / weak-reachable [`Trace::Exclusive`] handles.
/// Unique containers and exclusive handles whose aliases are strictly internal to the transferred
/// graph retain their positive thread-local headers.
///
/// # Arguments
/// - `slot`: pointer to a live value slot matching `ops`.
/// - `ops`: immutable monomorphized [`TypeOps`] descriptor for the value at `slot`.
///
/// # Panics
/// - Panics with `"InboxEscapeError"` if a [`Trace::Inbox`] handle is reachable.
/// - Panics with `"AliasedHandleError"` if a [`Trace::Exclusive`] handle is already shared,
///   immortal, reachable through a weak sidecar, or enclosed by an externally aliased ancestor.
/// - Panics with `"RC overflow"` if promoting a positive reference count to `-2 * count`
///   overflows `i64`.
///
/// # Safety
/// The slot must own a value matching `ops`. All positive counts must be confined to the calling
/// thread until this call returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_mark_shared(slot: *const u8, ops: *const TypeOps) {
    let mut graph = Transfer::default();
    unsafe { graph.visit(slot, &*ops, false, 0, false) };
    graph.finish();
}
