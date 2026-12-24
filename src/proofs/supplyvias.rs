//! Kani proofs for the integer divisions of the via check: every `i32` operand. Run: `cargo kani`.
//! Each quotient is held to its definition by one multiplication; a second division, or a second product, does not finish.
use super::*;

/// For any quotient rounded toward zero (what `div_floor` gives, below): the smallest whole number not below `a / b`.
#[kani::proof]
fn round_up_gives_the_ceiling() {
    let (a, b, q): (i32, i32, i32) = (kani::any(), kani::any(), kani::any());
    kani::assume(b > 0);
    let (a, b, q) = (i64::from(a), i64::from(b), i64::from(q));
    let left = a - q * b;
    kani::assume(-b < left && left < b);
    let c = round_up(a, b, q);
    // what is left over at `c`: nothing above zero, and less than one `b` below it
    let left = if c == q { left } else { left - b };
    assert!((c == q || c == q + 1) && -b < left && left <= 0);
}

/// Rounds toward zero, below zero too.
#[kani::proof]
fn div_floor_rounds_toward_zero() {
    let (a, b): (i32, i32) = (kani::any(), kani::any());
    kani::assume(b > 0);
    let (a, b) = (i64::from(a), i64::from(b));
    let r = a - div_floor(a, b) * b;
    assert!(if a >= 0 { 0 <= r && r < b } else { -b < r && r <= 0 });
}
