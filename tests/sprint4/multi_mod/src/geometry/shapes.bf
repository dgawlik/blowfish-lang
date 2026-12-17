pub const PI_APPROX: Float = 3.14159

pub type Circle = {
    radius: Float,
}

pub type Rect = {
    w: Float,
    h: Float,
}

pub fn Circle.unit() -> Circle {
    Circle { radius: 1.0 }
}

pub fn Circle.from_diameter(d: Float) -> Circle {
    Circle { radius: d / 2.0 }
}

pub fn Rect.square(side: Float) -> Rect {
    Rect { w: side, h: side }
}

pub fn area(c: Circle) -> Float {
    PI_APPROX * c.radius * c.radius
}

pub fn area(r: Rect) -> Float {
    r.w * r.h
}

// Helper `test_*` inside an imported dependency module MUST NOT be executed by `bf test` on root!
effect fn test_dep_module_should_not_run() {
    panic("dependency module test_* must never be executed when testing root module!")
}
