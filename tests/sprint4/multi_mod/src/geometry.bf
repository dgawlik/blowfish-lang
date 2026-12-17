// Barrel module using transitive `pub use` re-exports and multiline grouped imports
pub use geometry::shapes::{
    Circle,
    Rect,
    area,
    PI_APPROX as PI,
}
pub use geometry::display::{
    Token,
    reveal,
    describe,
}
