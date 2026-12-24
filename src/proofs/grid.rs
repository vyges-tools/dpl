//! Kani proof for the site a coordinate falls on. Run: `cargo kani`.
use super::*;

/// Every coordinate and site width: rounds toward zero, below zero too.
#[kani::proof]
fn grid_x_rounds_toward_zero() {
    let (x, w): (i32, i32) = (kani::any(), kani::any());
    kani::assume(w > 0);
    let r = i64::from(x) - i64::from(grid_x(x, w)) * i64::from(w);
    let w = i64::from(w);
    assert!(if x >= 0 { 0 <= r && r < w } else { -w < r && r <= 0 });
}
