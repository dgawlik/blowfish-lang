//! Precompiled startup code linked with each ordinary Blowfish executable.
//! The program object supplies the trampoline and a length-prefixed descriptor table.
use bf_rt::arena::NativeDescriptors;
use std::sync::OnceLock;

unsafe extern "C" {
    fn bf_main_trampoline() -> i32;
    static bf_program_metadata: u8;
}

/// Sentinel symbol referenced by MSVC-compiled C objects that use floating point.
#[cfg(windows)]
#[unsafe(no_mangle)]
pub static _fltused: i32 = 0;

#[unsafe(no_mangle)]
pub extern "C" fn bf_native_descriptor(index: usize) -> usize {
    static TABLE: OnceLock<NativeDescriptors> = OnceLock::new();
    TABLE
        .get_or_init(|| {
            // The compiler emits an eight-byte little-endian length and that many
            // JSON bytes in a single read-only data object with program lifetime.
            let data = &raw const bf_program_metadata;
            unsafe {
                let len = u64::from_le(data.cast::<u64>().read_unaligned()) as usize;
                NativeDescriptors::load(std::slice::from_raw_parts(data.add(8), len))
            }
        })
        .get(index)
}

#[unsafe(no_mangle)]
pub extern "C" fn main(_argc: i32, _argv: *const *const std::ffi::c_char) -> i32 {
    bf_rt::bf_rt_init();
    #[cfg(windows)]
    let args: Vec<_> = std::env::args().skip(1).collect();
    // musl calls the C entry point directly, without Rust's argv initialization.
    #[cfg(unix)]
    let args: Vec<_> = (1.._argc)
        .map(|i| unsafe {
            std::ffi::CStr::from_ptr(*_argv.add(i as usize))
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    bf_rt::set_args(&args);
    let status = unsafe { bf_main_trampoline() };
    // The Rust startup wrapper normally flushes line-buffered output.
    let _ = std::io::Write::flush(&mut std::io::stdout());
    status
}
