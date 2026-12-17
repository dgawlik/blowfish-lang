use std::testing
use geometry::{
    Circle,
    Rect,
    area,
    PI,
    Token,
    reveal,
    describe,
}
use geometry::shapes as sh

type Triangle = { base: Float, height: Float }

// Local UFCS overload merged cleanly with imported `area(Circle)` and `area(Rect)`!
fn area(t: Triangle) -> Float {
    0.5 * t.base * t.height
}

effect fn test_modules_pub_use_assoc_fns_and_ufcs() {
    // Associated functions `Type.func` through `pub use` re-exports
    let c1 = Circle.unit()
    let c2 = Circle.from_diameter(4.0)
    let sq = Rect.square(3.0)
    let tri = Triangle { base: 6.0, height: 4.0 }

    // Cross-module merged UFCS overloads (`area(Circle)`, `area(Rect)`, local `area(Triangle)`)
    testing.assert_eq(c1.area(), PI)?
    testing.assert_eq(c2.area(), PI * 4.0)?
    testing.assert_eq(sq.area(), 9.0)?
    testing.assert_eq(tri.area(), 12.0)?
    // Also callable as free overloaded functions and module-qualified alias
    testing.assert_eq(area(sq), 9.0)?
    testing.assert_eq(sh.area(sq), 9.0)?
    testing.assert_eq(sh.PI_APPROX, PI)?

    // Specificity partial order dispatch: nominal Circle > row { name: Str, ..r } > generic T
    testing.assert_eq(c1.describe(), "circle(r=1)")?
    testing.assert_eq({ name: "Ada", age: 36 }.describe(), "named(Ada)")?
    testing.assert_eq((42).describe(), "generic(42)")?

    // Opaque type constructed via associated function and accessed via re-exported method
    let tok = Token.create("s3cr3t")
    testing.assert_eq(tok.reveal(), "s3cr3t")?
    #Ok(())
}
