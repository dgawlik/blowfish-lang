// Shared verbatim with generated bridge crates. Only C-layout data crosses
// the DLL boundary. The runtime that owns the caller also owns every buffer.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct BfRtVtable {
    pub alloc_str: unsafe extern "C" fn(*const u8, usize) -> *mut u8,
    pub alloc_bytes: unsafe extern "C" fn(*const u8, usize) -> *mut u8,
    pub alloc_box: extern "C" fn(usize, usize) -> *mut u8,
    pub panic: unsafe extern "C" fn(*const u8, usize) -> !,
}
#[repr(C)]
pub struct BfStr {
    pub ptr: *const u8,
    pub len: usize,
}
#[repr(C)]
pub struct BfBytes {
    pub ptr: *const u8,
    pub len: usize,
}
#[repr(C)]
pub struct BfResult<T, E> {
    pub tag: u8,
    pub ok: std::mem::MaybeUninit<T>,
    pub err: std::mem::MaybeUninit<E>,
}

impl<T, E> From<Result<T, E>> for BfResult<T, E> {
    fn from(value: Result<T, E>) -> Self {
        use std::mem::MaybeUninit as Slot;
        // Tags follow the canonical sorted arm order Err, Ok. Only the
        // selected field may be moved into the destination payload.
        match value {
            Ok(v) => Self {
                tag: 1,
                ok: Slot::new(v),
                err: Slot::uninit(),
            },
            Err(e) => Self {
                tag: 0,
                ok: Slot::uninit(),
                err: Slot::new(e),
            },
        }
    }
}
