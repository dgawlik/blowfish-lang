//! Helper module exporting `opaque type` definitions for cross-module encapsulation tests.

pub opaque type ApiKey = {
    id: Int,
    secret: Str,
}

pub opaque type SessionId = u64

pub fn new_api_key(id: Int, secret: Str) -> ApiKey {
    ApiKey { id: id, secret: secret }
}

pub fn api_key_id(k: ApiKey) -> Int {
    k.id
}

pub fn api_key_matches(k: ApiKey, candidate: Str) -> Bool {
    k.secret == candidate
}

pub fn rotate_api_key(k: ApiKey, next_secret: Str) -> ApiKey {
    ApiKey { ..k, secret: next_secret }
}

pub fn new_session(raw: u64) -> SessionId {
    SessionId(raw)
}

pub fn session_raw(s: SessionId) -> u64 {
    s.inner()
}

pub fn session_eq(a: SessionId, b: SessionId) -> Bool {
    a == b
}
