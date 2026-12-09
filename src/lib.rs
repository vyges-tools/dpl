// SPDX-License-Identifier: Apache-2.0
//! `dpl` — detailed placement: legality checking, legalization, filler placement and placement
//! improvement.
//!
//! Reference is OpenROAD `src/dpl` at pin `945a9f48dc6e5cc91d865daa92c45a1094cb682c`.
//!
//! **The checker came first, on purpose.** `check-placement` is the ORACLE: it needs no placement
//! to be correct, and upstream's own suite leans on it more heavily — **77 of 92 `.tcl` tests call
//! `check_placement`, 68 call `detailed_placement`**. Legalization (`detailed-placement`), filler
//! placement and `improve-placement` were built on it afterwards.
//!
//! 🔑 **The Grid is the engine.** `checkInRows` and `checkOverlap` both resolve through
//! `Grid`/`Pixel`, and `checkOverlap` MUTATES it (`pixel->cell = &cell` on empty pixels), which is
//! why upstream runs the one-site-gap loop separately, afterwards, with a comment saying so. A
//! scoping estimate recorded before the source was read predicted the risk was "the `Grid`/
//! `Padding` model rather than the search" — that is now confirmed rather than assumed.
//!
//! **Filler insertion ([`fillers`]) is ADDITIVE, and every consumer may rely on that.** Filling the
//! row gaps only creates new instances — placed, oriented, connected to no signal net — and never
//! moves, flips or reconnects an instance that was already there. Its effect downstream is therefore
//! exactly the set of new instances: a routing result or guide set produced before it is unchanged
//! by it, and a harness may skip it when the only thing scored is such a result. ⛔ That holds only
//! while nothing AFTER it reads the placement: a later legalization, route or repair sees the
//! fillers as occupied sites. A placement or DEF comparison after it is never unaffected — which
//! is what `filler-placement` is for.
// The engine is a line-by-line transcription of the reference: its function signatures and its
// index loops mirror the C++ they come from, so these two lints are allowed crate-wide rather than
// refactored away.
#![allow(clippy::too_many_arguments, clippy::needless_range_loop)]

// The crate's own name inside it: the command-line entry ([`cli_main`]) is built into the
// library too, and its `vyges_dpl::…` paths resolve here.
extern crate self as vyges_dpl;

pub mod check;
pub mod drc;
pub mod edges;
pub mod fillers;
pub mod grid;
pub mod improve;
pub mod improve_opt;
pub mod improve_run;
pub mod lemon;
pub mod mirror;
pub mod negotiate;
pub mod network;
pub mod place;
pub mod regions;
pub mod report;
pub mod supplyvias;
pub mod viametal;
pub mod window_supply;

/// This crate's version, as Cargo knows it — the single number the whole suite is released on.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The copyright line `--version` prints.
pub const COPYRIGHT: &str = "© 2026 Vyges. All Rights Reserved.  https://vyges.com";

/// The `vyges-dpl` command-line entry (the binary's `main`), built into the library too so a
/// suite binary can link every engine and run the one it is invoked as.
#[cfg(feature = "suite")]
#[doc(hidden)]
#[path = "main.rs"]
pub mod cli_main;
