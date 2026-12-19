use std::ffi::RawPtr

opaque type DbHandle = Unit

extern "C" {
    effect fn db_open(port: u16) -> RawPtr[DbHandle]?
    effect fn db_ping(db: RawPtr[DbHandle]) -> Bool
    effect fn db_close(db: RawPtr[DbHandle])
}
