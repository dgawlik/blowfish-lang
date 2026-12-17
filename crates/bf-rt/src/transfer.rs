//! Monomorphized TypeOps describe the active memory layout, including
//! closure captures and recursive nominal types. Publication happens only
//! after the entire reachable graph has been prepared.
use crate::*;
use std::collections::HashMap;
use std::sync::atomic::Ordering::{Acquire, Release};

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Trace {
    Plain,
    Buffer,
    Vector,
    Map,
    Cell,
    Nullable,
    Variant,
    Record,
    Array,
    Newtype,
    Weak,
    Dynamic,
    Function,
    Thread,
    Inbox,
    Reply,
    Exclusive,
}

#[derive(Default)]
struct Aliases {
    count: i64,
    hits: i64,
    parents: Vec<usize>,
    exclusive: bool,
}

#[derive(Default)]
struct Transfer {
    aliases: HashMap<usize, Aliases>,
    exclusive: Vec<usize>,
}

fn aliased() -> ! {
    crate::panic_str("AliasedHandleError")
}

impl Transfer {
    // Returns a slot for the nearest potentially aliased ancestor. An
    // exclusive leaf requires every such ancestor to be entirely internal.
    fn hit(&mut self, obj: usize, count: i64, parent: usize) -> bool {
        let node = self.aliases.entry(obj).or_default();
        node.count = count;
        node.hits += 1;
        if parent != 0 {
            node.parents.push(parent);
        }
        node.hits == 1
    }

    fn finish(mut self) {
        while let Some(key) = self.exclusive.pop() {
            if key == 0 {
                continue;
            }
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

    // All pointers are borrowed from a live value and its immutable TypeOps
    // arena. Negative headers are publication boundaries, never traversed.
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

/// # Safety
/// The slot must own a value matching ops. All positive counts must be
/// confined to the calling thread until this call returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bf_rt_mark_shared(slot: *const u8, ops: *const TypeOps) {
    let mut graph = Transfer::default();
    unsafe { graph.visit(slot, &*ops, false, 0, false) };
    graph.finish();
}
