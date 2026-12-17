use players::{new_player, Formatter}
use std::testing

fn test_player() {
    let p = new_player("Ada", 25, null)
    testing.assert_eq(p.format(), "Ada (25)")
}
