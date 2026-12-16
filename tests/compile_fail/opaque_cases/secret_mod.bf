pub opaque type Token = { id: Int, key: Str }
pub opaque type SecretId = u64

pub fn make_token(id: Int, key: Str) -> Token {
    Token { id: id, key: key }
}

pub fn token_id(t: Token) -> Int {
    t.id
}

pub fn make_secret(raw: u64) -> SecretId {
    SecretId(raw)
}

pub fn reveal_secret(s: SecretId) -> u64 {
    s.inner()
}
