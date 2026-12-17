use geometry::shapes::Circle

pub opaque type Token = {
    secret: Str,
}

pub fn Token.create(s: Str) -> Token {
    Token { secret: s }
}

pub fn reveal(t: Token) -> Str {
    t.secret
}

// Generic row-polymorphic overload vs specific nominal overload (`Circle` < `{ ..r }` < `T`)
pub fn describe(c: Circle) -> Str {
    "circle(r=" + c.radius.to_str() + ")"
}

pub fn describe(named: { name: Str, ..r }) -> Str {
    "named(" + named.name + ")"
}

pub fn describe[T](x: T) -> Str {
    "generic(" + x.to_str() + ")"
}
