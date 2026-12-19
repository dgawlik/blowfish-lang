//! Precompiled runtime archive linked into Cargo-free Blowfish `--staticlib` outputs.
//! Exposes `bf_rt_init` and `bf_native_descriptor` without defining a `main` symbol.
use bf_rt::arena::NativeDescriptors;
use std::sync::OnceLock;

unsafe extern "C" {
    static bf_program_metadata: u8;
}

#[unsafe(no_mangle)]
pub extern "C" fn bf_native_descriptor(index: usize) -> usize {
    static TABLE: OnceLock<NativeDescriptors> = OnceLock::new();
    TABLE
        .get_or_init(|| {
            let data = &raw const bf_program_metadata;
            unsafe {
                let len = u64::from_le(data.cast::<u64>().read_unaligned()) as usize;
                NativeDescriptors::load(std::slice::from_raw_parts(data.add(8), len))
            }
        })
        .get(index)
}
