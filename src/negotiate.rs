// SPDX-License-Identifier: Apache-2.0
//! `NegotiationLegalizer` — the DEFAULT legalizer at the pin.
//!
//! Reference: OpenROAD `src/dpl/src/NegotiationLegalizer{,Pass}.cpp` at
//! `945a9f48dc6e5cc91d865daa92c45a1094cb682c`, read from the tree whose `git rev-parse HEAD`
//! matches that pin.
//!
//! ⛔ **Why this and not `diamondDPL`.** `use_diamond_legalizer_` defaults to **false** and
//! `isUseNegotiationLegalizer()` returns its negation, so negotiation is what a plain
//! `detailed_placement` runs. Only **4 of 67** upstream cases pass `-use_diamond_legalizer`.
//!
//! 🔑 **PathFinder-style negotiated congestion.** Cells are allowed to overlap; contested sites
//! accumulate a *history cost*; each iteration rips up and re-places until nothing overlaps. That
//! is a different shape from `diamondDPL`, which seats each cell once at the nearest legal site.
//!
//! ⚠️ **Only ILLEGAL cells are negotiated** — a cell that is already legal is left where it is.
//!
//! ⬜ **Status: the legalizer runs end to end.** What it does NOT implement is listed in
//! [`NOT_DONE`] and reported on every run — a legalizer that quietly omits a check reports fewer
//! violations than it earned. The call sequence each function transcribes is stated in that
//! function's own doc comment, at the site, rather than in a document that would drift from it.

/// Which instances enter the negotiation model — `initFromDb`'s filter.
///
/// ⛔ Two exclusions, both load-bearing:
///
/// - **`dbPlacementStatus::NONE`** — never placed at all, so there is no position to negotiate
///   from;
/// - **`!isCoreAutoPlaceable()`** — pads and blocks, which are absent from the `Opendp` network,
///   so DRC and legality checks cannot be run on them. ⚠️ They are NOT ignored: `setFixedGridCells`
///   paints them separately, so they still block sites.
pub fn enters_model(placement_status: &str, core_auto_placeable: bool) -> bool {
    placement_status != "NONE" && core_auto_placeable
}

/// `initialSnap` — a cell whose rounded start lands on invalid sites moves to the nearest valid
/// one, by an **expanding-budget diamond search**.
///
/// ⛔ **This REPLACED a four-direction linear scan.** Upstream `69c819fa16` (*"use dedicated
/// diamond search for initial snapping. should provide better QoR (instances snapped to closer
/// position), with controlled runtime"*), in the `945a9f4` → `7d490b8` window, and
/// `fd9fad253e` promoted it out of `initFromDb` into its own `initialSnap()`.
///
/// ⚠️ **Four straight scans and a diamond do not agree**, which is the whole point of the change:
/// the old shape only ever looked along the four axes, so a site one row up AND one column over
/// was invisible to it however near it was. It could walk five sites left and take that over a
/// diagonal neighbour two away.
///
/// ⛔ **This runs BEFORE anything else looks at the cell, and it moves `init_x`/`init_y` as well
/// as `x`/`y`.** The start position is what `targetCost` measures displacement from for the whole
/// run, so a cell snapped here is negotiated from its new home, not pulled back toward the DEF
/// position it could never have occupied.
///
/// 🔑 **Its effect is usually that NOTHING is negotiated at all.** On `fragmented_row02` the one
/// cell rounds into the gap between two row fragments; upstream snaps it onto the right fragment
/// and then reports *"0 illegal cells"*. Treating it as illegal instead hands it to the sweep,
/// which legalizes it into a different row entirely.
///
/// 🔑 **The budget DOUBLES from one site width**, and within a pass `reach` is tightened by the
/// incumbent — so the search widens geometrically but never scans past a hit it cannot beat.
/// That is the *"controlled runtime"* the commit message claims.
///
/// ⚠️ **The distances are in DBU, and the vertical one is NOT a row count.** Rows may differ in
/// height, so a row one step away can be further in DBU than a site five steps away. Comparing
/// rows against sites would pick a different winner on exactly the hybrid designs this matters on.
///
/// ⚠️ **`total < best_dist` is strict, and left is tested before right**, so an exact tie keeps
/// the first-seen candidate: the nearer ring, then the left column.
///
/// ℹ️ Upstream's `placeable` is in-die + every square having capacity + `respectsFence`. Region
/// containment is not evaluated here: designs declaring REGIONS/GROUPS are out of this engine's
/// scope and are skipped whole. `valid_site` must answer for the cell's FULL footprint, which is
/// why it takes the origin only.
///
/// ℹ️ Distances are `i64` where upstream's are `int`; the widening is ours. It cannot bite at any
/// realistic die size — `grid_w * site_width` is the die width in DBU.
pub fn snap_to_valid_site(
    init_x: i32,
    init_y: i32,
    width: i32,
    height: i32,
    grid_w: i32,
    grid_h: i32,
    site_width: i64,
    row_y: &[i32],
    valid_site: &dyn Fn(i32, i32) -> bool,
) -> Option<(i32, i32)> {
    if valid_site(init_x, init_y) {
        return None; // already legal geometry — upstream does not enter the search at all
    }
    let row_dbu = |r: i32| -> i64 {
        row_y.get(usize::try_from(r).unwrap_or(usize::MAX)).copied().unwrap_or(0) as i64
    };
    let init_y_dbu = row_dbu(init_y);

    // Farthest an in-grid site can sit from the initial position; once the budget reaches it the
    // whole grid has been covered.
    let max_budget = grid_w as i64 * site_width
        + (init_y_dbu - row_dbu(0)).max(row_dbu(grid_h - height) - init_y_dbu);

    let mut best_x = init_x;
    let mut best_y = init_y;
    let mut best_dist = i64::MAX;
    let mut found = false;

    let mut budget = site_width;
    while !found {
        // Rows in RINGS of increasing distance from `init_y`.
        let mut r = 0i32;
        loop {
            // ⛔ **`reach` is tightened by the incumbent**, not just the budget. Once a hit is
            // seen, rows further away than it cannot beat it and are skipped wholesale — this is
            // what keeps the doubling search's runtime controlled.
            let reach = budget.min(best_dist);
            let ring_rows = [init_y - r, init_y + r];
            let mut ring_in_reach = false;
            // r == 0 is ONE row, not the same row twice.
            for s in 0..if r == 0 { 1 } else { 2 } {
                let py = ring_rows[s];
                if py < 0 || py + height > grid_h {
                    continue;
                }
                let vdist = (row_dbu(py) - init_y_dbu).abs();
                if vdist >= reach {
                    continue; // this row is beyond the current reach
                }
                ring_in_reach = true;
                // Nearest placeable column on this row within what the budget has left after
                // paying the vertical distance. `dx == 0` first, then outward.
                let max_dx = ((reach - vdist) / site_width) as i32;
                for dx in 0..=max_dx {
                    let mut hit_x = -1;
                    // ⚠️ **LEFT WINS A TIE**: `init_x - dx` is tested first and `init_x + dx`
                    // only in the `else`, so at equal `dx` the left column takes it.
                    if init_x - dx >= 0 && valid_site(init_x - dx, py) {
                        hit_x = init_x - dx;
                    } else if dx > 0 && init_x + dx + width <= grid_w && valid_site(init_x + dx, py)
                    {
                        hit_x = init_x + dx;
                    }
                    if hit_x >= 0 {
                        let total = vdist + dx as i64 * site_width;
                        if total < best_dist {
                            best_dist = total;
                            best_x = hit_x;
                            best_y = py;
                            found = true;
                        }
                        break; // nearest column on this row — stop scanning outward
                    }
                }
            }
            if !ring_in_reach {
                break;
            }
            r += 1;
        }
        if budget >= max_budget {
            break; // whole grid covered, nothing placeable
        }
        budget = (budget * 2).min(max_budget);
    }

    if found { Some((best_x, best_y)) } else { None }
}

/// `initialSnap`'s `oneSiteGap` (upstream 64719bdf80, unchanged 4155ac31..a6e7f507): only when
/// one-site gaps are disallowed, a cell at (`px`, `py`) leaves a gap when, on any of its rows, the
/// square just left of it is free and the one beyond is occupied, or likewise on the right.
/// `occupied` is a wall off the grid and a fixed cell on it (no movable usage exists yet), so the
/// snap mirrors `PlacementDRC::checkOneSiteGap` against fixed cells only.
pub fn one_site_gap_to_fixed(disallowed: bool, px: i32, py: i32, width: i32, height: i32, occupied: &dyn Fn(i32, i32) -> bool) -> bool {
    if !disallowed {
        return false;
    }
    let (left, right) = (px - 1, px + width);
    (py..py + height).any(|gy| (!occupied(left, gy) && occupied(left - 1, gy)) || (!occupied(right, gy) && occupied(right + 1, gy)))
}

/// `dbMaster::isCoreAutoPlaceable` — may the placer touch an instance of this master at all?
///
/// ⛔ **This is the model filter, and it is about the master's CLASS, never about whether the
/// instance is fixed.** `initFromDb` skips an instance on two tests only: placement status
/// `NONE`, and this. Everything else enters the model, fixed or movable.
///
/// ⚠️ **BLOCK is placeable.** A macro is not excluded here — it is excluded, when it is, by
/// being FIXED. Filtering macros out by master type instead is the trap: `macro_placed_not_fixed`
/// leaves its macro at status `PLACED`, and upstream's negotiation sweeps it like any other cell.
///
/// 🔑 **The four CORNER endcaps are the exception among endcaps** — upstream's comment calls them
/// *"completely ignored by the placer"* — while every `ENDCAP_LEF58_*` edge and corner IS
/// placeable. Covers, rings and pads are out.
///
/// ℹ️ Upstream switches over the enum *"so if new types are added we get a compiler warning"*.
/// Matching strings cannot earn that warning, so an unrecognised type falls through to `false`,
/// which is the answer upstream's own trailing `return false` gives.
pub fn is_core_auto_placeable(master_type: &str) -> bool {
    match crate::drc::canonical_master_type(master_type).as_str() {
        "CORE" | "CORE_FEEDTHRU" | "CORE_TIEHIGH" | "CORE_TIELOW" | "CORE_SPACER"
        | "CORE_WELLTAP" | "CORE_ANTENNACELL" => true,
        "BLOCK" | "BLOCK_BLACKBOX" | "BLOCK_SOFT" => true,
        // ⛔ The four CORNER endcaps are the ones the placer ignores. Every other `ENDCAP *` —
        // `PRE`, `POST`, and all the LEF58 edges and corners — is placeable.
        //
        // ⚠️ **`ENDCAP TOPLEFT` and `ENDCAP LEFTTOPEDGE` are different types with opposite
        // answers**, so this cannot be a prefix or substring test on "TOPLEFT": the four corners
        // are matched exactly and everything else beginning `ENDCAP` falls through to true.
        "ENDCAP_TOPLEFT" | "ENDCAP_TOPRIGHT" | "ENDCAP_BOTTOMLEFT" | "ENDCAP_BOTTOMRIGHT" => false,
        t if t == "ENDCAP" || t.starts_with("ENDCAP_") => true,
        _ => false,
    }
}

/// `dbPlacementStatus::isFixed` — is this instance an obstacle rather than something to place?
///
/// ⛔ **Three statuses, and `COVER` is the one that is easy to miss.** `NONE`, `UNPLACED`,
/// `SUGGESTED` and `PLACED` are all movable.
///
/// ⚠️ This is the dbInst STATUS alone. The negotiation legalizer's `cell.fixed` also takes a
/// placed BLOCK since the f11b4276 pin — see [`negotiation_fixed`].
pub fn status_is_fixed(placement_status: &str) -> bool {
    matches!(placement_status, "LOCKED" | "FIRM" | "COVER")
}

/// `initFromDb`'s `cell.fixed` (OpenROAD #12071, in the f11b4276 pin):
/// `status.isFixed() || (cell.node && cell.node->isFixed())`.
///
/// 🔑 **A placed BLOCK is fixed in negotiation now.** `dbToOpendp` warns DPL-404 and sets its
/// network NODE fixed, and `initFromDb` reads the node too. Before the pin it read the dbInst
/// status alone, so a placed-but-not-fixed macro was swept and its answer discarded.
/// `is_block` is `Node::isBlock`: master type exactly `BLOCK`.
pub fn negotiation_fixed(placement_status: &str, is_block: bool) -> bool {
    status_is_fixed(placement_status) || is_block
}

/// `dbOrientType` rotated by 90 degrees: `getBbox`'s `swapWidthHeight`.
pub fn swaps_width_height(orient: &str) -> bool {
    matches!(orient, "R90" | "R270" | "MXR90" | "MYR90")
}

/// `Node::isStdCell` — `dbInst::isCore() || dbInst::isEndCap()`.
///
/// ⛔ **This is the gate on the WRITE-BACK, not on the model.** `updateDbInstLocations` moves a
/// node only `if (!cell->isFixed() && cell->isStdCell())`, so a macro that the negotiation
/// legalizer swept — and it does sweep placed-but-not-fixed macros — never reaches the database.
///
/// 🔑 **Which is how upstream reconciles two things that look contradictory**: `initFromDb` reads
/// the dbInst's status and calls the macro movable, while `dbToOpendp` warns DPL-404 and sets the
/// NETWORK node fixed. The macro is negotiated and its answer is then discarded. ⟹ A cell being
/// in the sweep and a cell being written back are two different questions.
pub fn is_std_cell(master_type: &str) -> bool {
    let t = crate::drc::canonical_master_type(master_type);
    t.starts_with("CORE") || t.starts_with("ENDCAP")
}

/// Does a swept cell the write-back skips still end with its network NODE at the negotiated spot?
///
/// `commitNegotiationPosToDpl` guards on `cell.fixed` — the dbInst status — and nothing else, so a
/// placed-not-fixed macro's node takes its grid position even though `updateDbInstLocations`
/// (node fixed, not a std cell) never writes it. `findDisplacementStats` then counts the gap.
pub fn node_takes_discarded_position(status_fixed: bool) -> bool {
    !status_fixed
}

/// A cell's width in SITES — `initFromDb`'s sizing.
///
/// ⛔ **`round(width / site_width)`, floored at 1 — NOT `divCeil`.** `Grid::gridWidth` uses
/// `divCeil`, so the two disagree for a cell whose width is a fraction of a site below a whole
/// number: 1.4 sites rounds to 1 and ceils to 2.
///
/// ⚠️ Transcribed as-is. The negotiation model measures congestion in its own grid, and using the
/// wider `divCeil` here would make cells claim a site they do not occupy — inventing overuse that
/// the algorithm would then work to resolve.
pub fn cell_width_in_sites(master_width: i64, site_width: i64) -> i32 {
    if site_width <= 0 {
        return 1;
    }
    (1).max((master_width as f64 / site_width as f64).round() as i32)
}

/// `Grid::gridWidth` — a cell's width in the DPL grid, `divCeil(width, site_width)`.
///
/// ⛔ **Not the same as [`cell_width_in_sites`], which ROUNDS.** `NegCell::width` rounds and
/// drives usage, capacity, cost and `inDie`; this ceils and drives the occupancy stamp,
/// `checkPadding`, `checkOneSiteGap` and `checkPixels`. For a master 263.16 sites wide the two
/// answer 263 and 264, and the extra column decides whether a neighbour may sit there.
///
/// ⚠️ `divCeil` upstream is `ceil(double(a) / b)` — a float divide, so it is exact here rather
/// than the usual integer `(a + b - 1) / b` (which would overflow on a large enough width).
pub fn grid_width_in_sites(master_width: i64, site_width: i64) -> i32 {
    if site_width <= 0 {
        return 1;
    }
    (master_width as f64 / site_width as f64).ceil() as i32
}

/// The starting grid position — **`gridRoundX`** for x, **`gridRoundY`** for y, then clamped.
///
/// ⛔ **BOTH AXES ROUND, and x did not always.** Upstream `e83b52b4cc` (*"negotiation initial
/// snapping, round on x direction instead of truncating"*, in the `945a9f4` → `7d490b8` window)
/// replaced `gridX` with the new `gridRoundX` here, giving the reason at the call site:
///
/// > Round to the nearest site/row in both directions (as `Opendp::legalPt` does) so an
/// > already-legal instance keeps its position instead of drifting left/down by up to one site.
///
/// ⚠️ **This is the same defect class as the `gridRoundY` tie, one axis over** — and the comment
/// that used to sit here, *"`x` FLOORS and `y` ROUNDS"*, was a faithful transcription of code
/// upstream has since decided was wrong. A correct transcription of the old rule is still wrong at
/// the new pin.
///
/// 🔑 `gridRoundX(x) = divRound(x, site_width)` and `divRound(a, b) = round(double(a) / b)`, so a
/// tie goes **AWAY FROM ZERO — up, i.e. right** for the positive coordinates this sees. Rust's
/// `f64::round()` has the same tie rule, so the transcription is direct.
///
/// ℹ️ Upstream's `divRound` takes `int`; the DBU values here are `i64` and so nominally WIDER.
/// It cannot bite in practice — a die coordinate is ~1e7 DBU against `i32`'s 2.1e9 — but the
/// widening is ours, not the reference's.
///
/// 🔑 The clamp uses `grid_w - width` and `grid_h - height`, not `grid_w`/`grid_h`, so the whole
/// footprint stays on the grid rather than just the origin.
pub fn init_position(
    x_dbu: i64, y_dbu: i64, core_x: i64, core_y: i64, site_width: i64,
    row_y: &[i32], width: i32, height: i32, grid_w: i32, grid_h: i32,
) -> (i32, i32) {
    // `gridRoundX` — nearest site column, NOT the floor. See the note above.
    let gx = ((x_dbu - core_x) as f64 / site_width as f64).round() as i32;
    let rel_y = y_dbu - core_y;
    // `gridRoundY` — snap DOWN, then take the row above when it is AT LEAST AS CLOSE.
    //
    // ⛔ **`>=`, so a cell exactly halfway between two rows rounds UP.** A "nearest row" search
    // that keeps the first minimum rounds it DOWN, and the two answers differ by a whole row.
    // ⚠️ Measured on `row_boundary_filter`: the cell sits at y = 7000 with rows at 5600 and
    // 8400 — 1400 either way. Upstream reports it rounding to 8400 in its own log, snaps it
    // sideways within that row, and never negotiates it; we started it a row lower and finished
    // a row lower.
    //
    // 🔑 **Only `g` and `g + 1` are ever considered**, and `g + 1` must be a real row — upstream
    // guards `grid_y < size() - 1` over a table of `row_count` entries. `row_y` here carries
    // `row_count + 1` (its last entry is the top of the core, not a row), so the guard is two
    // from the end.
    let gy = {
        let g = row_y.iter().rposition(|&ry| ry as i64 <= rel_y).unwrap_or(0);
        let above_exists = g < row_y.len().saturating_sub(2);
        if above_exists
            && (row_y[g] as i64 - rel_y).abs() >= (row_y[g + 1] as i64 - rel_y).abs()
        {
            g + 1
        } else {
            g
        }
    } as i32;
    (gx.clamp(0, (grid_w - width).max(0)), gy.clamp(0, (grid_h - height).max(0)))
}

/// `updateDrcHistoryCosts` — make the squares under a DRC-violating cell more expensive.
///
/// For every active cell whose CURRENT position fails a `PlacementDRC` rule, every square of its
/// footprint gets `hist_cost += HIST_INCREMENT * drcCount`.
///
/// ⛔ **NOT deduped, unlike [`update_history_costs`].** That one carries a generation stamp so a
/// square shared by several active cells is bumped once; this one has no such guard, so a square
/// under two DRC-violating cells is bumped TWICE. The asymmetry is upstream's, in two functions
/// twenty lines apart — transcribed, not tidied.
///
/// ⚠️ **The bump is `drcCount`, not 1.** A position failing two rules earns twice the pressure of
/// one failing a single rule.
///
/// 🔑 **It prices a different fault from `updateHistoryCosts`.** That one prices an OVERUSED
/// square; this one prices a POSITION. A cell can sit alone on its squares, overusing nothing,
/// and still be stuck somewhere it must be pushed off — without this the loop builds no pressure
/// to move it and the run converges with the violation in place.
pub fn update_drc_history_costs(pixels: &mut [NegPixel], footprints: &[(Vec<usize>, i32)]) {
    for (fp, count) in footprints {
        for &pid in fp {
            pixels[pid].hist_cost += consts::HIST_INCREMENT * *count as f64;
        }
    }
}

/// `updateHistoryCosts` — make contested squares more expensive for the next iteration.
///
/// For every square under an active cell, **deduped so a square shared by several cells is bumped
/// once**: `hist_cost += HIST_INCREMENT * overuse`.
///
/// 🔑 **This is what makes negotiation terminate.** Present congestion alone oscillates — two
/// cells swap into each other's square forever. History remembers which squares keep being fought
/// over and prices them out, so the contest resolves instead of repeating.
///
/// ⚠️ **A mutation that does not COMPILE proves nothing.** Deleting the dedupe outright leaves
/// `seen` unused and the build fails — which prints no test results at all, and reads at a glance
/// exactly like a clean run. The honest mutation keeps `seen.insert(pid)` and drops only the skip.
///
/// ⚠️ **Only squares with `overuse > 0` are bumped.** A square that is merely occupied is not
/// contested, and raising its price would penalise a cell for sitting somewhere legal.
pub fn update_history_costs(pixels: &mut [NegPixel], footprints: &[Vec<usize>]) {
    let mut seen = std::collections::HashSet::new();
    for fp in footprints {
        for &pid in fp {
            if !seen.insert(pid) {
                continue; // already bumped this iteration
            }
            let ov = pixels[pid].overuse();
            if ov > 0 {
                pixels[pid].hist_cost += consts::HIST_INCREMENT * ov as f64;
            }
        }
    }
}

/// One cell in the negotiation model — upstream's `NegCell`.
///
/// ⚠️ Coordinates are in GRID units (site columns, row indices), not DBU. The negotiation grid is
/// its own, separate from `dpl`'s `Grid`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NegCell {
    pub name: String,
    pub x: i32,
    pub y: i32,
    /// Width in SITES and height in ROWS.
    pub width: i32,
    pub height: i32,
    pub fixed: bool,
    pub legal: bool,
}

/// The negotiation grid — `NegotiationLegalizer::buildGrid`.
///
/// Built by resetting every square, then blockading the fixed cells:
///
/// ```text
/// capacity  = is_valid ? 1 : 0      usage = 0      hist_cost = 1.0
/// row_has_sites[y] = any square in row y has capacity > 0
/// for each FIXED cell footprint:  capacity = 0,  usage = 1
/// ```
///
/// ⛔ **A fixed cell sets `capacity = 0`, not merely `usage = 1`.** It is a hard blockage, so
/// `negotiation_cost` returns `INF_COST` there — a movable cell can never be considered for that
/// square, however cheap the displacement. Recording only the usage would make a fixed cell look
/// like a single overlap that negotiation could bargain away.
///
/// ⚠️ **`hist_cost` starts at 1.0, not 0.** The cost is `hist_cost * (usage + 1) / capacity`, so a
/// zero start would make every square free on the first iteration and the whole congestion term
/// inert until something bumped it.
///
/// ℹ️ **Footprint only — padding is left to `PlacementDRC`**, which knows both masters and can
/// apply class-pair rules that a plain capacity cannot express. The capacity and usage never see
/// padding; only the occupancy stamp (`cell`, `reserver`) does.
pub struct NegGrid {
    pub width: usize,
    pub height: usize,
    pixels: Vec<NegPixel>,
    row_has_sites: Vec<bool>,
    /// Each occupant's padding in sites, `(left, right)`, by occupant index. Missing is `(0, 0)`.
    pub pads: Vec<(i32, i32)>,
    /// Where each occupant was last painted, `(x, y)` in squares — the node position
    /// `syncCellToDplGrid` gives a cell (`left = x·site`, `bottom = gridYToDbu(y)`), which
    /// `checkEdgeSpacing` reads for every NEIGHBOUR it finds through `pixel->cell`.
    pub at: Vec<Option<(i32, i32)>>,
}

impl NegGrid {
    /// `valid(x, y)` is the `dpl` Grid's `is_valid` for that square.
    pub fn build(width: usize, height: usize, valid: &dyn Fn(usize, usize) -> bool) -> NegGrid {
        let mut pixels = vec![NegPixel::default(); width * height];
        for y in 0..height {
            for x in 0..width {
                let p = &mut pixels[y * width + x];
                p.capacity = if valid(x, y) { 1 } else { 0 };
                p.usage = 0;
                p.hist_cost = 1.0;
            }
        }
        let mut g = NegGrid { width, height, pixels, row_has_sites: vec![false; height], pads: Vec::new(), at: Vec::new() };
        g.recompute_rows();
        g
    }

    fn recompute_rows(&mut self) {
        for y in 0..self.height {
            self.row_has_sites[y] = (0..self.width).any(|x| self.at(x, y).capacity > 0);
        }
    }

    /// Blockade a fixed cell's footprint: `capacity = 0`, `usage = 1`.
    /// `gridAt(x, y).capacity` — 1 for a usable square, 0 for **no site OR a fixed blockage**.
    ///
    /// 🔑 Out-of-grid reads 0, which is what `initialSnap`'s `placeable` wants: upstream tests
    /// `inDie` first and then every square's capacity, and a square off the grid is not one a
    /// cell may occupy either way.
    pub fn capacity_at(&self, x: i32, y: i32) -> i32 {
        if x < 0 || y < 0 || x as usize >= self.width || y as usize >= self.height {
            return 0;
        }
        self.pixels[y as usize * self.width + x as usize].capacity
    }

    /// `initialSnap`'s `occupied`: off the grid (`!gridExists`) or `usage > 0` — before any
    /// movable usage is seeded, a fixed cell's blockade.
    pub fn occupied_at(&self, x: i32, y: i32) -> bool {
        if x < 0 || y < 0 || x as usize >= self.width || y as usize >= self.height {
            return true;
        }
        self.pixels[y as usize * self.width + x as usize].usage > 0
    }

    pub fn blockade(&mut self, x: i32, y: i32, w: i32, h: i32) {
        for dy in 0..h {
            for dx in 0..w {
                let (gx, gy) = (x + dx, y + dy);
                if gx < 0 || gy < 0 || gx as usize >= self.width || gy as usize >= self.height {
                    continue;
                }
                let p = &mut self.pixels[gy as usize * self.width + gx as usize];
                p.capacity = 0;
                p.usage = 1;
            }
        }
        self.recompute_rows();
    }

    pub fn at(&self, x: usize, y: usize) -> &NegPixel {
        &self.pixels[y * self.width + x]
    }

    /// ⚠️ A row with no usable square at all — `isValidRow` rejects any cell spanning it.
    pub fn row_has_sites(&self, y: i32) -> bool {
        y >= 0 && (y as usize) < self.height && self.row_has_sites[y as usize]
    }

    /// `addUsage(cell, delta)` over a footprint.
    pub fn add_usage(&mut self, x: i32, y: i32, w: i32, h: i32, delta: i32) {
        for dy in 0..h {
            for dx in 0..w {
                let (gx, gy) = (x + dx, y + dy);
                if gx < 0 || gy < 0 || gx as usize >= self.width || gy as usize >= self.height {
                    continue;
                }
                self.pixels[gy as usize * self.width + gx as usize].usage += delta;
            }
        }
    }

    /// `Grid::paintPixel(cell, x, y)` — stamp this cell over its footprint.
    ///
    /// ⛔ **Unconditional, so a later painter OVERWRITES an earlier one.** Upstream writes
    /// `pixel->cell = cell` with no test of what was there, which is what makes the slot lossy
    /// under overlap. Refusing to overwrite would make our occupancy MORE complete than the
    /// reference's and change what every `PlacementDRC` check sees.
    ///
    /// ⛔ **Then `paintCellPadding`: the `left` squares before the footprint and the `right` squares
    /// after it, over the same rows, are RESERVED by this cell** — again unconditionally.
    pub fn paint_cell(&mut self, idx: usize, x: i32, y: i32, w: i32, h: i32) {
        if self.at.len() <= idx {
            self.at.resize(idx + 1, None);
        }
        self.at[idx] = Some((x, y));
        for dy in 0..h {
            for dx in 0..w {
                let (gx, gy) = (x + dx, y + dy);
                if gx < 0 || gy < 0 || gx as usize >= self.width || gy as usize >= self.height {
                    continue;
                }
                self.pixels[gy as usize * self.width + gx as usize].cell = Some(idx);
            }
        }
        let (left, right) = self.pad(idx);
        for gx in (x - left..x).chain(x + w..x + w + right) {
            for gy in y..y + h {
                if gx < 0 || gy < 0 || gx as usize >= self.width || gy as usize >= self.height {
                    continue;
                }
                self.pixels[gy as usize * self.width + gx as usize].reserver = Some(idx);
            }
        }
    }

    /// An occupant's padding, `(left, right)` in sites.
    pub fn pad(&self, idx: usize) -> (i32, i32) {
        self.pads.get(idx).copied().unwrap_or((0, 0))
    }

    /// `pixel->padding_reserved_by` at a square, `None` off the grid.
    pub fn reserver(&self, x: i32, y: i32) -> Option<usize> {
        if x < 0 || y < 0 || x as usize >= self.width || y as usize >= self.height {
            return None;
        }
        self.at(x as usize, y as usize).reserver
    }

    /// `Grid::erasePixel(cell)` — clear this cell's stamp over its footprint.
    ///
    /// ⛔ **`if (pixel->cell == cell)` — a cell clears ONLY its own stamp.** Clearing the square
    /// unconditionally would erase a co-located cell that upstream leaves in place; not testing
    /// it at all would leave a stale stamp behind a cell that has moved. Both are wrong in a
    /// direction the gate cannot see, because the difference only shows on shared squares.
    ///
    /// ⛔ **Over the PADDED span** (`gridCoveringPadded`: `left` squares before to `right` after),
    /// clearing the occupancy AND the padding reservation where this cell holds them.
    pub fn erase_cell(&mut self, idx: usize, x: i32, y: i32, w: i32, h: i32) {
        let (left, right) = self.pad(idx);
        for dy in 0..h {
            for gx in x - left..x + w + right {
                let gy = y + dy;
                if gx < 0 || gy < 0 || gx as usize >= self.width || gy as usize >= self.height {
                    continue;
                }
                let p = &mut self.pixels[gy as usize * self.width + gx as usize];
                if p.cell == Some(idx) {
                    p.cell = None;
                }
                if p.reserver == Some(idx) {
                    p.reserver = None;
                }
            }
        }
    }

    /// `pixel->cell` at a square, `None` off the grid or where nothing is stamped.
    pub fn occupant(&self, x: i32, y: i32) -> Option<usize> {
        if x < 0 || y < 0 || x as usize >= self.width || y as usize >= self.height {
            return None;
        }
        self.at(x as usize, y as usize).cell
    }

    /// Total overuse across the grid — zero is what the negotiation converges to.
    pub fn total_overuse(&self) -> i32 {
        self.pixels.iter().map(|p| p.overuse()).sum()
    }
}

/// One square of the negotiation grid.
///
/// 🔑 `usage` is what makes this "negotiated": a site may be claimed by more than one cell, and the
/// excess is the pressure the algorithm works to remove. `hist_cost` remembers contested sites
/// across iterations so a site that keeps being fought over becomes expensive.
#[derive(Debug, Clone, Default)]
pub struct NegPixel {
    pub usage: i32,
    pub hist_cost: f64,
    /// 1 for a usable square, 0 for a blockage or a fixed cell's footprint.
    pub capacity: i32,
    /// `Pixel::cell` — WHICH cell is stamped here, or `None`.
    ///
    /// ⛔ **This is a different question from `usage > 0` and the two disagree under overlap.**
    /// `usage` counts every cell claiming the square; this holds ONE index, the last painter's.
    /// `PlacementDRC` reads this one — `checkPadding` tests `pixel->cell` and `checkOneSiteGap`
    /// tests it for abutment — so a check driven off `usage` is answering a question upstream
    /// never asks.
    ///
    /// ⚠️ **A ripped-up cell can therefore blank a square another cell still claims**, because
    /// `erasePixel` clears the slot when it holds THIS cell and `usage` is decremented
    /// separately. Upstream says so in `legalize`: *"overlapping cells share a single
    /// pixel->cell slot; when one is ripped up, the other's presence is lost"*, and calls
    /// `syncAllCellsToDplGrid` to repair it before counting violations. That lossiness is
    /// behaviour, not a bug to improve on.
    pub cell: Option<usize>,
    /// `Pixel::padding_reserved_by` — the cell whose PADDING covers this square, or `None`.
    ///
    /// ⛔ **Last painter wins here too**, and a cell clears only its own reservation.
    /// `PlacementDRC::checkPadding` reads it beside `cell`: a square nobody occupies can still be
    /// in another cell's spacing.
    pub reserver: Option<usize>,
}

impl NegPixel {
    /// Sites claimed beyond what the square can serve — `max(usage - CAPACITY, 0)`.
    ///
    /// ⚠️ **One cell per square is not overuse**, because an ordinary site has `capacity = 1`.
    /// Treating any usage as overuse would report a legal design as fully congested and the
    /// negotiation would never terminate.
    ///
    /// ⛔ **`capacity`, not the constant 1, and the two differ on every capacity-0 square.** A
    /// fixed cell's footprint carries `capacity = 0` with `usage = 1`, so it reads as overused by
    /// ONE all on its own, and a movable cell landing on it reads TWO rather than one. That is
    /// upstream's arithmetic and it changes the SWEEP ORDER: `sortByNegotiationOrder` ranks by
    /// overuse first, so a cell overlapping a fixed cell is negotiated earlier than one merely
    /// overlapping a movable one.
    ///
    /// ⚠️ Measured on `gcd`, which has 255 FIXED components: `_388_` sorted seventh upstream and
    /// ninth here, and every other cell in the first twelve agreed. A design with no fixed cells
    /// cannot show the difference at all.
    ///
    /// 🔑 It stays invisible in the violation counts because nothing ever scans a FIXED cell's
    /// footprint — the counting loop, the history update and the sort all walk ACTIVE cells — so
    /// a capacity-0 square is only ever read through a movable cell sitting on one.
    pub fn overuse(&self) -> i32 {
        (self.usage - self.capacity).max(0)
    }
}

/// The key `sortByNegotiationOrder` sorts on.
///
/// ⛔ **`(overuse DESC, height ASC, width ASC, idx ASC)`** — overuse descending, then the
/// **SMALLEST** cells first. The trailing index is the determinism tie-break, the same role
/// `sequence` plays in `diamondSearch`. Upstream builds this as a decorate-sort and its comment
/// records that the decorated form *"yields identical results to scoring (a, b) directly"*, so
/// the decoration is a speed-up rather than a behaviour change.
///
/// ⚠️ **Only the overuse key is descending, and getting the other two backwards is quiet.** This
/// read `height DESC, width DESC` until 2026-09-02. Nothing could catch it while every cell in
/// the sweep was there for OVERLAP — the first key separated them and the rest never ran. It
/// became visible the moment DRC violations started putting non-overused cells into the sweep,
/// where overuse ties at 0 for everyone and the height key decides.
///
/// 🔑 Measured on `multi_height_one_site_gap_disallow`: a single-height and a double-height cell
/// with a one-site gap between them. Smallest-first moves the SINGLE-height cell one site, which
/// is the reference's answer; tallest-first moves the double-height one instead and both cells
/// end up somewhere upstream never puts them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SortKey {
    pub overuse: i32,
    pub height: i32,
    pub width: i32,
    pub idx: usize,
}

impl Ord for SortKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Most-overused first, then SHORTEST, then NARROWEST, then lowest index.
        other
            .overuse
            .cmp(&self.overuse)
            .then(self.height.cmp(&other.height))
            .then(self.width.cmp(&other.width))
            .then(self.idx.cmp(&other.idx))
    }
}
impl PartialOrd for SortKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Order the active cells for one negotiation sweep.
pub fn sort_by_negotiation_order(keys: &mut [SortKey]) {
    keys.sort();
}

/// The algorithm's constants, whose "defaults match the NBLG paper" per upstream's own comment.
///
/// ⚠️ Transcribed rather than chosen. `INF_COST` in particular is **`INT_MAX / 2`**, not an
/// arbitrary large number — costs are compared against it directly, and a different magnitude
/// changes which candidates the branch-and-bound prunes.
pub mod consts {
    /// `kInfCost` — an unusable location. ⚠️ `INT_MAX / 2`, ~1.07e9, NOT 1e18.
    pub const INF_COST: f64 = (i32::MAX / 2) as f64;
    /// `kSiteSearchWindow` — base search width along the row, in sites.
    pub const SITE_SEARCH_WINDOW: i32 = 20;
    /// `kRowSearchWindow` — base search width across rows.
    pub const ROW_SEARCH_WINDOW: i32 = 5;
    /// `kDrcPenalty` — base DRC penalty, scaled by `(1 + iter)`.
    pub const DRC_PENALTY: f64 = 5.0;
    /// `kMaxIterNeg` / `kMaxIterNeg2` — the phase-1 and phase-2 iteration limits.
    pub const MAX_ITER_NEG: i32 = 400;
    pub const MAX_ITER_NEG2: i32 = 1000;
    /// `kIsolationPt` — from this iteration on, a cell that is already legal is skipped.
    /// ⚠️ It is **1**, so the isolation applies from the SECOND iteration: only the first pass
    /// rips up every active cell regardless of legality.
    pub const ISOLATION_PT: i32 = 1;
    /// `kMfDefault` / `kThDefault` — the displacement penalty past the threshold, in sites.
    pub const MAX_DISP_MULTIPLIER: f64 = 1.5;
    pub const MAX_DISP_THRESHOLD: i64 = 30;
    /// `kHfDefault` — how much history a unit of overuse adds.
    pub const HIST_INCREMENT: f64 = 1.0;
}

/// The cost a candidate location is judged by, as `kInfCost` — a location that cannot be used.
pub use consts::INF_COST;

/// `targetCostFromDisp` — the displacement term.
///
/// `disp + multiplier * max(0, disp - threshold)`: linear in displacement, then steeper once it
/// passes the threshold.
///
/// 🔑 **Monotone in `disp`, and `findBestLocation` depends on that.** The wavefront search prunes
/// as soon as a wavefront's displacement cost plus the congestion floor exceeds the incumbent —
/// which is only sound because this never decreases as displacement grows.
pub fn target_cost_from_disp(disp: i64, multiplier: f64, threshold: i64) -> f64 {
    disp as f64 + multiplier * (disp - threshold).max(0) as f64
}

/// `rowDispInSites` — a row jump priced in SITE WIDTHS, not counted as one step.
///
/// ⛔ **Upstream `c53381e83f` (*"equalize weight of heigh and width of a site"*, in the
/// `945a9f4` → `7d490b8` window) with its own reason:**
///
/// > A row is several site widths tall (7.4x on nangate45), so adding raw row and site counts
/// > would price a row jump like a single site step.
///
/// The conversion goes through the REAL per-row origins, so non-uniform (hybrid) row heights are
/// exact rather than assumed equal — upstream caches them in `row_y_dbu_`; ours is `Grid::row_y`,
/// which already carries `row_count + 1` entries with the last being the top of the core, the same
/// shape upstream adopted.
///
/// 🔑 **The origin cancels**, because this is a difference of two entries — so it does not matter
/// that `row_y` here is core-relative where upstream's is absolute.
///
/// ⚠️ **`+ site_width / 2` then integer division: it ROUNDS.** Both operands are non-negative
/// (`dy` is an absolute value), so the truncation is a floor and the result is nearest-with-ties-up.
pub fn row_disp_in_sites(row_y: &[i32], site_width: i32, y_from: i32, y_to: i32) -> i64 {
    let a = row_y[y_from.clamp(0, row_y.len() as i32 - 1) as usize] as i64;
    let b = row_y[y_to.clamp(0, row_y.len() as i32 - 1) as usize] as i64;
    let dy = (b - a).abs();
    let sw = site_width as i64;
    (dy + sw / 2) / sw
}

/// `displacementInSites` — **the one definition of displacement: site widths on BOTH axes.**
///
/// ⛔ **This REPLACED `NegCell::displacement()`, which upstream deleted** in `c53381e83f`. The old
/// one was `|x - init_x| + |y - init_y|` with y counted in ROWS, so one row of vertical movement
/// cost the same as one site of horizontal movement — on nangate45 that under-priced a row jump by
/// 7.4x.
///
/// ⚠️ **It is not only the cost that moves.** `findBestLocation`'s wavefront is ordered by this
/// quantity, so re-pricing it re-orders which candidates are tried and therefore which ties are
/// broken. See [`enumerate_candidates`].
pub fn displacement_in_sites(
    row_y: &[i32], site_width: i32, init_x: i32, init_y: i32, at_x: i32, at_y: i32,
) -> i64 {
    (at_x - init_x).abs() as i64 + row_disp_in_sites(row_y, site_width, init_y, at_y)
}

/// `targetCost` — displacement measured from the cell's INIT position, in SITE WIDTHS on both axes.
///
/// ⛔ **From `init_x`/`init_y`, NOT from where the cell currently sits.** The init position is
/// where global placement put it, and it does not move as the cell is ripped up and re-placed
/// across iterations. Measuring from the current position instead would let a cell drift
/// arbitrarily far over many iterations, one cheap step at a time.
pub fn target_cost(
    row_y: &[i32], site_width: i32, x: i32, y: i32, init_x: i32, init_y: i32,
    multiplier: f64, threshold: i64,
) -> f64 {
    let disp = displacement_in_sites(row_y, site_width, init_x, init_y, x, y);
    target_cost_from_disp(disp, multiplier, threshold)
}

/// `negotiationCost` — displacement plus the PathFinder congestion term.
///
/// For each square of the footprint: `cost += hist_cost * (usage + 1) / capacity`. That is the
/// classic `h * p` — history times present congestion (upstream's comment cites "Eq. 10").
///
/// ⚠️ **`usage + 1`** counts the cell being considered, so a square already holding one cell reads
/// as 2/1 rather than 1/1. Without the `+1` an occupied square looks exactly as cheap as an empty
/// one and the algorithm never separates overlaps.
///
/// ⛔ `capacity == 0` is a blockage and returns `INF_COST`; so does a square off the grid.
///
/// `abort_bound` is a branch-and-bound cut: the caller's incumbent cost. Returning early once the
/// running total passes it is safe because every remaining term is non-negative.
pub fn negotiation_cost(
    footprint: impl Iterator<Item = Option<(i32, i32, f64)>>,
    target: f64,
    abort_bound: f64,
) -> f64 {
    let mut cost = target;
    if cost > abort_bound {
        return cost;
    }
    for square in footprint {
        match square {
            // Off the grid, or a blockage: unusable.
            None => return cost + INF_COST,
            Some((usage, capacity, hist)) => {
                if capacity == 0 {
                    return cost + INF_COST;
                }
                cost += hist * ((usage + 1) as f64 / capacity as f64);
                if cost > abort_bound {
                    return cost;
                }
            }
        }
    }
    cost
}

/// `Opendp::checkMasterSym` — may this master take the orientation the row imposes?
///
/// ⛔ **The question is asked of the MASTER's LEF `SYMMETRY`, not of the cell's current
/// orientation.** `isValidRow` reads the row's required orientation from
/// `getSiteOrientation(gridX, rowIdx, site)` and asks whether the master is allowed to be turned
/// that way; a master with no `SYMMETRY` line can only sit `R0`.
///
/// 🔑 **`R0` is unconditional and every other orientation needs a bit.** The three compound cases
/// are conjunctions, not disjunctions: `R180` is a flip about both axes and needs BOTH `X` and
/// `Y`; `MXR90`/`MYR90` need `ROT90` AND `X` AND `Y`. Reading either as an `or` would accept
/// masters upstream refuses, on exactly the designs that mix orientations.
///
/// ⚠️ **An orientation this function does not recognise is REFUSED, not waved through** —
/// upstream's `default:` arm returns false. A row whose orientation string we failed to parse
/// must not silently become a legal row for every master.
///
/// Reference: `Opendp::checkMasterSym`, `src/dpl/src/Place.cpp`, and the `Symmetry_X` /
/// `Symmetry_Y` / `Symmetry_ROT90` bits from `src/dpl/src/util/symmetry.h`.
pub fn check_master_sym(sym_x: bool, sym_y: bool, sym_r90: bool, orient: &str) -> bool {
    match orient {
        "R0" => true,
        "MX" => sym_x,
        "MY" => sym_y,
        "R180" => sym_x && sym_y,
        "R90" | "R270" => sym_r90,
        "MXR90" | "MYR90" => sym_r90 && sym_x && sym_y,
        _ => false,
    }
}

/// Why a candidate position is not legal. `Legal` is the only passing value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Legality {
    Legal,
    OffDie,
    RowHasNoSites,
    RowRejectsSite,
    Blockage,
    Overused,
    /// The cell fails one of `PlacementDRC`'s four checks.
    DrcViolation,
    /// ⛔ No DRC checker was supplied. Upstream fails the cell in this case rather than passing
    /// it — a missing checker is "cannot vouch for this", not "nothing wrong".
    DrcUnavailable,
}

/// `isValidRow` — may this cell sit in this row, at this column?
///
/// 1. the row span must be inside the grid;
/// 2. **every** row of the span must have sites — a multi-row cell may not straddle a gap;
/// 3. the row must offer the cell's site (`getSiteOrientation`).
///
/// ⬜ Upstream also checks **master symmetry** (`checkMasterSym`) and, for multi-row cells,
/// **power-stack compatibility** (`checkRowPowerCompatible`). Neither is implemented here and both
/// are reported by the caller rather than skipped in silence.
pub fn is_valid_row(
    row: i32,
    height: i32,
    grid_h: i32,
    row_has_sites: &dyn Fn(i32) -> bool,
    row_offers_site: &dyn Fn(i32) -> bool,
) -> Legality {
    if row < 0 || row + height > grid_h {
        return Legality::OffDie;
    }
    for dy in 0..height {
        if !row_has_sites(row + dy) {
            return Legality::RowHasNoSites;
        }
    }
    if !row_offers_site(row) {
        return Legality::RowRejectsSite;
    }
    Legality::Legal
}

/// `isCellLegal` — is the cell legally placed where it is?
///
/// ⛔ **Upstream returns FALSE when the DRC engine is unavailable**, logging *"DRC objects not
/// available!"*. It treats a missing checker as "cannot vouch for this cell", not as "no news is
/// good news" — so `drc_ok` here is `Option<bool>` rather than `bool`, and `None` fails the cell
/// exactly as upstream does.
///
/// ✅ **The DRC clause is WIRED as of 2026-09-02** (`crate::drc::check_drc`), so the divergence
/// declared when this was first written is closed. It read: *a cell upstream rejects for edge
/// spacing, blocked layers, padding or a one-site gap is legal here, so this engine considers
/// fewer cells illegal and settles somewhere upstream would not.*
///
/// ⚠️ **Order is upstream's fast path**: `inDie → isValidRow → fence → DRC → footprint`, cheapest
/// first, bailing on the first failure.
pub fn is_cell_legal(
    in_die: bool,
    row_ok: Legality,
    drc_ok: Option<bool>,
    footprint: impl Iterator<Item = (i32, i32)>,
) -> Legality {
    if !in_die {
        return Legality::OffDie;
    }
    if row_ok != Legality::Legal {
        return row_ok;
    }
    // ⛔ `None` = no checker. Upstream fails the cell rather than passing it.
    match drc_ok {
        None => return Legality::DrcUnavailable,
        Some(false) => return Legality::DrcViolation,
        Some(true) => {}
    }
    for (usage, capacity) in footprint {
        if capacity == 0 {
            return Legality::Blockage;
        }
        if (usage - 1).max(0) > 0 {
            return Legality::Overused;
        }
    }
    Legality::Legal
}

/// `verticalWindowRows` — which rows a cell's search window covers.
///
/// Two sides walk outward from `seed_y`: `below` (+1) and `above` (-1). Each has its own **quota**
/// (`count_per_side`) of usable rows and its own **distance cap** (`max_scan`).
///
/// A side closes when it fills its quota, exhausts its cap, or meets a **hard wall** — the die edge
/// or a band of rows with no placement sites at all.
///
/// ⛔ **Unfilled quota is DONATED to the other side**, which is reopened and given a longer cap
/// (`min(2 * max_scan, max_displacement_y)`). A side closed at a wall is `walled` and **cannot
/// take** a donation; a side that merely filled its quota can be reopened by one. If both are
/// walled short, the unspent quota is never used.
///
/// ⚠️ **The RETURNED ORDER is `seed, below…, above…` — not sorted by distance.** `findBestLocation`
/// ties on a `ScanRank` whose middle term is the position in this list, so reordering it changes
/// which of two equally-costed rows wins.
///
/// 🔑 **A row counts only if it can host the cell SOMEWHERE in the horizontal span.** Probing a
/// single column would call a row beside a macro usable (or dead) on the evidence of one square.
#[allow(clippy::too_many_arguments)]
pub fn vertical_window_rows(
    seed_y: i32,
    height: i32,
    grid_h: i32,
    count_per_side: i32,
    max_scan: i32,
    extended_cap: i32,
    allow_extension: bool,
    row_has_sites: &dyn Fn(i32) -> bool,
    row_usable: &dyn Fn(i32) -> bool,
) -> Vec<i32> {
    let hard_wall = |r: i32| -> bool {
        if r < 0 || r + height > grid_h {
            return true;
        }
        (0..height).any(|dy| !row_has_sites(r + dy))
    };

    struct Side {
        dir: i32,
        step: i32,
        quota: i32,
        cap: i32,
        closed: bool,
        walled: bool,
        found: Vec<i32>,
    }
    let mk = |dir| Side { dir, step: 0, quota: count_per_side, cap: max_scan,
                          closed: false, walled: false, found: Vec::new() };
    let (mut below, mut above) = (mk(1), mk(-1));

    // One step of `self`, with `other` available to receive a donation.
    fn step_side(
        s: &mut Side, o: &mut Side, seed_y: i32, extended_cap: i32, allow_extension: bool,
        hard_wall: &dyn Fn(i32) -> bool, row_usable: &dyn Fn(i32) -> bool,
    ) {
        if s.closed {
            return;
        }
        if s.quota == 0 {
            s.closed = true; // quota filled — a later donation may reopen us
            return;
        }
        if s.step >= s.cap || hard_wall(seed_y + s.dir * (s.step + 1)) {
            s.closed = true;
            s.walled = true;
            if allow_extension && s.quota > 0 && !o.walled {
                o.quota += s.quota;
                o.cap = extended_cap;
                o.closed = false;
                s.quota = 0;
            }
            return;
        }
        s.step += 1;
        let r = seed_y + s.dir * s.step;
        if row_usable(r) {
            s.found.push(r);
            s.quota -= 1;
        }
    }

    while !below.closed || !above.closed {
        step_side(&mut below, &mut above, seed_y, extended_cap, allow_extension,
                  &hard_wall, row_usable);
        step_side(&mut above, &mut below, seed_y, extended_cap, allow_extension,
                  &hard_wall, row_usable);
    }

    // ⚠️ seed first, then every row found below, then every row found above.
    let mut rows = Vec::with_capacity(below.found.len() + above.found.len() + 1);
    if row_usable(seed_y) {
        rows.push(seed_y);
    }
    rows.extend(below.found);
    rows.extend(above.found);
    rows
}

/// `horizontalWindowBounds` — how far left and right the window reaches, as `(dx_lo, dx_hi)`.
///
/// The base window is `±site_window`. With extension enabled both sides walk outward from
/// `base_x`, and the result is clipped to the furthest **open** position each side reached —
/// **never below the base window** — then capped at `±max_displacement_x`.
///
/// ⛔ **The budget of `2 * site_window` is SHARED between the two sides**, not one each. Budget a
/// side cannot spend is simply left for the other, which is how a cell hemmed in on one side
/// still gets a wide search on the other.
///
/// ⛔ **A blocked position costs NOTHING.** Only an open one spends budget, so a side keeps
/// looking straight past a fixed instance instead of stopping at it. A side stops only at the die
/// edge or after `step_cap = min(4 * site_window, max_displacement_x)` steps.
///
/// ⚠️ **`reach` is the furthest OPEN position, not the furthest step.** A walk that dies in the
/// middle of a macro must not drag the window out over blocked sites it can never use.
#[allow(clippy::too_many_arguments)]
pub fn horizontal_window_bounds(
    base_x: i32,
    site_window: i32,
    max_displacement_x: i32,
    allow_extension: bool,
    off_die: &dyn Fn(i32) -> bool,
    open_at: &dyn Fn(i32) -> bool,
) -> (i32, i32) {
    let (mut dx_lo, mut dx_hi) = (-site_window, site_window);

    if allow_extension {
        let step_cap = (4 * site_window).min(max_displacement_x);
        let mut budget = 2 * site_window;
        let (mut left, mut right) = (0, 0);
        let (mut left_reach, mut right_reach) = (0, 0);
        let (mut left_open, mut right_open) = (true, true);

        while budget > 0 && (left_open || right_open) {
            if left_open {
                if left >= step_cap || off_die(base_x - (left + 1)) {
                    left_open = false;
                } else {
                    left += 1;
                    if open_at(base_x - left) {
                        left_reach = left;
                        budget -= 1;
                    }
                }
            }
            if right_open && budget > 0 {
                if right >= step_cap || off_die(base_x + (right + 1)) {
                    right_open = false;
                } else {
                    right += 1;
                    if open_at(base_x + right) {
                        right_reach = right;
                        budget -= 1;
                    }
                }
            }
        }
        dx_lo = -site_window.max(left_reach);
        dx_hi = site_window.max(right_reach);
    }

    (dx_lo.max(-max_displacement_x), dx_hi.min(max_displacement_x))
}

/// `effectiveSiteWindow` — the horizontal window, scaled by the cell and capped.
///
/// ⚠️ **`max(base, cell.width)`**: a wide cell gets at least its own width of search, because a
/// window narrower than the cell can only ever offer positions that overlap where it already is.
pub fn effective_site_window(base: i32, cell_width: i32, max_disp_x: i32,
                             allow_extension: bool) -> i32 {
    if !allow_extension || base == 0 {
        return base.min(max_disp_x);
    }
    base.max(cell_width).min(max_disp_x)
}

/// `effectiveRowCap` — the vertical distance cap, scaled by the cell's height and capped.
///
/// ⚠️ **`cell.height * base`**, not `max(base, height)`: a 4-row cell searches four times as far
/// vertically, because the rows it can legally start on are that much sparser.
pub fn effective_row_cap(base: i32, cell_height: i32, max_disp_y: i32,
                         allow_extension: bool) -> i32 {
    if !allow_extension {
        return base.min(max_disp_y);
    }
    (cell_height * base).min(max_disp_y)
}

/// One cell's search window: a horizontal reach and the rows to try.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchWindow {
    pub dx_lo: i32,
    pub dx_hi: i32,
    pub rows: Vec<i32>,
}

/// `buildSearchWindow` — compose the two reaches around an anchor.
///
/// ⛔ **Horizontal FIRST, computed once at the anchor row; the vertical walk then probes only
/// within that span.** The order is not cosmetic: `verticalWindowRows` judges a row usable by
/// looking for a hostable column inside `[anchor_x + dx_lo, anchor_x + dx_hi]`, so a horizontal
/// reach computed afterwards — or a wider one — would change which rows qualify.
///
/// ⛔ **It takes the BASE windows and the cell, and derives the effective ones itself** —
/// `effectiveSiteWindow(cell)` for the horizontal walk, `effectiveRowCap(cell)` for the vertical —
/// as upstream's does. When the caller passed them in, the CLI passed the raw base site window:
/// a cell wider than it (21 sites against 20 on `cell_on_block2`) got a walk budget two positions
/// short, a window of −61..20 where upstream's is −63..21, and a different best location 12,984
/// sweep lines in.
pub fn build_search_window(
    anchor_x: i32,
    anchor_y: i32,
    base_site_window: i32,
    row_window: i32,
    cell_width: i32,
    max_disp_x: i32,
    max_disp_y: i32,
    allow_extension: bool,
    off_die: &dyn Fn(i32) -> bool,
    open_at: &dyn Fn(i32) -> bool,
    cell_height: i32,
    grid_h: i32,
    row_has_sites: &dyn Fn(i32) -> bool,
    row_usable_in: &dyn Fn(i32, i32, i32) -> bool,
) -> SearchWindow {
    let site_window = effective_site_window(base_site_window, cell_width, max_disp_x, allow_extension);
    let row_cap = effective_row_cap(row_window, cell_height, max_disp_y, allow_extension);
    let (dx_lo, dx_hi) =
        horizontal_window_bounds(anchor_x, site_window, max_disp_x, allow_extension,
                                 off_die, open_at);
    let (x_lo, x_hi) = (anchor_x + dx_lo, anchor_x + dx_hi);
    let rows = vertical_window_rows(
        anchor_y, cell_height, grid_h, row_window, row_cap,
        (2 * row_cap).min(max_disp_y), allow_extension,
        row_has_sites,
        &|r| row_usable_in(r, x_lo, x_hi),
    );
    SearchWindow { dx_lo, dx_hi, rows }
}

/// How a negotiation run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Zero violations, in the given phase and iteration.
    Converged { phase: u8, iter: i32 },
    /// Violations stalled for 3 identical iterations; diamond recovery ran, then the phase broke.
    StalledIntoRecovery { phase: u8, iter: i32, violations: i32 },
    /// Both phases ran out of iterations. ⚠️ Upstream does NOT error here — the caller reports it
    /// through `numViolations()`.
    Exhausted { violations: i32 },
}

/// `runNegotiation`'s two-phase driver.
///
/// ```text
/// phase 1: kMaxIterNeg  = 400  iterations, iter counted from 0
/// phase 2: kMaxIterNeg2 = 1000 iterations, iter CONTINUES from max_iter_neg
/// ```
///
/// ⛔ **Phase 2 continues the iteration counter (`actual_iter = iter + max_iter_neg`), it does not
/// restart it.** Two things ride on that number and both would be wrong if it reset: the isolation
/// point (`iter >= kIsolationPt` — already-legal cells are skipped) and the DRC penalty, which
/// scales as `drc_penalty * (1 + iter)` and is meant to keep climbing.
///
/// ⚠️ **A stall is three CONSECUTIVE identical violation counts**, and any different count resets
/// the counter. Not "no improvement" — a count that rises then falls is progress, not a stall.
///
/// 🔑 **The stall escape is `diamondRecovery`** — the diamond search legalizer, run over the cells
/// still illegal, then the phase BREAKS. So `diamondDPL`'s search is not an alternative to
/// negotiation; it is a component of it.
///
/// ⛔ **A phase-1 stall BREAKS INTO PHASE 2; it does not end the run.** Upstream's `break` leaves
/// the phase-1 loop and falls through to phase 2, which runs its full `kMaxIterNeg2` iterations
/// on the cells `diamondRecovery` could not seat. Only a phase-2 stall ends it. Returning after
/// the first stall — which this function did until 2026-09-02 — throws away the 1000 iterations
/// that are meant to clean up after recovery.
///
/// ⚠️ **`kIsolationPt` is 1, so the isolation applies from phase-1 iteration 1** — not from
/// phase 2. Upstream's own comments say otherwise ("Phase 1 – all active cells rip-up every
/// iteration (isolation point = 0)" and "Phase 2 – isolation point active"), and the code at
/// `NegotiationLegalizerPass.cpp:314` — `if (iter >= kIsolationPt && isCellLegal(idx))` — is what
/// runs. Transcribed from the code.
pub fn run_negotiation<S>(
    max_iter_neg: i32,
    max_iter_neg2: i32,
    state: &mut S,
    mut iterate: impl FnMut(&mut S, i32) -> i32,
    mut diamond_recovery: impl FnMut(&mut S),
) -> Outcome {
    let mut log = Vec::new();
    run_negotiation_logged(
        max_iter_neg, max_iter_neg2, state,
        |s, i| IterStats { violations: iterate(s, i), ..Default::default() },
        |s| { diamond_recovery(s); (0, 0) },
        true, &mut log,
    ).0
}

/// One `negotiationIter`'s counts: the violations it returns, and the illegal cells, illegal
/// sites and moves it records for the iteration table and `totalMoves`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IterStats {
    pub violations: i32,
    pub illegal_cells: i32,
    pub illegal_sites: i32,
    pub moves: i32,
}

/// What [`run_negotiation_logged`] counted: `phase1Iterations`, `phase2Iterations`, `totalMoves`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunCounts {
    pub phase1_iterations: i32,
    pub phase2_iterations: i32,
    pub total_moves: i64,
}

/// `shouldPrintIteration`: the first ten iterations, then every tenth.
pub fn should_print_iteration(quiet: bool, iter: i32) -> bool {
    !quiet && (iter < 10 || iter % 10 == 0)
}

/// [`run_negotiation`] with `runNegotiation`'s lines: the iteration table (header, a row per
/// printed iteration, the last row when it was skipped), each phase's convergence, the phase-2
/// banner, DPL-700 on a stall in either phase, DPL-703 when phase 2 runs out of iterations
/// without a stall, and `diamondRecovery`'s count after each.
///
/// `diamond_recovery` returns `(illegal, recovered)`: the illegal active cells it was handed —
/// counted BEFORE any is moved, as upstream collects them before calling it — and how many it
/// seated.
///
/// ⚠️ Phase 2 numbers its rows from `max_iter_neg` (`actual_iter`) but its convergence line with
/// the phase-local `iter`, as upstream does. ⛔ The stall warnings and the recovery count are NOT
/// quiet-gated upstream; everything else is.
pub fn run_negotiation_logged<S>(
    max_iter_neg: i32,
    max_iter_neg2: i32,
    state: &mut S,
    mut iterate: impl FnMut(&mut S, i32) -> IterStats,
    mut diamond_recovery: impl FnMut(&mut S) -> (usize, usize),
    quiet: bool,
    log: &mut Vec<LogLine>,
) -> (Outcome, RunCounts) {
    let mut counts = RunCounts::default();
    let mut stalled_phase_1 = None;
    let mut final_violations = -1;
    // `last_iter_` / `last_printed_iter_` and the row they print.
    let mut last: Option<(i32, IterStats)> = None;
    let mut last_printed = -1;
    let row = |iter: i32, s: &IterStats| {
        LogLine::report(format!("{:>9} | {:>10} | {:>9} | {:>9}", iter, s.violations, s.illegal_cells, s.illegal_sites))
    };
    let print_last_if_needed = |log: &mut Vec<LogLine>, last: &Option<(i32, IterStats)>, last_printed: &mut i32| {
        if let Some((iter, s)) = last {
            if !quiet && *iter != *last_printed {
                log.push(row(*iter, s));
                *last_printed = *iter;
            }
        }
    };
    if !quiet {
        log.push(LogLine::report("          |      Total |  Illegal |  Illegal".into()));
        log.push(LogLine::report("Iteration | Violations |    Cells |    Sites".into()));
        log.push(LogLine::report("---------------------------------------------".into()));
    }
    for (phase, (start, count)) in [(0, max_iter_neg), (max_iter_neg, max_iter_neg2)]
        .into_iter()
        .enumerate()
    {
        if phase == 1 && !quiet {
            log.push(LogLine::report(format!(
                "Negotiation phase 2: isolation point active, {max_iter_neg2} iterations.")));
        }
        let mut prev = -1;
        let mut stall = 0;
        let mut last_violations = -1;
        for i in 0..count {
            let actual = start + i;
            let s = iterate(state, actual);
            let violations = s.violations;
            counts.total_moves += s.moves as i64;
            if phase == 0 { counts.phase1_iterations = i + 1 } else { counts.phase2_iterations = i + 1 }
            last = Some((actual, s));
            if should_print_iteration(quiet, actual) {
                log.push(row(actual, &s));
                last_printed = actual;
            }
            last_violations = violations;
            if violations == 0 {
                print_last_if_needed(log, &last, &mut last_printed);
                if !quiet {
                    log.push(LogLine::report(format!("Negotiation phase {} converged at iteration {i}.", phase + 1)));
                }
                return (Outcome::Converged { phase: phase as u8 + 1, iter: i }, counts);
            }
            if violations == prev {
                stall += 1;
                if stall == 3 {
                    print_last_if_needed(log, &last, &mut last_printed);
                    // The warning names the illegal count, which the recovery collects; it is
                    // printed before the recovery's own line.
                    let (illegal, recovered) = diamond_recovery(state);
                    // One message for both phases, DPL-700 with the phase number (OpenROAD #12314;
                    // before, phase 1 had its own two-line text and phase 2 used DPL-702).
                    let text = format!("Negotiation phase {}: violations stuck at {violations} for 3 consecutive iterations. Using diamond search for {illegal} remaining illegal cells.", phase + 1);
                    log.push(LogLine { level: "WARNING", code: 700, text, quiet: false });
                    log.push(LogLine { level: "", code: 0, text: format!("diamond recovery: recovered {recovered}/{illegal} stuck cells."), quiet: false });
                    // ⛔ BREAK, not return. Phase 1 falls through into phase 2; only a phase-2
                    // stall ends the run.
                    if phase == 1 {
                        return (Outcome::StalledIntoRecovery { phase: 2, iter: i, violations }, counts);
                    }
                    stalled_phase_1 = Some((i, violations));
                    break;
                }
            } else {
                stall = 0;
            }
            prev = violations;
        }
        if phase == 0 {
            print_last_if_needed(log, &last, &mut last_printed);
        }
        final_violations = last_violations;
    }
    print_last_if_needed(log, &last, &mut last_printed);
    // Phase 2 ended on its iteration limit, not a stall: one more diamond recovery over the cells
    // still illegal, announced by DPL-703 (OpenROAD #12314; before, the run just ended).
    let (illegal, recovered) = diamond_recovery(state);
    log.push(LogLine { level: "WARNING", code: 703, text: format!("Negotiation phase 2: iteration limit {max_iter_neg2} reached. Using diamond search for {illegal} remaining illegal cells."), quiet: false });
    log.push(LogLine { level: "", code: 0, text: format!("diamond recovery: recovered {recovered}/{illegal} stuck cells."), quiet: false });
    let outcome = match stalled_phase_1 {
        // Phase 1 stalled, recovery ran, and phase 2 then used up its iterations without
        // converging. Both facts are reported — the stall is why, the exhaustion is what.
        Some((iter, violations)) => Outcome::StalledIntoRecovery { phase: 1, iter, violations },
        None => Outcome::Exhausted { violations: final_violations },
    };
    (outcome, counts)
}

/// A candidate location and the rank that breaks cost ties.
///
/// ⛔ **`ScanRank = (window, row_pos, dx)`, compared lexicographically**, and the FIRST element is
/// the window index: **0 = the init window, 1 = the current-position window**. So on an exact cost
/// tie a candidate found around the cell's original position beats one found around where it
/// currently sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ScanRank {
    pub window: u8,
    pub row_pos: usize,
    pub dx: i32,
}

/// One candidate the search offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candidate {
    pub x: i32,
    pub y: i32,
    pub rank: ScanRank,
}

/// `findBestLocation`'s enumeration — candidates in the order upstream visits them.
///
/// **Pass 1 — wavefronts of increasing displacement around the INIT position.**
/// `d` runs 0..=`max_dy + max(-dx_lo, dx_hi)`; each row spends `|ty - init_y|` of the budget and
/// the remainder `rem` is the horizontal reach. ⚠️ At `rem == 0` only the LEFT branch fires (the
/// right needs `rem > 0`), so the centre column is offered **once**, not twice.
///
/// ⛔ **`prune(d)` breaks the whole loop, it does not skip.** `targetCostFromDisp` is monotone in
/// `d`, so once a wavefront's floor exceeds the incumbent no later wavefront can win — that is the
/// entire reason the search is cheap in an uncontended region.
///
/// **Pass 2 — a FULL scan around the CURRENT position, only when the cell has been displaced.**
/// ⚠️ Not wavefronts: upstream's comment is explicit that `targetCost` is anchored at init, so
/// ordering around the current position "gives no usable bound here". Every candidate is offered
/// and the per-candidate prune does the work.
pub fn enumerate_candidates(
    row_y: &[i32], site_width: i32,
    init_x: i32, init_y: i32, cur_x: i32, cur_y: i32,
    init_rows: &[i32], init_dx_lo: i32, init_dx_hi: i32,
    curr_rows: &[i32], curr_dx_lo: i32, curr_dx_hi: i32,
    prune: &dyn Fn(i64) -> bool,
    out: &mut Vec<Candidate>,
) {
    // ⛔ **The wavefront is measured in SITE WIDTHS on both axes**, not in rows plus sites.
    // Upstream `c53381e83f` caches exactly this vector per call, for the reason it gives at the
    // site: `findBestLocation` prices every position in every active cell's window on every
    // iteration, so the conversion is hoisted out of the inner loop rather than redone per
    // candidate. ⟹ Re-pricing the wavefront REORDERS it, which moves tie-breaking as well as cost.
    let row_disp: Vec<i64> = init_rows
        .iter()
        .map(|&ty| row_disp_in_sites(row_y, site_width, init_y, ty))
        .collect();
    let max_row_disp = row_disp.iter().copied().max().unwrap_or(0);
    // `dx_lo <= 0 <= dx_hi` always holds — see `horizontal_window_bounds`.
    let max_horiz_disp = (-init_dx_lo).max(init_dx_hi) as i64;
    let max_d = max_row_disp + max_horiz_disp;

    'waves: for d in 0..=max_d {
        if prune(d) {
            break 'waves; // ⛔ break, not continue — the floor only rises
        }
        for (row_pos, &ty) in init_rows.iter().enumerate() {
            // Landing on the wavefront means spending what is left of its budget horizontally,
            // so the candidates sit exactly `horiz_disp` either side.
            let horiz_disp = d - row_disp[row_pos];
            // ⚠️ **The upper bound is upstream's and we did not have it.** Without it a row whose
            // vertical cost is cheap keeps generating candidates past the window's own dx limit,
            // which the `dx_lo`/`dx_hi` tests below then reject one at a time — same answer, but
            // only because those tests exist. Upstream rejects the whole wavefront row up front.
            if horiz_disp < 0 || horiz_disp > max_horiz_disp {
                continue;
            }
            let rem = horiz_disp as i32;
            if -rem >= init_dx_lo {
                out.push(Candidate { x: init_x - rem, y: ty,
                                     rank: ScanRank { window: 0, row_pos, dx: -rem } });
            }
            // `horiz_disp == 0` would retry the column the call above just took.
            if rem > 0 && rem <= init_dx_hi {
                out.push(Candidate { x: init_x + rem, y: ty,
                                     rank: ScanRank { window: 0, row_pos, dx: rem } });
            }
        }
    }

    // Only when displaced — an undisplaced cell's two windows are the same one.
    if cur_x == init_x && cur_y == init_y {
        return;
    }
    for (row_pos, &ty) in curr_rows.iter().enumerate() {
        for dx in curr_dx_lo..=curr_dx_hi {
            out.push(Candidate { x: cur_x + dx, y: ty,
                                 rank: ScanRank { window: 1, row_pos, dx } });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(log: &[LogLine]) -> Vec<String> {
        log.iter().map(|l| if l.code == 0 { l.text.clone() } else { format!("[{} DPL-{:04}] {}", l.level, l.code, l.text) }).collect()
    }

    /// Rules (runNegotiation): rows for iterations < 10 and every tenth, the last iteration's row
    /// when it was skipped, phase 2 numbered from `max_iter_neg` with a phase-LOCAL convergence
    /// index; moves summed across both phases.
    #[test]
    fn negotiation_table_rows_and_phase_two() {
        let mut log = Vec::new();
        let script = |_: &mut (), it: i32| IterStats { violations: if it < 12 { 50 - it } else { 0 }, illegal_cells: 2, illegal_sites: 3, moves: 1 };
        let (out, counts) = run_negotiation_logged(11, 5, &mut (), script, |_| unreachable!(), false, &mut log);
        assert_eq!(out, Outcome::Converged { phase: 2, iter: 1 });
        assert_eq!((counts.phase1_iterations, counts.phase2_iterations, counts.total_moves), (11, 2, 13));
        let t = texts(&log);
        assert_eq!(t[..3], ["          |      Total |  Illegal |  Illegal",
                            "Iteration | Violations |    Cells |    Sites",
                            "---------------------------------------------"]);
        assert_eq!(t[3], "        0 |         50 |         2 |         3");
        assert_eq!(t[12], "        9 |         41 |         2 |         3");
        assert_eq!(t[13], "       10 |         40 |         2 |         3");
        // Phase 2's first iteration (11) is neither < 10 nor a tenth: no row. The converging
        // iteration (12) gets one only through print_last_if_needed.
        assert_eq!(t[14], "Negotiation phase 2: isolation point active, 5 iterations.");
        assert_eq!(t[15], "       12 |          0 |         2 |         3");
        assert_eq!(t[16], "Negotiation phase 2 converged at iteration 1.");
        assert_eq!(t.len(), 17);
        // Quiet: no table, no banner.
        let mut q = Vec::new();
        run_negotiation_logged(11, 5, &mut (), script, |_| unreachable!(), true, &mut q);
        assert!(q.is_empty());
    }

    /// Rule: a 3-iteration stall prints the last row, DPL-700 with the illegal count the recovery
    /// was handed, then the recovery line — and both of THOSE also print under quiet.
    #[test]
    fn negotiation_stall_lines_not_quiet_gated() {
        for quiet in [false, true] {
            let mut log = Vec::new();
            run_negotiation_logged(20, 0, &mut (), |_, it| IterStats { violations: if it < 1 { 9 } else { 7 }, ..Default::default() },
                                   |_| (4, 3), quiet, &mut log);
            let t = texts(&log);
            let w = t.iter().position(|l| l.starts_with("[WARNING DPL-0700]")).unwrap();
            assert_eq!(t[w], "[WARNING DPL-0700] Negotiation phase 1: violations stuck at 7 for 3 consecutive iterations. Using diamond search for 4 remaining illegal cells.");
            assert_eq!(t[w + 1], "diamond recovery: recovered 3/4 stuck cells.");
            // Phase 2 (0 iterations here) then ends on its limit: DPL-703 and one more recovery
            // (OpenROAD #12314), also not quiet-gated.
            assert!(t[t.len() - 2].starts_with("[WARNING DPL-0703]"), "{t:?}");
            if quiet { assert_eq!(t.len(), 4) } else { assert_eq!(t[w - 1], "        4 |          7 |         0 |         0") }
        }
    }

    /// Upstream rule (`runNegotiation`, OpenROAD #12314): a phase-2 stall is DPL-700 too, with
    /// the same one-line text as phase 1 and the phase number; DPL-702 is gone.
    #[test]
    fn a_phase_two_stall_is_dpl_700() {
        let mut log = Vec::new();
        run_negotiation_logged(0, 20, &mut (), |_, _| IterStats { violations: 5, ..Default::default() }, |_| (2, 0), true, &mut log);
        let t = texts(&log);
        assert_eq!(t, vec![
            "[WARNING DPL-0700] Negotiation phase 2: violations stuck at 5 for 3 consecutive iterations. Using diamond search for 2 remaining illegal cells.".to_string(),
            "diamond recovery: recovered 0/2 stuck cells.".to_string(),
        ]);
    }

    /// Upstream rule (`runNegotiation`, OpenROAD #12314): phase 2 ending on its iteration limit
    /// (no stall) runs one more diamond recovery, announced by DPL-703 with the limit and the
    /// illegal count; a phase-2 stall does not add it.
    #[test]
    fn the_phase_two_iteration_limit_runs_a_recovery() {
        let mut log = Vec::new();
        let mut calls = 0;
        let mut n = 0;
        run_negotiation_logged(2, 3, &mut calls, |_, _| { n += 1; IterStats { violations: 10 + n, ..Default::default() } },
                               |c| { *c += 1; (3, 1) }, true, &mut log);
        assert_eq!(calls, 1, "one recovery, at the limit");
        assert_eq!(texts(&log), vec![
            "[WARNING DPL-0703] Negotiation phase 2: iteration limit 3 reached. Using diamond search for 3 remaining illegal cells.".to_string(),
            "diamond recovery: recovered 1/3 stuck cells.".to_string(),
        ]);
        let mut calls = 0;
        run_negotiation_logged(0, 9, &mut calls, |_, _| IterStats { violations: 4, ..Default::default() }, |c| { *c += 1; (1, 0) }, true, &mut Vec::new());
        assert_eq!(calls, 1, "a phase-2 stall recovers once and ends; no limit recovery after it");
    }

    /// Upstream rule (`detailedPlacement`, OpenROAD #12314): after DPL-701 the first ten illegal
    /// cells are listed as `name (master) at dbu (x, y)`, then how many more there are.
    #[test]
    fn non_convergence_lists_ten_illegal_cells() {
        let cells: Vec<(String, String, i32, i32)> = (0..12).map(|i| (format!("c{i}"), "INV_X1".to_string(), 28000 + i, 28000)).collect();
        let t = texts(&non_convergence_lines(&cells));
        assert_eq!(t.len(), 12);
        assert_eq!(t[0], "[WARNING DPL-0701] NegotiationLegalizer did not fully converge. Violations remain: 12");
        assert_eq!(t[1], "  c0 (INV_X1) at dbu (28000, 28000)");
        assert_eq!(t[10], "  c9 (INV_X1) at dbu (28009, 28000)");
        assert_eq!(t[11], "  ... and 2 more (see -report_file_name).");
        assert_eq!(texts(&non_convergence_lines(&cells[..3])).len(), 4, "no tail line at ten or fewer");
        assert_eq!(recovered_after_recheck(2, 0), 2);
    }

    /// Rows exactly ONE SITE tall, so `row_disp_in_sites` returns the raw row delta.
    ///
    /// 🔑 **Chosen so tests written before displacement was measured in site widths keep their
    /// meaning.** Under the old rule a row step and a site step cost the same; with a one-site row
    /// they still do, so these tests go on asking the question they were written to ask. A test
    /// that needs a REAL row height states its own table — see the hybrid cases.
    const TEST_SITE_WIDTH: i32 = 1;
    const TEST_ROW_Y: &[i32] = &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];

    fn k(overuse: i32, height: i32, width: i32, idx: usize) -> SortKey {
        SortKey { overuse, height, width, idx }
    }

    /// ⛔ **The DIAMOND finds a diagonal that four straight scans cannot see.**
    ///
    /// This is the case that distinguishes `initialSnap` (upstream `69c819fa16`) from the
    /// `moveHopeless`-shaped four-direction scan it replaced: the only valid sites are one row up
    /// and one column over. Every axis is blocked for the whole grid, so all four scans return
    /// nothing and the old implementation answered `None` — leaving the cell on an invalid site
    /// for negotiation to sort out.
    ///
    /// ⚠️ **Confirmed to FAIL against the four-scan version**, which is the only reason it is
    /// worth having: a snap test that both algorithms pass proves nothing about the change.
    #[test]
    fn the_diamond_finds_a_diagonal_no_straight_scan_would() {
        // Rows 380 dbu apart, so one row up costs the same as one site across.
        let row_y = [0, 380, 760];
        // Valid ONLY at (init_x - 1, init_y + 1) and (init_x + 1, init_y + 1): both diagonals,
        // nothing on init_y at all and nothing directly above.
        let valid = |x: i32, y: i32| -> bool { y == 1 && (x == 4 || x == 6) };
        assert_eq!(
            snap_to_valid_site(5, 0, 1, 1, 31, 3, 380, &row_y, &valid),
            Some((4, 1)),
            "the diagonal one row up and one site LEFT — left wins the tie against x = 6",
        );
    }

    /// 🔑 The budget doubles from ONE SITE WIDTH, so a site far outside the first budget is still
    /// reached — the search widens geometrically rather than giving up.
    #[test]
    fn the_budget_doubles_until_a_distant_site_is_reached() {
        let row_y = [0, 380];
        // Nothing valid until 40 sites away — well past the initial one-site budget.
        let valid = |x: i32, y: i32| -> bool { y == 0 && x == 45 };
        assert_eq!(
            snap_to_valid_site(5, 0, 1, 1, 100, 2, 380, &row_y, &valid),
            Some((45, 0)),
            "40 sites out, found by doubling the budget rather than by one linear walk",
        );
    }

    /// Upstream rule (`initialSnap`'s `oneSiteGap`, 64719bdf80 at the pin): with one-site gaps
    /// disallowed, a position whose left or right neighbour square is free but the next one is a
    /// fixed cell or off the grid is not placeable, on any of the cell's rows; a cell flush
    /// against a fixed cell, or two free squares, is fine; allowed gaps never test.
    #[test]
    fn the_snap_leaves_no_one_site_gap_to_a_fixed_cell() {
        // a 10-square row, a fixed cell on square 6
        let occ = |x: i32, y: i32| !(0..10).contains(&x) || y != 0 || x == 6;
        assert!(one_site_gap_to_fixed(true, 3, 0, 2, 1, &occ), "square 5 free, 6 fixed: a gap on the right");
        assert!(!one_site_gap_to_fixed(true, 4, 0, 2, 1, &occ), "flush against the fixed cell");
        assert!(!one_site_gap_to_fixed(true, 2, 0, 2, 1, &occ), "two free squares to it");
        assert!(one_site_gap_to_fixed(true, 8, 0, 1, 1, &occ), "square 7 free, 6 fixed: a gap on the left");
        assert!(one_site_gap_to_fixed(true, 1, 0, 2, 1, &occ), "square 0 free, then off the grid: a wall");
        assert!(!one_site_gap_to_fixed(false, 3, 0, 2, 1, &occ), "gaps allowed (a one-site master exists)");
        // a two-row cell: the gap on its upper row alone counts
        let occ2 = |x: i32, y: i32| !(0..10).contains(&x) || y > 1 || (y == 1 && x == 6);
        assert!(one_site_gap_to_fixed(true, 3, 0, 2, 2, &occ2));
        assert!(!one_site_gap_to_fixed(true, 3, 0, 2, 1, &occ2), "a one-row cell does not see row 1");
    }

    #[test]
    fn the_snap_takes_the_nearest_valid_site_in_dbu() {
        // ⛔ Row 0 is a fragmented row: sites 0..=13 and 17.. are valid, 14/15/16 are the gap,
        // and a 4-site cell rounds to x = 15.
        //
        // ⚠️ Measured against upstream on `fragmented_row02`: it logs "rounds to an invalid
        // initial position ... will search for the nearest valid site" and lands at dbu 34460,
        // which is site 17 — the RIGHT scan, two sites out, beating a left scan five sites out.
        let row_y = [0, 2800];
        let valid = |x: i32, y: i32| -> bool {
            if x < 0 || y < 0 || x + 4 > 31 || y >= 2 {
                return false;
            }
            if y == 1 {
                return true; // the unfragmented row above
            }
            (0..4).all(|dx| { let s = x + dx; s <= 13 || s >= 17 })
        };
        assert_eq!(
            snap_to_valid_site(15, 0, 4, 1, 31, 2, 380, &row_y, &valid),
            Some((17, 0)),
            "right is 2 sites = 760 dbu; left is 5 sites = 1900; above is a whole row = 2800",
        );
        // 🔑 A position that is already valid is not snapped at all — upstream never enters the
        // search, and entering it would move cells that had no reason to move.
        assert_eq!(snap_to_valid_site(0, 0, 4, 1, 31, 2, 380, &row_y, &valid), None);
    }

    #[test]
    fn the_snap_measures_rows_in_dbu_not_in_row_counts() {
        // ⛔ Rows may differ in height, so ONE row up can be further than several sites across.
        // Comparing row counts against site counts picks a different winner on hybrid designs.
        // Here the row above is 9000 dbu away while a site is 380, so the horizontal scan wins
        // even at eight sites out; make the rows short and the vertical scan takes it.
        let valid = |x: i32, y: i32| -> bool { y == 1 || (y == 0 && x >= 8) };
        let tall = [0, 9000];
        assert_eq!(snap_to_valid_site(0, 0, 1, 1, 31, 2, 380, &tall, &valid), Some((8, 0)),
                   "8 sites = 3040 dbu beats one 9000-dbu row");
        let short = [0, 100];
        assert_eq!(snap_to_valid_site(0, 0, 1, 1, 31, 2, 380, &short, &valid), Some((0, 1)),
                   "the same row, 100 dbu up, now wins");
    }

    #[test]
    fn an_exact_tie_keeps_the_earlier_direction() {
        // ⚠️ The comparison is strict `<`, so left beats right at equal distance. A `<=` would
        // silently prefer the LAST direction scanned and nothing in the corpus would say so.
        let valid = |x: i32, y: i32| -> bool { y == 0 && (x == 3 || x == 7) };
        assert_eq!(snap_to_valid_site(5, 0, 1, 1, 31, 1, 380, &[0], &valid), Some((3, 0)));
    }

    #[test]
    fn the_filter_matches_the_strings_odb_actually_returns() {
        // ⛔ **`dbMasterType::getString` is the LEF spelling, with SPACES.** The C++ `switch`
        // reads `CORE_WELLTAP`; the binding hands us `"CORE WELLTAP"`. A matcher written from the
        // enum compiles, reads as a faithful transcription, and matches nothing.
        //
        // ⚠️ Measured on `gcd`: 255 `CORE WELLTAP` tap cells fell out of the model entirely —
        // no cell, no blockade, no capacity — and fixing the spelling took aes from 319
        // differing components to 53, gcd from 52 to 15 and ibex from 681 to 53.
        assert!(is_core_auto_placeable("CORE WELLTAP"), "the spelling odb actually returns");
        assert!(is_core_auto_placeable("CORE_WELLTAP"), "and the enum's, which costs nothing");
        assert_eq!(crate::drc::classify("CORE WELLTAP"), crate::drc::Class::Wt);
        assert_eq!(crate::drc::classify("BLOCK BLACKBOX"), crate::drc::Class::Bl);
        assert_eq!(crate::drc::classify("CORE SPACER"), crate::drc::Class::Sp);
        assert!(is_std_cell("CORE WELLTAP") && !is_std_cell("BLOCK SOFT"));

        // 🔑 The LEF58 endcaps LOSE their prefix on the way out: `ENDCAP_LEF58_TOPEDGE` arrives
        // as `"ENDCAP TOPEDGE"`, so any test for `LEF58` in the name is dead code.
        assert!(is_core_auto_placeable("ENDCAP TOPEDGE"));
        assert!(is_core_auto_placeable("ENDCAP LEFTBOTTOMCORNER"));

        // ⛔ **The trap this test exists for**: two near-anagrams with OPPOSITE answers. A corner
        // endcap is ignored by the placer; a LEF58 left-top EDGE is placed. So the rule cannot be
        // a substring test — the four corners are matched exactly, the rest fall through.
        assert!(!is_core_auto_placeable("ENDCAP TOPLEFT"), "a corner endcap is ignored");
        assert!(is_core_auto_placeable("ENDCAP LEFTTOPEDGE"), "a LEF58 edge is not");
        for t in ["COVER BUMP", "PAD INPUT", "PAD AREAIO", "RING"] {
            assert!(!is_core_auto_placeable(t), "{t} is outside the model");
        }
    }

    #[test]
    fn the_model_filter_is_the_master_class_and_never_the_fixed_flag() {
        // ⛔ `dbMaster::isCoreAutoPlaceable`, arm for arm. BLOCK is PLACEABLE — a macro is
        // excluded by being FIXED, never by its class — and this is the trap the corpus punishes:
        // `macro_placed_not_fixed` leaves its macro at PLACED and upstream sweeps it.
        for t in ["CORE", "CORE_FEEDTHRU", "CORE_TIEHIGH", "CORE_TIELOW", "CORE_SPACER",
                  "CORE_WELLTAP", "CORE_ANTENNACELL", "BLOCK", "BLOCK_BLACKBOX", "BLOCK_SOFT",
                  "ENDCAP", "ENDCAP_PRE", "ENDCAP_POST", "ENDCAP_LEF58_TOPEDGE",
                  "ENDCAP_LEF58_LEFTBOTTOMCORNER"] {
            assert!(is_core_auto_placeable(t), "{t} is placeable upstream");
        }
        // 🔑 The four CORNER endcaps are the exception among endcaps; covers, rings and pads are
        // "completely ignored by the placer".
        for t in ["ENDCAP_TOPLEFT", "ENDCAP_TOPRIGHT", "ENDCAP_BOTTOMLEFT", "ENDCAP_BOTTOMRIGHT",
                  "COVER", "COVER_BUMP", "RING", "PAD", "PAD_AREAIO", "PAD_INPUT", "PAD_OUTPUT",
                  "PAD_INOUT", "PAD_POWER", "PAD_SPACER", "SOMETHING_NEW"] {
            assert!(!is_core_auto_placeable(t), "{t} is not placeable upstream");
        }
    }

    #[test]
    fn the_write_back_covers_std_cells_and_endcaps_only() {
        // ⛔ `Node::isStdCell` is `isCore() || isEndCap()`, and `updateDbInstLocations` gates on
        // it. A macro is SWEPT and then its answer is discarded — being in the model and being
        // written back are two different questions.
        for t in ["CORE", "CORE_WELLTAP", "CORE_SPACER", "ENDCAP", "ENDCAP_LEF58_TOPEDGE"] {
            assert!(is_std_cell(t), "{t} is written back");
        }
        for t in ["BLOCK", "BLOCK_BLACKBOX", "BLOCK_SOFT", "PAD", "COVER", "RING"] {
            assert!(!is_std_cell(t), "{t} is not, however it was negotiated");
        }
    }

    #[test]
    fn a_discarded_cell_still_counts_its_displacement() {
        // Upstream rule: commitNegotiationPosToDpl skips only NegCell.fixed, so a swept cell the
        // write-back skips still moves its node; findDisplacementStats measures node vs db.
        assert!(node_takes_discarded_position(negotiation_fixed("PLACED", false)));
        assert!(!node_takes_discarded_position(negotiation_fixed("FIRM", false)));
    }

    #[test]
    fn a_placed_block_is_fixed_in_negotiation() {
        // Upstream rule (initFromDb, f11b4276 pin, #12071): `cell.fixed = status.isFixed() ||
        // node->isFixed()`, and dbToOpendp forces a placed BLOCK node fixed (DPL-404). So
        // `macro_placed_not_fixed`'s macro is a blockage, no longer swept and discarded.
        assert!(negotiation_fixed("PLACED", true));
        assert!(!node_takes_discarded_position(negotiation_fixed("PLACED", true)));
        assert!(!negotiation_fixed("PLACED", false));
        assert!(negotiation_fixed("FIRM", false));
    }

    #[test]
    fn a_rotated_fixed_footprint_swaps_width_and_height() {
        // Upstream rule (Opendp::getBbox's swapWidthHeight, used for fixed cells since #11856):
        // the four 90-degree orientations swap; the other four do not.
        for o in ["R90", "R270", "MXR90", "MYR90"] {
            assert!(swaps_width_height(o), "{o}");
        }
        for o in ["R0", "R180", "MX", "MY"] {
            assert!(!swaps_width_height(o), "{o}");
        }
    }

    #[test]
    fn only_three_statuses_are_fixed() {
        // ⛔ `dbPlacementStatus::isFixed`. COVER is the one that is easy to miss. (A PLACED
        // macro is fixed in negotiation through its node — `negotiation_fixed` — not its status.)
        for s in ["LOCKED", "FIRM", "COVER"] {
            assert!(status_is_fixed(s), "{s} is fixed");
        }
        for s in ["NONE", "UNPLACED", "SUGGESTED", "PLACED", ""] {
            assert!(!status_is_fixed(s), "{s} is movable");
        }
        // ⚠️ And NONE is out of the model entirely, however placeable its master is.
        assert!(!enters_model("NONE", true));
        assert!(enters_model("PLACED", true));
        assert!(!enters_model("PLACED", false));
    }

    #[test]
    fn the_master_symmetry_gate_matches_the_switch_in_the_source() {
        // ⛔ Upstream's `Opendp::checkMasterSym`, arm for arm. R0 is unconditional; MX/MY each
        // need their own bit; R180 and the two mirrored-rotations are CONJUNCTIONS.
        let none = (false, false, false);
        let (x, y, r) = ((true, false, false), (false, true, false), (false, false, true));
        let all = (true, true, true);
        let ck = |s: (bool, bool, bool), o: &str| check_master_sym(s.0, s.1, s.2, o);

        assert!(ck(none, "R0"), "R0 needs no symmetry at all");
        assert!(ck(x, "MX") && !ck(y, "MX"));
        assert!(ck(y, "MY") && !ck(x, "MY"));
        // ⛔ AND, not OR — the trap this test exists for.
        assert!(!ck(x, "R180") && !ck(y, "R180"), "one axis is not enough for R180");
        assert!(ck((true, true, false), "R180"));
        assert!(ck(r, "R90") && ck(r, "R270") && !ck(all_but_r90(), "R90"));
        assert!(!ck(r, "MXR90"), "ROT90 alone is not enough");
        assert!(ck(all, "MXR90") && ck(all, "MYR90"));
        // ⚠️ Unknown orientations are REFUSED, not waved through: upstream's `default:` arm.
        assert!(!ck(all, "FS"), "a DEF-style name is not a dbOrientType and must not pass");
        assert!(!ck(all, ""));
    }

    fn all_but_r90() -> (bool, bool, bool) {
        (true, true, false)
    }

    #[test]
    fn a_fixed_site_is_used_but_not_overused() {
        // ⛔ The distinction the whole cost function rests on: an ordinary site serves ONE cell.
        let px = |usage| NegPixel { usage, capacity: 1, ..Default::default() };
        assert_eq!(px(0).overuse(), 0);
        assert_eq!(px(1).overuse(), 0);
        assert_eq!(px(2).overuse(), 1);
        assert_eq!(px(5).overuse(), 4);
    }

    #[test]
    fn a_capacity_zero_square_is_overused_by_whatever_sits_on_it() {
        // ⛔ `max(usage - CAPACITY, 0)`, not `max(usage - 1, 0)`. A fixed cell's footprint is
        // `capacity = 0, usage = 1`, so it reads as overused by one on its own, and a movable
        // cell landing there reads TWO — one more than the same overlap on an ordinary site.
        //
        // ⚠️ That extra one is a SORT KEY, and it reorders the sweep: measured on `gcd`, whose
        // 255 fixed components put `_388_` seventh upstream and ninth here.
        let blocked = |usage| NegPixel { usage, capacity: 0, ..Default::default() };
        assert_eq!(blocked(0).overuse(), 0, "an empty blockage is not overused");
        assert_eq!(blocked(1).overuse(), 1, "a fixed cell overuses its own square");
        assert_eq!(blocked(2).overuse(), 2, "and a movable cell on top makes it two, not one");
        // 🔑 The two definitions agree everywhere capacity is 1, which is why an ordinary design
        // cannot tell them apart.
        for u in 0..6 {
            assert_eq!(NegPixel { usage: u, capacity: 1, ..Default::default() }.overuse(),
                       (u - 1).max(0));
        }
    }

    #[test]
    fn the_most_overused_cell_is_negotiated_first() {
        let mut v = [k(0, 1, 1, 0), k(7, 1, 1, 1), k(3, 1, 1, 2)];
        sort_by_negotiation_order(&mut v);
        assert_eq!(v.iter().map(|s| s.idx).collect::<Vec<_>>(), [1, 2, 0]);
    }

    #[test]
    fn equal_overuse_breaks_on_height_then_width_smallest_first() {
        // ⛔ **Only `overuse` is descending.** Height and width are ASCENDING — the smallest
        // cells are negotiated first. This test asserted the opposite until 2026-09-02.
        let mut v = [k(2, 1, 9, 0), k(2, 3, 1, 1), k(2, 1, 2, 2)];
        sort_by_negotiation_order(&mut v);
        // Shortest first; among the two height-1 keys, the narrower one.
        assert_eq!(v.iter().map(|s| s.idx).collect::<Vec<_>>(), [2, 0, 1]);
    }

    #[test]
    fn overuse_still_outranks_a_smaller_cell() {
        // ⚠️ The keys are not independent: a tiny cell with no overuse must NOT jump ahead of a
        // big one that is overlapping. Reversing height without keeping overuse first would do
        // exactly that.
        let mut v = [k(0, 1, 1, 0), k(5, 9, 9, 1)];
        sort_by_negotiation_order(&mut v);
        assert_eq!(v.iter().map(|s| s.idx).collect::<Vec<_>>(), [1, 0]);
    }

    #[test]
    fn the_index_is_the_determinism_tie_break() {
        // ⛔ Without it these are indistinguishable and the sweep order is whatever the sort does.
        let mut v = [k(1, 1, 1, 9), k(1, 1, 1, 2), k(1, 1, 1, 5)];
        sort_by_negotiation_order(&mut v);
        assert_eq!(v.iter().map(|s| s.idx).collect::<Vec<_>>(), [2, 5, 9]);
    }

    #[test]
    fn displacement_cost_is_monotone_and_steepens_past_the_threshold() {
        // 🔑 The wavefront prune is only sound because this never decreases.
        let c = |d| target_cost_from_disp(d, 2.0, 10);
        let vals: Vec<f64> = (0..20).map(c).collect();
        assert!(vals.windows(2).all(|w| w[0] <= w[1]), "not monotone: {vals:?}");
        assert_eq!(c(10), 10.0, "at the threshold it is still purely linear");
        assert_eq!(c(11), 11.0 + 2.0, "past it, the multiplier applies to the excess only");
    }

    #[test]
    fn displacement_is_measured_from_the_init_position() {
        // ⛔ Not from where the cell currently sits — that would let it drift across iterations.
        assert_eq!(target_cost(TEST_ROW_Y, TEST_SITE_WIDTH, 5, 0, 5, 0, 1.0, 100), 0.0, "at its init position, no cost");
        assert_eq!(target_cost(TEST_ROW_Y, TEST_SITE_WIDTH, 7, 0, 5, 0, 1.0, 100), 2.0);
        assert_eq!(target_cost(TEST_ROW_Y, TEST_SITE_WIDTH, 3, 0, 5, 0, 1.0, 100), 2.0, "symmetric");
    }

    #[test]
    fn an_occupied_square_costs_more_than_an_empty_one() {
        // ⚠️ The `usage + 1` is what separates overlaps; without it these are equal.
        let empty = negotiation_cost([Some((0, 1, 1.0))].into_iter(), 0.0, INF_COST);
        let taken = negotiation_cost([Some((1, 1, 1.0))].into_iter(), 0.0, INF_COST);
        assert!(taken > empty, "empty={empty} taken={taken}");
        assert_eq!(empty, 1.0);
        assert_eq!(taken, 2.0);
    }

    #[test]
    fn history_makes_a_contested_square_expensive() {
        let fresh = negotiation_cost([Some((1, 1, 1.0))].into_iter(), 0.0, INF_COST);
        let fought = negotiation_cost([Some((1, 1, 8.0))].into_iter(), 0.0, INF_COST);
        assert!(fought > fresh, "history must raise the price of a contested site");
    }

    #[test]
    fn a_blockage_or_an_off_grid_square_is_unusable() {
        assert!(negotiation_cost([Some((0, 0, 1.0))].into_iter(), 0.0, INF_COST) >= INF_COST);
        assert!(negotiation_cost([None].into_iter(), 0.0, INF_COST) >= INF_COST);
    }

    #[test]
    fn the_abort_bound_stops_the_scan_early() {
        // Two squares, but the bound is passed on the first: the second is never added.
        let c = negotiation_cost([Some((9, 1, 1.0)), Some((9, 1, 1.0))].into_iter(), 0.0, 5.0);
        assert_eq!(c, 10.0, "returned as soon as it passed the bound, not 20");
    }

    #[test]
    fn a_multi_row_cell_may_not_straddle_a_row_without_sites() {
        // ⛔ EVERY row of the span is checked, not just the bottom one.
        let has = |r: i32| r != 3;               // row 3 is a gap
        let offers = |_: i32| true;
        assert_eq!(is_valid_row(2, 1, 10, &has, &offers), Legality::Legal);
        assert_eq!(is_valid_row(2, 2, 10, &has, &offers), Legality::RowHasNoSites,
                   "a 2-row cell starting at 2 covers the gap at 3");
    }

    #[test]
    fn a_row_span_running_past_the_grid_is_off_die() {
        let (has, offers) = (|_: i32| true, |_: i32| true);
        assert_eq!(is_valid_row(9, 2, 10, &has, &offers), Legality::OffDie);
        assert_eq!(is_valid_row(-1, 1, 10, &has, &offers), Legality::OffDie);
    }

    #[test]
    fn an_overused_or_blocked_square_makes_a_cell_illegal() {
        let ok = |v: Vec<(i32, i32)>| is_cell_legal(true, Legality::Legal, Some(true), v.into_iter());
        assert_eq!(ok(vec![(1, 1), (1, 1)]), Legality::Legal, "one cell per square is legal");
        assert_eq!(ok(vec![(1, 1), (2, 1)]), Legality::Overused);
        assert_eq!(ok(vec![(1, 0)]), Legality::Blockage);
    }

    #[test]
    fn a_missing_drc_checker_fails_the_cell_rather_than_passing_it() {
        // ⛔ Upstream logs "DRC objects not available!" and returns false. A missing checker is
        // "cannot vouch for this cell", not "nothing wrong with it" — passing it would let the
        // negotiation declare a design legal that was never checked.
        assert_eq!(is_cell_legal(true, Legality::Legal, None, [].into_iter()),
                   Legality::DrcUnavailable);
        assert_eq!(is_cell_legal(true, Legality::Legal, Some(false), [].into_iter()),
                   Legality::DrcViolation);
        assert_eq!(is_cell_legal(true, Legality::Legal, Some(true), [].into_iter()),
                   Legality::Legal);
    }

    #[test]
    fn drc_is_consulted_before_the_footprint_scan() {
        // ⚠️ Upstream's fast path: a DRC failure short-circuits, so an overused footprint behind
        // a DRC violation reports the DRC one.
        assert_eq!(is_cell_legal(true, Legality::Legal, Some(false), [(9, 1)].into_iter()),
                   Legality::DrcViolation, "not Overused");
    }

    #[test]
    fn the_row_verdict_is_reported_rather_than_collapsed_to_a_bool() {
        // 🔑 A caller that only sees false cannot tell a blockage from a missing row, and the two
        // want different fixes.
        assert_eq!(is_cell_legal(false, Legality::Legal, Some(true), [].into_iter()), Legality::OffDie);
        assert_eq!(is_cell_legal(true, Legality::RowRejectsSite, Some(true), [].into_iter()),
                   Legality::RowRejectsSite);
    }

    #[test]
    fn a_fixed_cell_is_a_blockage_not_an_overlap() {
        // ⛔ The distinction that decides whether negotiation can bargain a site away.
        let mut g = NegGrid::build(4, 2, &|_, _| true);
        g.blockade(1, 0, 2, 1);
        assert_eq!(g.at(1, 0).capacity, 0, "a fixed footprint has NO capacity");
        assert_eq!(g.at(1, 0).usage, 1);
        assert_eq!(g.at(0, 0).capacity, 1, "its neighbour is untouched");
        // And the cost model refuses it outright rather than pricing it.
        let c = negotiation_cost([Some((g.at(1, 0).usage, g.at(1, 0).capacity, 1.0))].into_iter(),
                                 0.0, INF_COST);
        assert!(c >= INF_COST, "a blockade must be unusable, not merely expensive");
    }

    #[test]
    fn history_starts_at_one_so_the_congestion_term_is_live_immediately() {
        // ⚠️ At 0 the whole term would be inert until something bumped it.
        let g = NegGrid::build(2, 1, &|_, _| true);
        assert_eq!(g.at(0, 0).hist_cost, 1.0);
        assert_eq!(negotiation_cost([Some((0, 1, g.at(0, 0).hist_cost))].into_iter(), 0.0,
                                    INF_COST), 1.0);
    }

    #[test]
    fn a_row_with_no_usable_square_has_no_sites() {
        // Row 1 is entirely invalid; a cell may not span it.
        let g = NegGrid::build(3, 2, &|_, y| y == 0);
        assert!(g.row_has_sites(0));
        assert!(!g.row_has_sites(1));
        assert!(!g.row_has_sites(-1), "off the grid is not a row with sites");
    }

    #[test]
    fn blockading_a_whole_row_removes_it() {
        let mut g = NegGrid::build(2, 1, &|_, _| true);
        assert!(g.row_has_sites(0));
        g.blockade(0, 0, 2, 1);
        assert!(!g.row_has_sites(0), "every square blocked means the row is gone");
    }

    #[test]
    fn usage_tracks_rip_up_and_place() {
        let mut g = NegGrid::build(4, 1, &|_, _| true);
        g.add_usage(0, 0, 2, 1, 1);
        assert_eq!(g.total_overuse(), 0, "one cell over two squares is not overuse");
        g.add_usage(1, 0, 2, 1, 1);
        assert_eq!(g.total_overuse(), 1, "the shared square is overused by one");
        g.add_usage(1, 0, 2, 1, -1); // rip up
        assert_eq!(g.total_overuse(), 0);
    }

    #[test]
    fn a_later_painter_overwrites_the_occupancy_slot() {
        // ⛔ `Grid::paintPixel` writes `pixel->cell = cell` with no test of what was there, so a
        // square claimed by two cells remembers only the LAST one. Upstream depends on the
        // lossiness: `legalize`'s own comment is "overlapping cells share a single pixel->cell
        // slot; when one is ripped up, the other's presence is lost".
        let mut g = NegGrid::build(4, 1, &|_, _| true);
        g.paint_cell(0, 1, 0, 2, 1);
        assert_eq!(g.occupant(1, 0), Some(0));
        g.paint_cell(1, 1, 0, 2, 1);
        assert_eq!(g.occupant(1, 0), Some(1), "the second painter wins the slot");
    }

    #[test]
    fn a_cell_erases_only_its_own_stamp() {
        // ⛔ `Grid::erasePixel` clears the slot under `if (pixel->cell == cell)`. Cell 0 painted
        // first and cell 1 overwrote it, so cell 0's erase must leave the square alone — and
        // cell 1's erase blanks it even though cell 0 is still there. Both halves are upstream.
        let mut g = NegGrid::build(4, 1, &|_, _| true);
        g.paint_cell(0, 1, 0, 1, 1);
        g.paint_cell(1, 1, 0, 1, 1);
        g.erase_cell(0, 1, 0, 1, 1);
        assert_eq!(g.occupant(1, 0), Some(1), "cell 0 does not own the slot, so it clears nothing");
        g.erase_cell(1, 1, 0, 1, 1);
        assert_eq!(g.occupant(1, 0), None, "and the owner's erase blanks a square cell 0 claims");
    }

    #[test]
    fn occupancy_and_usage_answer_different_questions() {
        // 🔑 The reason `checkOneSiteGap` and `checkPadding` may not be driven off `usage`.
        // After the owner is ripped up the square still carries a usage from the co-located
        // cell, while `pixel->cell` reads empty — which is what upstream's DRC sees.
        let mut g = NegGrid::build(4, 1, &|_, _| true);
        for idx in [0, 1] {
            g.add_usage(1, 0, 1, 1, 1);
            g.paint_cell(idx, 1, 0, 1, 1);
        }
        g.add_usage(1, 0, 1, 1, -1);
        g.erase_cell(1, 1, 0, 1, 1);
        assert_eq!(g.at(1, 0).usage, 1, "cell 0 still claims the square");
        assert_eq!(g.occupant(1, 0), None, "but the occupancy slot reads empty");
    }

    #[test]
    fn the_re_sync_repairs_the_holes_and_repaints_fixed_last() {
        // ⛔ `syncAllCellsToDplGrid` is three passes, not two: erase all, repaint all, then
        // repaint the FIXED cells. Upstream's reason for the third is in the source — a movable
        // cell painted over an endcap overwrites the slot and its next `erasePixel` clears the
        // endcap, "making checkOneSiteGap blind to it".
        let mut g = NegGrid::build(4, 1, &|_, _| true);
        let cells = vec![sweep_cell("a", 1, 1), sweep_cell("b", 1, 1)];
        let fixed: Vec<FixedPaint> = vec![(9, 1, 0, 1, 1)];
        g.paint_cell(0, 1, 0, 1, 1);
        g.erase_cell(0, 1, 0, 1, 1); // the hole a rip-up punches
        assert_eq!(g.occupant(1, 0), None);
        sync_all_cells_to_grid(&cells, &fixed, &mut g);
        assert_eq!(g.occupant(1, 0), Some(9), "the fixed cell is repainted last and wins");
    }

    fn window(seed: i32, quota: i32, scan: i32, grid_h: i32,
              usable: &dyn Fn(i32) -> bool) -> Vec<i32> {
        vertical_window_rows(seed, 1, grid_h, quota, scan, 2 * scan, true,
                             &|r| r >= 0 && r < grid_h && usable(r), usable)
    }

    #[test]
    fn the_window_returns_the_seed_first_then_below_then_above() {
        // ⚠️ Not distance-sorted — the order is what ScanRank ties on.
        let rows = window(5, 2, 5, 20, &|_| true);
        assert_eq!(rows, vec![5, 6, 7, 4, 3]);
    }

    #[test]
    fn each_side_stops_at_its_own_quota() {
        let rows = window(10, 1, 9, 40, &|_| true);
        assert_eq!(rows, vec![10, 11, 9], "one row per side");
    }

    #[test]
    fn a_walled_side_donates_its_quota_to_the_other() {
        // ⛔ The seed sits on row 1; row 0 exists, row -1 is the die edge, so `above` walls
        // almost immediately and hands its quota down.
        let rows = window(1, 3, 20, 30, &|_| true);
        assert_eq!(rows[0], 1);
        assert!(rows.contains(&0), "the one row above is taken");
        let below: Vec<i32> = rows.iter().copied().filter(|r| *r > 1).collect();
        assert!(below.len() > 3, "the walled side's unfilled quota was spent below: {rows:?}");
    }

    #[test]
    fn extension_can_be_disabled() {
        let plain = vertical_window_rows(1, 1, 30, 3, 20, 40, false,
                                         &|r| (0..30).contains(&r), &|r| (0..30).contains(&r));
        let below: Vec<i32> = plain.iter().copied().filter(|r| *r > 1).collect();
        assert_eq!(below.len(), 3, "without extension each side keeps its own quota: {plain:?}");
    }

    #[test]
    fn a_row_band_with_no_sites_is_a_hard_wall() {
        // Rows 8..12 have no sites: the walk below stops there rather than jumping the gap.
        let usable = |r: i32| !(8..=12).contains(&r);
        let rows = vertical_window_rows(6, 1, 40, 5, 20, 40, false, &usable, &usable);
        assert!(rows.iter().all(|r| *r < 8 || *r > 12), "must not cross the gap: {rows:?}");
        assert!(rows.contains(&7), "it may reach the row just before the wall");
    }

    #[test]
    fn an_unusable_row_costs_a_step_but_not_quota() {
        // 🔑 Rows that exist but cannot host the cell are stepped over without spending quota.
        let has = |_: i32| true;
        let usable = |r: i32| r % 2 == 0; // odd rows exist but cannot host
        let rows = vertical_window_rows(4, 1, 40, 2, 10, 20, false, &has, &usable);
        assert!(rows.iter().all(|r| r % 2 == 0), "only usable rows are returned: {rows:?}");
        assert!(rows.len() >= 3, "quota was spent on usable rows, not on the skipped ones");
    }

    #[test]
    fn without_extension_the_window_is_just_the_base() {
        let (lo, hi) = horizontal_window_bounds(50, 4, 500, false, &|_| false, &|_| true);
        assert_eq!((lo, hi), (-4, 4));
    }

    #[test]
    fn the_extended_window_never_shrinks_below_the_base() {
        // Everything blocked: no reach is recorded, so the base window stands.
        let (lo, hi) = horizontal_window_bounds(50, 3, 500, true, &|_| false, &|_| false);
        assert_eq!((lo, hi), (-3, 3));
    }

    #[test]
    fn an_open_side_can_spend_the_shared_budget_before_a_blocked_side_uses_any() {
        // ⛔ **The budget is SHARED, and that has a consequence worth stating.** With a macro at
        // 51..56 on the right and open space on the left, the left side spends all
        // `2 * site_window` of it while the right is still stepping (free) through the macro — so
        // the right records NO reach and keeps only its base window.
        //
        // ⚠️ I asserted the opposite twice before tracing it. "Blocked steps are free" is about
        // BUDGET, not about winning the race for it.
        let open = |x: i32| !(51..=56).contains(&x);
        let (lo, hi) = horizontal_window_bounds(50, 3, 500, true, &|_| false, &open);
        assert_eq!(lo, -6, "the open side extended to its shared-budget reach");
        assert_eq!(hi, 3, "the blocked side never spent budget, so its base window stands");
    }

    #[test]
    fn a_blocked_stretch_is_stepped_over_when_the_other_side_cannot_compete() {
        // The same macro, but the left is walled at the die edge, so the right owns the budget
        // and walks through the macro to the open sites beyond it.
        let open = |x: i32| !(51..=56).contains(&x);
        let (_, hi) = horizontal_window_bounds(50, 3, 500, true, &|x| x < 50, &open);
        assert!(hi >= 7, "with the budget to itself the right passes the macro: hi={hi}");
    }

    #[test]
    fn the_step_cap_bounds_how_far_a_free_walk_can_go() {
        // ⚠️ Blocked steps are free of BUDGET but not of STEPS: `step_cap = 4 * site_window`
        // stops the walk, so a macro wider than the cap is never crossed. Learned by writing the
        // previous test wrong — a 20-wide macro at site_window 2 (cap 8) is impassable.
        let open = |x: i32| !(51..=70).contains(&x);
        let (_, hi) = horizontal_window_bounds(50, 2, 500, true, &|_| false, &open);
        assert_eq!(hi, 2, "cap 8 cannot cross a 20-wide macro, so the base window stands");
    }

    #[test]
    fn the_reach_is_the_furthest_open_position_not_the_furthest_step() {
        // Open only at +1; everything beyond is blocked to the step cap.
        let open = |x: i32| x <= 51;
        let (_, hi) = horizontal_window_bounds(50, 1, 500, true, &|_| false, &open);
        assert_eq!(hi, 1, "must not drag the window over sites it can never use");
    }

    #[test]
    fn a_side_at_the_die_edge_leaves_its_budget_to_the_other() {
        // 🔑 The budget is shared: hemmed in on the left, the right still searches widely.
        let off = |x: i32| x < 0;
        let (lo, hi) = horizontal_window_bounds(1, 4, 500, true, &off, &|_| true);
        assert!(lo >= -4, "the left is walled at the die edge: lo={lo}");
        assert!(hi > 4, "the right spent the shared budget: hi={hi}");
    }

    #[test]
    fn the_hard_cap_always_wins() {
        let (lo, hi) = horizontal_window_bounds(500, 50, 6, true, &|_| false, &|_| true);
        assert_eq!((lo, hi), (-6, 6), "max_displacement_x caps everything");
    }

    #[test]
    fn a_wide_cell_gets_at_least_its_own_width_of_search() {
        // ⚠️ A window narrower than the cell can only offer positions overlapping where it is.
        assert_eq!(effective_site_window(4, 30, 500, true), 30);
        assert_eq!(effective_site_window(40, 30, 500, true), 40, "the base wins when it is wider");
        assert_eq!(effective_site_window(4, 30, 10, true), 10, "the hard cap still wins");
        assert_eq!(effective_site_window(4, 30, 500, false), 4, "no extension: the plain base");
    }

    #[test]
    fn a_tall_cell_searches_proportionally_further_vertically() {
        // ⚠️ MULTIPLIED by height, not max()'d — the legal starting rows are that much sparser.
        assert_eq!(effective_row_cap(3, 4, 500, true), 12);
        assert_eq!(effective_row_cap(3, 1, 500, true), 3);
        assert_eq!(effective_row_cap(3, 4, 5, true), 5, "capped by max displacement");
        assert_eq!(effective_row_cap(3, 4, 500, false), 3, "no extension: the plain base");
    }

    #[test]
    fn the_window_probes_rows_only_within_its_horizontal_span() {
        // 🔑 The horizontal reach is computed first and bounds the vertical probe. Here only
        // columns 48..52 can host, so a narrow window finds rows and a shifted one does not.
        let hostable = |_r: i32, x_lo: i32, x_hi: i32| x_lo <= 52 && x_hi >= 48;
        let w = build_search_window(50, 5, 2, 2, 1, 500, 500, false,
                                    &|_| false, &|_| true, 1, 20,
                                    &|_| true, &hostable);
        assert_eq!((w.dx_lo, w.dx_hi), (-2, 2));
        assert!(!w.rows.is_empty(), "rows inside the span are found");

        let away = build_search_window(200, 5, 2, 2, 1, 500, 500, false,
                                       &|_| false, &|_| true, 1, 20,
                                       &|_| true, &hostable);
        assert!(away.rows.is_empty(), "no column in the span can host, so no row qualifies");
    }

    #[test]
    fn a_cell_wider_than_the_base_window_walks_its_own_width() {
        // ⛔ `buildSearchWindow` walks with `effectiveSiteWindow(cell)` = max(base, width): a
        // 5-site cell against a base of 2 shares a budget of 10 open positions, not 4, and the
        // window is never narrower than ±5. Everything open, nothing off the die.
        let w = build_search_window(50, 5, 2, 2, 5, 500, 500, true,
                                    &|_| false, &|_| true, 1, 20,
                                    &|_| true, &|_, _, _| true);
        assert_eq!((w.dx_lo, w.dx_hi), (-5, 5));
        let narrow = build_search_window(50, 5, 2, 2, 1, 500, 500, true,
                                         &|_| false, &|_| true, 1, 20,
                                         &|_| true, &|_, _, _| true);
        assert_eq!((narrow.dx_lo, narrow.dx_hi), (-2, 2));
    }

    fn px(usage: i32) -> NegPixel {
        NegPixel { usage, hist_cost: 1.0, capacity: 1, cell: None, reserver: None }
    }

    #[test]
    fn history_rises_only_on_contested_squares() {
        // ⚠️ A merely occupied square is not contested; pricing it would penalise a legal cell.
        let mut p = vec![px(1), px(3), px(0)];
        update_history_costs(&mut p, &[vec![0, 1, 2]]);
        assert_eq!(p[0].hist_cost, 1.0, "usage 1 is not overuse");
        assert_eq!(p[1].hist_cost, 3.0, "overuse 2 adds 2.0");
        assert_eq!(p[2].hist_cost, 1.0);
    }

    #[test]
    fn a_shared_square_is_bumped_once_per_iteration() {
        // ⛔ Two cells cover square 0. Without the dedupe it would be bumped twice, so history
        // would grow with the number of overlapping cells rather than with the overuse.
        let mut p = vec![px(2)];
        update_history_costs(&mut p, &[vec![0], vec![0]]);
        assert_eq!(p[0].hist_cost, 2.0, "one bump of +1, not two");
    }

    #[test]
    fn the_drc_history_bump_is_not_deduped() {
        // ⛔ The asymmetry with `update_history_costs`, and it is upstream's: that function
        // carries a generation stamp and bumps a shared square ONCE; this one has no guard, so a
        // square under two DRC-violating cells is bumped TWICE. Two functions twenty lines apart.
        let mut p = vec![px(1)];
        update_drc_history_costs(&mut p, &[(vec![0], 1), (vec![0], 1)]);
        assert_eq!(p[0].hist_cost, 3.0, "two bumps of +1, not one");
        // ⚠️ And the bump is the COUNT, not 1: two failed rules earn twice the pressure.
        let mut q = vec![px(1)];
        update_drc_history_costs(&mut q, &[(vec![0], 2)]);
        assert_eq!(q[0].hist_cost, 3.0);
    }

    #[test]
    fn the_drc_history_prices_a_position_not_an_overlap() {
        // 🔑 The reason both updates exist. A cell alone on its square overuses nothing, so
        // `update_history_costs` never touches it — but if its POSITION violates a rule the loop
        // must still build pressure to move it, or the run converges with the violation in place.
        let mut p = vec![px(1)];
        update_history_costs(&mut p, &[vec![0]]);
        assert_eq!(p[0].hist_cost, 1.0, "not overused, so the congestion history is untouched");
        update_drc_history_costs(&mut p, &[(vec![0], 1)]);
        assert_eq!(p[0].hist_cost, 2.0, "but the DRC history prices it anyway");
    }

    #[test]
    fn history_accumulates_across_iterations() {
        // 🔑 This is what makes the negotiation terminate: a square fought over repeatedly keeps
        // getting dearer until the contest resolves rather than oscillating.
        let mut p = vec![px(2)];
        for _ in 0..4 {
            update_history_costs(&mut p, &[vec![0]]);
        }
        assert_eq!(p[0].hist_cost, 5.0);
    }

    #[test]
    fn the_constants_are_the_papers_defaults() {
        // Pinned because they are transcribed, not chosen — a changed value is a changed algorithm.
        assert_eq!(consts::SITE_SEARCH_WINDOW, 20);
        assert_eq!(consts::ROW_SEARCH_WINDOW, 5);
        assert_eq!(consts::MAX_ITER_NEG, 400);
        assert_eq!(consts::MAX_ITER_NEG2, 1000);
        assert_eq!(consts::ISOLATION_PT, 1);
        assert_eq!(consts::MAX_DISP_MULTIPLIER, 1.5);
        assert_eq!(consts::MAX_DISP_THRESHOLD, 30);
        assert_eq!(consts::HIST_INCREMENT, 1.0);
        assert_eq!(consts::DRC_PENALTY, 5.0);
        // ⚠️ INT_MAX/2, not an arbitrary large number: costs are compared against it.
        assert_eq!(consts::INF_COST, 1_073_741_823.0);
    }

    /// `fragmented_row03`, cell `_277_`, at pin `7d490b8` — the reference's own numbers.
    ///
    /// The design has two one-site rows at DBU 28000 and 34460 with a 6080-DBU gap between them,
    /// and a BUF_X4 sitting in the gap at x = 31230. No site can hold it: both engines fail the
    /// placement and the golden carries `DPL-0004 Placed in rows check failed (1)`.
    ///
    /// ⛔ **Upstream still MOVES it, to 31420.** `gridRoundX(31230 - 28000) = divRound(3230, 380)
    /// = round(8.5) = 9`, and `commitNegotiationPosToDpl` writes `9 * 380 = 3420` core-relative
    /// with no legality guard, so `updateDbInstLocations` writes 28000 + 3420. Upstream's own
    /// trace agrees: *"Diamond search _277_ (9, 0) bounds (0-17, 0-0)"* — it is working in grid
    /// coordinates, and site 9 is where the cell already is as far as the legalizer is concerned.
    ///
    /// ⚠️ We wrote back 31230 — the raw input — because the sync-back `continue`d on an illegal
    /// site. That is the same answer ONLY when the input was already on-grid; here the entry snap
    /// had rounded it by exactly half a site, and half a site is what we lost.
    #[test]
    fn an_unplaceable_cell_is_written_at_its_snapped_position_not_its_input() {
        // Row 0 sits at the core origin, so `row_y` is core-relative zero.
        let core = (28000, 28000);
        let got = committed_position(9, 0, 380, &[0], core).expect("row 0 exists");
        assert_eq!(got, (31420, 28000), "the reference's golden position for _277_");

        // ⚠️ The probe must be able to FAIL: the input position is a DIFFERENT number, so a
        // sync-back that leaves an unplaceable cell alone cannot pass this.
        assert_ne!(got.0, 31230, "31230 is the raw input, which is what the bug wrote");
        assert_eq!(got.0 - 31230, 190, "exactly half of the 380-DBU site");
    }

    /// `gridRoundX` is `divRound`, and `divRound(a, b) = round(double(a) / b)` — `std::round`,
    /// which breaks a tie AWAY FROM ZERO. 8.5 sites must go to 9, not to 8.
    #[test]
    fn the_entry_snap_breaks_a_tie_upward() {
        let (gx, _) = init_position(31230, 28000, 28000, 28000, 380, &[0], 6, 1, 100, 1);
        assert_eq!(gx, 9, "round(8.5) is 9 away from zero, not 8");
    }

    #[test]
    fn unplaced_and_non_core_instances_stay_out_of_the_model() {
        assert!(enters_model("PLACED", true));
        assert!(enters_model("FIRM", true));
        assert!(!enters_model("NONE", true), "never placed: nothing to negotiate from");
        assert!(!enters_model("PLACED", false), "a pad or block is painted, not negotiated");
    }

    #[test]
    fn the_model_width_and_the_grid_width_are_two_different_numbers() {
        // ⛔ `NegCell::width` ROUNDS and `Grid::gridWidth` CEILS, and a cell whose width is not a
        // whole number of sites gets two different answers. The first drives usage, capacity,
        // cost and `inDie`; the second drives the occupancy stamp, `checkPadding`,
        // `checkOneSiteGap` and `checkPixels`.
        //
        // ⚠️ Measured on `macro_placed_not_fixed`: a 100000-dbu macro on a 380-dbu site is
        // 263.16 sites. Upstream stamps 264 columns and refuses a cell on the last one; we
        // stamped 263 and put `u3` one site left of the reference's answer.
        assert_eq!(cell_width_in_sites(100_000, 380), 263, "round");
        assert_eq!(grid_width_in_sites(100_000, 380), 264, "divCeil");
        // 🔑 They agree for an exact multiple, which is why a corpus of ordinary std cells can
        // hide the difference completely — every Nangate45 cell here is a whole number of sites.
        assert_eq!(cell_width_in_sites(1140, 380), grid_width_in_sites(1140, 380));
        // ⚠️ And they differ in BOTH directions: 1.4 sites rounds to 1 and ceils to 2.
        assert_eq!(cell_width_in_sites(532, 380), 1);
        assert_eq!(grid_width_in_sites(532, 380), 2);
    }

    #[test]
    fn cell_width_rounds_rather_than_ceils() {
        // ⛔ The difference from Grid::gridWidth, which uses divCeil.
        assert_eq!(cell_width_in_sites(140, 100), 1, "1.4 sites rounds DOWN to 1");
        assert_eq!(cell_width_in_sites(160, 100), 2, "1.6 rounds up");
        assert_eq!(cell_width_in_sites(200, 100), 2, "exactly 2");
        assert_eq!(cell_width_in_sites(10, 100), 1, "never below one site");
    }

    /// ⛔ **BOTH axes round.** Upstream `e83b52b4cc` replaced `gridX` with `gridRoundX` here —
    /// *"Round to the nearest site/row in both directions (as `Opendp::legalPt` does) so an
    /// already-legal instance keeps its position instead of drifting left/down by up to one
    /// site."*
    ///
    /// ⚠️ **This test previously asserted the opposite** (`the_start_position_floors_x_and_rounds_y`,
    /// *"x floors: 2.55 sites -> 2"*). It was a faithful transcription of upstream code that
    /// upstream has since decided was wrong, and it aged with it — the same shape as a descriptor
    /// that pins what we CANNOT do. Pin what upstream does NOW, and name the commit.
    /// ⛔ **A row is several sites TALL, and displacement must say so.** Upstream `c53381e83f`:
    /// *"A row is several site widths tall (7.4x on nangate45), so adding raw row and site counts
    /// would price a row jump like a single site step."*
    ///
    /// nangate45: site 190 DBU, row 1400 DBU — 7.37 sites, which rounds to 7.
    #[test]
    fn a_row_jump_is_priced_in_site_widths_not_as_one_step() {
        // Rows every 1400 DBU on a 190 DBU site, as nangate45.
        let rows: Vec<i32> = (0..6).map(|i| i * 1400).collect();
        assert_eq!(row_disp_in_sites(&rows, 190, 0, 0), 0, "no jump, no cost");
        assert_eq!(
            row_disp_in_sites(&rows, 190, 0, 1),
            7,
            "1400/190 = 7.37 -> 7 sites, NOT 1"
        );
        assert_eq!(row_disp_in_sites(&rows, 190, 0, 2), 15, "2800/190 = 14.7 -> 15");
        assert_eq!(row_disp_in_sites(&rows, 190, 3, 1), 15, "symmetric — it is an absolute value");
    }

    /// ⚠️ **The conversion goes through the real per-row origins**, so HYBRID rows — different
    /// heights in one design — are exact rather than assumed uniform. A table of `i * height`
    /// could not tell these apart.
    #[test]
    fn hybrid_rows_are_priced_from_their_real_origins() {
        // Alternating 800 / 1600 DBU rows on a 200 DBU site.
        let rows = [0, 800, 2400, 3200, 4800];
        assert_eq!(row_disp_in_sites(&rows, 200, 0, 1), 4, "800/200 = 4");
        assert_eq!(row_disp_in_sites(&rows, 200, 1, 2), 8, "1600/200 = 8, twice the row above");
        assert_eq!(row_disp_in_sites(&rows, 200, 0, 2), 12, "2400/200 = 12, and it is not 2 rows");
    }

    /// 🔑 `(dy + site_width/2) / site_width` — it ROUNDS, and both operands are non-negative so
    /// the integer division is a floor. Half a site goes UP.
    #[test]
    fn the_row_conversion_rounds_rather_than_truncating() {
        let rows = [0, 100, 150, 250];
        assert_eq!(row_disp_in_sites(&rows, 100, 0, 2), 2, "150/100 = 1.5 -> 2, a tie goes up");
        assert_eq!(row_disp_in_sites(&rows, 100, 0, 3), 3, "250/100 = 2.5 -> 3");
        assert_eq!(row_disp_in_sites(&rows, 100, 0, 1), 1, "exactly one site");
    }

    /// The whole point: displacement is ONE quantity, in site widths, on both axes.
    #[test]
    fn displacement_adds_horizontal_sites_to_converted_rows() {
        let rows: Vec<i32> = (0..4).map(|i| i * 1400).collect();
        // 3 sites right, one row up: 3 + 7.
        assert_eq!(displacement_in_sites(&rows, 190, 10, 0, 13, 1), 10);
        // Same row: purely horizontal.
        assert_eq!(displacement_in_sites(&rows, 190, 10, 0, 13, 0), 3);
        // ⛔ Under the DELETED `NegCell::displacement()` both of these were 4 and 3 -- a row jump
        // priced as a single step, which is exactly what upstream removed.
    }

    #[test]
    fn the_start_position_rounds_on_both_axes() {
        // Rows every 10 units; the cell sits at y=17, nearer row 2 (y=20) than row 1 (y=10).
        let rows = [0, 10, 20, 30];
        let (gx, gy) = init_position(255, 17, 0, 0, 100, &rows, 1, 1, 100, 4);
        assert_eq!(gx, 3, "x ROUNDS: 2.55 sites -> 3, where the old gridX floored it to 2");
        assert_eq!(gy, 2, "y takes the NEAREST row, not the one below");
    }

    /// 🔑 `divRound(a, b)` is `round(double(a) / b)`, and C's `round()` breaks a tie **away from
    /// zero** — so exactly half a site goes RIGHT. Rust's `f64::round()` has the same rule, which
    /// is why the transcription is a one-word change rather than a hand-rolled comparison.
    ///
    /// ⚠️ Checking the direction of every rounding tie is a standing rule here: `gridRoundY`'s
    /// `>=` sends a tie UP, and getting it backwards was worth one whole row.
    #[test]
    fn an_x_tie_goes_right_because_divround_rounds_away_from_zero() {
        let rows = [0, 10];
        // 250 DBU on a 100 DBU site is exactly 2.5 sites.
        let (gx, _) = init_position(250, 0, 0, 0, 100, &rows, 1, 1, 100, 2);
        assert_eq!(gx, 3, "a tie rounds AWAY FROM ZERO, so 2.5 -> 3, not 2");
    }

    /// The reason upstream gives for the change: an instance already sitting exactly on a site
    /// must keep its column, which floor and round agree on — the drift was for everything else.
    #[test]
    fn an_already_legal_x_keeps_its_column() {
        let rows = [0, 10];
        for sites in 0..6i64 {
            let (gx, _) = init_position(sites * 100, 0, 0, 0, 100, &rows, 1, 1, 100, 2);
            assert_eq!(gx, sites as i32, "an exact multiple of the site width must not move");
        }
    }

    #[test]
    fn the_clamp_keeps_the_whole_footprint_on_the_grid() {
        // 🔑 grid_w - width, not grid_w: a 3-site cell may not start on the last column.
        let rows = [0, 10];
        let (gx, _) = init_position(10_000, 0, 0, 0, 100, &rows, 3, 1, 10, 2);
        assert_eq!(gx, 7, "10 - 3, so the footprint ends exactly at the edge");
    }

    #[test]
    fn converging_in_phase_one_stops_immediately() {
        let mut seen = Vec::new();
        let out = run_negotiation(400, 1000, &mut (),
                                  |_, i| { seen.push(i); if i < 3 { 5 - i } else { 0 } },
                                  |_| panic!("recovery must not run on a converging design"));
        assert_eq!(out, Outcome::Converged { phase: 1, iter: 3 });
        assert_eq!(seen, vec![0, 1, 2, 3], "no iteration past convergence");
    }

    #[test]
    fn three_identical_counts_are_a_stall_and_call_recovery() {
        let mut recovered = 0;
        let out = run_negotiation(400, 1000, &mut (), |_, _| 7, |_| recovered += 1);
        // ⛔ A count that never moves stalls TWICE: once in phase 1, which breaks into phase 2,
        // and once in phase 2, which ends the run. Recovery therefore runs once per phase.
        assert_eq!(out, Outcome::StalledIntoRecovery { phase: 2, iter: 3, violations: 7 });
        assert_eq!(recovered, 2, "recovery ran in both phases, not once");
    }

    #[test]
    fn a_phase_one_stall_falls_through_into_phase_two() {
        // 🔑 The property the `break` exists for: after recovery, phase 2 gets its full run.
        // ⚠️ This fails if phase 1 RETURNS on a stall — `iters` would stop at 3.
        let mut iters = Vec::new();
        let out = run_negotiation(400, 5, &mut (), |_, i| {
            iters.push(i);
            // Constant through the phase-1 stall, then a sequence that never repeats so phase 2
            // exhausts rather than stalling too.
            if iters.len() <= 4 { 7 } else { 100 - iters.len() as i32 }
        }, |_| {});
        assert_eq!(&iters[..4], &[0, 1, 2, 3], "phase 1 stalled at its 4th iteration");
        assert_eq!(&iters[4..], &[400, 401, 402, 403, 404],
                   "phase 2 ran all 5 of its iterations, counter continuing from 400");
        assert_eq!(out, Outcome::StalledIntoRecovery { phase: 1, iter: 3, violations: 7 },
                   "the phase-1 stall is still reported — it is why phase 2 had work left");
    }

    #[test]
    fn a_changed_count_resets_the_stall() {
        // ⚠️ Not "no improvement": a count that rises then falls is progress.
        let seq = [4, 4, 5, 5, 5, 5];
        let mut n = 0;
        let out = run_negotiation(400, 1000, &mut (),
                                  |_, _| { let v = seq[n.min(seq.len() - 1)]; n += 1; v },
                                  |_| {});
        // 4,4 -> stall 1; 5 resets; 5,5 -> stall 2; 5 -> stall 3 at index 5. Phase 1 then breaks
        // into phase 2, where the count is still a constant 5 and it stalls again.
        assert_eq!(out, Outcome::StalledIntoRecovery { phase: 2, iter: 3, violations: 5 });
    }

    #[test]
    fn phase_two_continues_the_iteration_counter() {
        // ⛔ The isolation point and the DRC penalty both read this number.
        let mut iters = Vec::new();
        run_negotiation(3, 2, &mut (), |_, i| { iters.push(i); 1 + (iters.len() as i32 % 2) }, |_| {});
        assert_eq!(&iters[..3], &[0, 1, 2], "phase 1");
        assert_eq!(&iters[3..], &[3, 4], "phase 2 continues from 3, it does not restart at 0");
    }

    #[test]
    fn exhausting_both_phases_is_not_an_error_here() {
        // ⚠️ Upstream reports non-convergence through the caller's numViolations().
        let mut n = 0;
        let out = run_negotiation(2, 2, &mut (), |_, _| { n += 1; n }, |_| {});
        assert!(matches!(out, Outcome::Exhausted { .. }));
        assert_eq!(n, 4, "both phases ran to their limits");
    }

    fn enumerate(init_rows: &[i32], lo: i32, hi: i32) -> Vec<Candidate> {
        let mut v = Vec::new();
        enumerate_candidates(TEST_ROW_Y, TEST_SITE_WIDTH, 10, 5, 10, 5, init_rows, lo, hi, &[], 0, 0, &|_| false, &mut v);
        v
    }

    #[test]
    fn the_centre_is_offered_once_not_twice() {
        // ⚠️ At rem == 0 only the left branch fires, so (init_x, init_y) appears a single time.
        let v = enumerate(&[5], -2, 2);
        let centre = v.iter().filter(|c| (c.x, c.y) == (10, 5)).count();
        assert_eq!(centre, 1, "got {centre} copies of the centre");
    }

    #[test]
    fn candidates_arrive_in_wavefronts_of_increasing_displacement() {
        let v = enumerate(&[5], -3, 3);
        let disp: Vec<i32> = v.iter().map(|c| (c.x - 10).abs() + (c.y - 5).abs()).collect();
        assert!(disp.windows(2).all(|w| w[0] <= w[1]), "not monotone: {disp:?}");
        assert_eq!(disp[0], 0, "the cell's own position comes first");
    }

    #[test]
    fn the_prune_breaks_the_search_rather_than_skipping_a_wavefront() {
        // ⛔ **A MONOTONE prune cannot tell `break` from `continue`** — both drop everything past
        // the threshold. Written that way first, and a `break`→`continue` mutation survived.
        //
        // A NON-monotone prune separates them: reject only d == 2. `break` stops there and never
        // offers d >= 3; `continue` skips 2 and resumes at 3.
        //
        // ⚠️ Upstream is only *entitled* to `break` because `targetCostFromDisp` is monotone — but
        // the test for which spelling was written needs the case that distinguishes them.
        let mut v = Vec::new();
        enumerate_candidates(TEST_ROW_Y, TEST_SITE_WIDTH, 10, 5, 10, 5, &[5], -5, 5, &[], 0, 0, &|d| d == 2, &mut v);
        let reach = v.iter().map(|c| (c.x - 10).abs()).max().unwrap_or(0);
        assert_eq!(reach, 1, "must BREAK at d == 2, so d >= 3 is never offered; got reach {reach}");
        assert!(!v.is_empty(), "wavefronts 0 and 1 were still offered");
    }

    #[test]
    fn the_second_window_runs_only_when_the_cell_is_displaced() {
        let mut same = Vec::new();
        enumerate_candidates(TEST_ROW_Y, TEST_SITE_WIDTH, 10, 5, 10, 5, &[5], 0, 0, &[9], -1, 1, &|_| false, &mut same);
        assert!(same.iter().all(|c| c.rank.window == 0), "undisplaced: no second window");

        let mut moved = Vec::new();
        enumerate_candidates(TEST_ROW_Y, TEST_SITE_WIDTH, 10, 5, 30, 9, &[5], 0, 0, &[9], -1, 1, &|_| false, &mut moved);
        assert!(moved.iter().any(|c| c.rank.window == 1), "displaced: the second window runs");
    }

    #[test]
    fn the_init_window_outranks_the_current_window_on_a_tie() {
        // ⛔ ScanRank compares the window index first.
        let a = ScanRank { window: 0, row_pos: 99, dx: 99 };
        let b = ScanRank { window: 1, row_pos: 0, dx: 0 };
        assert!(a < b, "an init-window candidate wins however deep in its own scan it was");
    }

    #[test]
    fn the_overlap_penalty_is_what_breaks_the_displacement_tie() {
        // ⛔ **`checkPadding` is upstream's OVERLAP check, and without it the tie goes the wrong
        // way.** With no padding set it still walks the footprint and fails on
        // `hasPaddingConflict(cell, pixel->cell)` — two CORE cells are `P` in the class matrix —
        // and `findBestLocation` adds `drc_penalty` for the failure.
        //
        // 🔑 The congestion term ALONE cannot separate the two candidates here. An occupied
        // square under the cell costs `0 + h*(1+1)/1 = 2`; the free square one site over costs
        // `1 + h*(0+1)/1 = 2`. At `h = 1` that is an exact tie, and `ScanRank` then breaks it
        // toward the NEARER square — the occupied one.
        //
        // ⚠️ Measured against upstream at pin 945a9f4 on cut-down `hybrid_cells` variants: with
        // the square free the reference takes it, and with a cell on it the reference steps one
        // site over. Ours did not until the padding term was counted.
        let run = |count_padding: bool| -> i32 {
            let mut grid = NegGrid::build(8, 1, &|_, _| true);
            let mut cells = vec![sweep_cell("mover", 0, 1), sweep_cell("blocker", 0, 1)];
            for (i, c) in cells.iter().enumerate() {
                grid.add_usage(c.x, c.y, c.width, c.height, 1);
                grid.paint_cell(i, c.x, c.y, c.paint_width, c.height);
            }
            // The blocker painted last, so it owns the slot and the mover's rip-up leaves it.
            let drc = move |_c: &SweepCell, x: i32, y: i32, g: &NegGrid| -> i32 {
                i32::from(count_padding && g.occupant(x, y).is_some())
            };
            let mut ctx = SweepCtx { drc_violations: &drc, ..sweep_ctx(&mut grid) };
            negotiation_iter(&mut cells, &mut vec![0], 0, &mut ctx);
            cells[0].x
        };
        assert_eq!(run(false), 0, "without the term the tie goes to the nearer, OCCUPIED square");
        assert_eq!(run(true), 1, "with it the cell steps one site over, as upstream does");
    }

    #[test]
    fn the_active_list_is_left_in_negotiation_order() {
        // ⛔ `sortByNegotiationOrder(activeCells)` sorts the RUN's vector: most overused first,
        // then shorter, then narrower, then index. Whoever reads the list next — a stall's
        // `diamondRecovery` — visits cells in that order, not in index order.
        let mut g = NegGrid::build(10, 1, &|_, _| true);
        let cells = vec![sweep_cell("a", 0, 1), sweep_cell("b", 3, 2), sweep_cell("c", 6, 1)];
        g.add_usage(3, 0, 2, 1, 2); // b's squares at usage 2: overuse 1 each
        g.add_usage(6, 0, 1, 1, 2); // c's square: overuse 1
        let mut active = vec![0, 1, 2];
        order_active(&mut active, &cells, &g);
        assert_eq!(active, vec![1, 2, 0]); // overuse b 2, c 1, a 0 — not index order
    }

    #[test]
    fn padding_is_reserved_beside_the_footprint_and_erased_with_it() {
        // `paintPixel` = the footprint, then `paintCellPadding`: `left` squares before and
        // `right` after, over the cell's rows. `erasePixel` clears over the PADDED span, but only
        // what this cell holds — a neighbour's later reservation survives.
        let mut g = NegGrid::build(10, 1, &|_, _| true);
        g.pads = vec![(2, 1), (0, 0)];
        g.paint_cell(0, 4, 0, 2, 1);
        let reserved: Vec<Option<usize>> = (0..10).map(|x| g.reserver(x, 0)).collect();
        assert_eq!(reserved, vec![None, None, Some(0), Some(0), None, None, Some(0), None, None, None]);
        assert_eq!((g.occupant(4, 0), g.occupant(5, 0), g.occupant(3, 0)), (Some(0), Some(0), None));
        // cell 1 paints over one of cell 0's padding squares: last painter wins the occupancy,
        // and cell 0's reservation there is left as it was (a different slot)
        g.paint_cell(1, 3, 0, 1, 1);
        g.erase_cell(0, 4, 0, 2, 1);
        assert_eq!((g.reserver(2, 0), g.reserver(3, 0), g.reserver(6, 0)), (None, None, None));
        assert_eq!(g.occupant(3, 0), Some(1), "a cell clears only its own stamp");
    }

    #[test]
    fn padding_applies_to_padded_types_only_instance_then_master_then_global() {
        let mut p = Padding { global: (1, 2), ..Padding::default() };
        p.masters.insert("BUF".into(), (3, 3));
        p.insts.insert("u1".into(), (5, 0));
        assert_eq!(p.of("u1", "BUF", "CORE"), (5, 0));
        assert_eq!(p.of("u2", "BUF", "CORE"), (3, 3));
        assert_eq!(p.of("u3", "INV", "CORE ANTENNACELL"), (1, 2));
        assert_eq!(p.of("u1", "BUF", "ENDCAP"), (0, 0));
        assert_eq!(p.of("m", "RAM", "BLOCK"), (0, 0));
    }

    fn sweep_cell(name: &str, x: i32, w: i32) -> SweepCell {
        SweepCell { name: name.into(), x, y: 0, init_x: x, init_y: 0,
                    width: w, height: 1, paint_width: w, fixed: false }
    }

    /// A one-row grid of `width` sites, all valid.
    fn sweep_ctx(grid: &mut NegGrid) -> SweepCtx<'_> {
        SweepCtx {
            grid,
            window: &|_c, _x, y, _g| (-4, 4, vec![y; 1].into_iter().map(|_| y).collect()),
            placeable: &|c, x, _y| x >= 0 && x + c.width <= 8,
            drc_violations: &|_, _, _, _| 0,
            supply_vias_ok: &|_, _, _| true,
            fixed_paint: &[],
            row_y: TEST_ROW_Y,
            site_width: TEST_SITE_WIDTH,
            max_disp_multiplier: consts::MAX_DISP_MULTIPLIER,
            max_disp_threshold: consts::MAX_DISP_THRESHOLD,
            drc_penalty: consts::DRC_PENALTY,
        }
    }

    #[test]
    fn a_drc_violation_alone_still_counts_as_a_violation() {
        // ⛔ The bug this pins: the count was `grid.total_overuse()`, so a design whose ONLY
        // fault was a DRC violation reported ZERO and the driver declared convergence on the
        // first iteration. Measured on `multi_height_one_site_gap_disallow`.
        let mut grid = NegGrid::build(6, 1, &|_, _| true);
        let mut cells = vec![sweep_cell("a", 0, 1)];
        grid.add_usage(0, 0, 1, 1, 1);
        let mut ctx = SweepCtx {
            grid: &mut grid,
            window: &|_c, x, y, _g| (-x, 0, vec![y]), // pinned in place: no candidate but its own
            placeable: &|_, x, _| (0..6).contains(&x),
            // Always dirty, wherever it sits.
            drc_violations: &|_, _, _, _| 1,
            supply_vias_ok: &|_, _, _| true,
            fixed_paint: &[],
            row_y: TEST_ROW_Y,
            site_width: TEST_SITE_WIDTH,
            max_disp_multiplier: consts::MAX_DISP_MULTIPLIER,
            max_disp_threshold: consts::MAX_DISP_THRESHOLD,
            drc_penalty: consts::DRC_PENALTY,
        };
        let v = negotiation_iter(&mut cells, &mut vec![0], 0, &mut ctx);
        assert_eq!(grid.total_overuse(), 0, "no square is overused");
        assert!(v > 0, "and yet the iteration must report a violation, not converge");
    }

    #[test]
    fn a_bystander_made_illegal_is_pulled_into_the_active_set() {
        // ⛔ A cell outside the active set can be made illegal by a neighbour's move. Without
        // this it is never revisited and the run converges with the violation still there.
        let mut grid = NegGrid::build(6, 1, &|_, _| true);
        let mut cells = vec![sweep_cell("mover", 0, 1), sweep_cell("bystander", 4, 1)];
        for c in &cells {
            grid.add_usage(c.x, c.y, c.width, c.height, 1);
        }
        let mut ctx = SweepCtx {
            grid: &mut grid,
            window: &|_c, x, y, _g| (-x, 0, vec![y]),
            placeable: &|_, x, _| (0..6).contains(&x),
            // Only the bystander is dirty — the active cell is fine.
            drc_violations: &|c, _, _, _| i32::from(c.name == "bystander"),
            supply_vias_ok: &|_, _, _| true,
            fixed_paint: &[],
            row_y: TEST_ROW_Y,
            site_width: TEST_SITE_WIDTH,
            max_disp_multiplier: consts::MAX_DISP_MULTIPLIER,
            max_disp_threshold: consts::MAX_DISP_THRESHOLD,
            drc_penalty: consts::DRC_PENALTY,
        };
        let mut active = vec![0];
        let v = negotiation_iter(&mut cells, &mut active, 0, &mut ctx);
        assert_eq!(active, vec![0, 1], "the bystander joined the active set");
        assert!(v > 0, "and was counted");
    }

    #[test]
    fn history_is_not_bumped_on_a_clean_iteration() {
        // ⚠️ `updateHistoryCosts` is guarded by `totalViolations > 0`. Bumping it on a converged
        // iteration prices up squares nobody is contesting.
        let mut grid = NegGrid::build(4, 1, &|_, _| true);
        let mut cells = vec![sweep_cell("a", 1, 1)];
        grid.add_usage(1, 0, 1, 1, 1);
        let before = grid.at(1, 0).hist_cost;
        let mut ctx = SweepCtx {
            grid: &mut grid,
            window: &|_c, x, y, _g| (-x, 3 - x, vec![y]),
            placeable: &|_, x, _| (0..4).contains(&x),
            drc_violations: &|_, _, _, _| 0,
            supply_vias_ok: &|_, _, _| true,
            fixed_paint: &[],
            row_y: TEST_ROW_Y,
            site_width: TEST_SITE_WIDTH,
            max_disp_multiplier: consts::MAX_DISP_MULTIPLIER,
            max_disp_threshold: consts::MAX_DISP_THRESHOLD,
            drc_penalty: consts::DRC_PENALTY,
        };
        let v = negotiation_iter(&mut cells, &mut vec![0], 0, &mut ctx);
        assert_eq!(v, 0, "nothing is wrong");
        assert_eq!(grid.at(1, 0).hist_cost, before, "so history did not move");
    }

    #[test]
    fn a_cell_on_a_zero_capacity_square_is_illegal() {
        // ⛔ `blockage01`: a hard placement blockage reaches the legality test ONLY through
        // capacity. A scan that tests overuse alone calls this cell legal and never moves it.
        let mut grid = NegGrid::build(4, 1, &|x, _| x >= 2); // sites 0-1 blocked
        let mut cells = vec![sweep_cell("a", 0, 1)];
        grid.add_usage(0, 0, 1, 1, 1);
        assert!(!footprint_is_legal(&cells[0], 0, 0, &grid), "site 0 has capacity 0");
        assert!(footprint_is_legal(&cells[0], 2, 0, &grid), "site 2 does not");

        // ⚠️ And the sweep moves it out, rather than leaving it where it started.
        let mut ctx = SweepCtx {
            grid: &mut grid,
            window: &|_c, x, y, _g| (-x, 3 - x, vec![y]),
            placeable: &|c, x, _| x >= 0 && x + c.width <= 4,
            drc_violations: &|_, _, _, _| 0,
            supply_vias_ok: &|_, _, _| true,
            fixed_paint: &[],
            row_y: TEST_ROW_Y,
            site_width: TEST_SITE_WIDTH,
            max_disp_multiplier: consts::MAX_DISP_MULTIPLIER,
            max_disp_threshold: consts::MAX_DISP_THRESHOLD,
            drc_penalty: consts::DRC_PENALTY,
        };
        negotiation_iter(&mut cells, &mut vec![0], 0, &mut ctx);
        assert!(cells[0].x >= 2, "moved off the blockage, to {}", cells[0].x);
    }

    #[test]
    fn a_sweep_separates_two_overlapping_cells() {
        // 🔑 The end-to-end property the whole engine exists for: two cells on the same site,
        // one sweep, no overlap left.
        let mut grid = NegGrid::build(8, 1, &|_, _| true);
        let mut cells = vec![sweep_cell("a", 2, 2), sweep_cell("b", 2, 2)];
        for c in &cells {
            grid.add_usage(c.x, c.y, c.width, c.height, 1);
        }
        assert!(grid.total_overuse() > 0, "the fixture must start overlapping");

        let mut ctx = sweep_ctx(&mut grid);
        let overuse = negotiation_iter(&mut cells, &mut vec![0, 1], 0, &mut ctx);
        assert_eq!(overuse, 0, "one sweep resolved it: {:?}",
                   cells.iter().map(|c| (c.name.clone(), c.x)).collect::<Vec<_>>());
        assert_ne!(cells[0].x, cells[1].x, "the two cells no longer share a site");
    }

    #[test]
    fn a_cell_can_stay_where_it_is() {
        // ⛔ Ripping up before searching must not stop a cell choosing its own square back.
        let mut grid = NegGrid::build(8, 1, &|_, _| true);
        let mut cells = vec![sweep_cell("solo", 3, 2)];
        grid.add_usage(3, 0, 2, 1, 1);
        let mut ctx = sweep_ctx(&mut grid);
        negotiation_iter(&mut cells, &mut vec![0], 0, &mut ctx);
        assert_eq!(cells[0].x, 3, "an uncontested cell stays at its init position");
        assert_eq!(grid.total_overuse(), 0);
    }

    #[test]
    fn a_fixed_cell_is_never_moved() {
        let mut grid = NegGrid::build(8, 1, &|_, _| true);
        let mut cells = vec![SweepCell { fixed: true, ..sweep_cell("fix", 2, 2) }];
        grid.blockade(2, 0, 2, 1);
        let mut ctx = sweep_ctx(&mut grid);
        negotiation_iter(&mut cells, &mut vec![0], 0, &mut ctx);
        assert_eq!(cells[0].x, 2);
    }

    #[test]
    fn from_the_isolation_point_a_legal_cell_is_left_alone() {
        // ⚠️ iter 0 sweeps everything; iter >= 1 skips cells that are already legal.
        let mut grid = NegGrid::build(8, 1, &|_, _| true);
        let mut cells = vec![sweep_cell("a", 3, 2)];
        grid.add_usage(3, 0, 2, 1, 1);
        let mut ctx = sweep_ctx(&mut grid);
        negotiation_iter(&mut cells, &mut vec![0], consts::ISOLATION_PT, &mut ctx);
        assert_eq!(cells[0].x, 3, "untouched, and its usage was never ripped up");
        assert_eq!(grid.at(3, 0).usage, 1, "usage is intact — the skip happened before rip-up");
    }

    #[test]
    fn a_cell_exactly_between_two_rows_rounds_up() {
        // ⛔ `gridRoundY`'s comparison is `>=`, so a tie goes to the row ABOVE. A "nearest row"
        // search that keeps the first minimum sends it DOWN, and the answers differ by a row.
        //
        // ⚠️ Measured on `row_boundary_filter`: the cell is at y = 7000 with rows at 5600 and
        // 8400 — 1400 either way — and upstream's own log reports it rounding to 8400.
        let row_y = [0, 2800, 5600, 8400, 11200, 14000, 16800];
        let at = |y: i64| init_position(0, y, 0, 0, 380, &row_y, 3, 1, 23, 6).1;
        assert_eq!(at(7000), 3, "the exact tie takes the row above");
        assert_eq!(at(6999), 2, "one dbu below the midpoint still rounds down");
        assert_eq!(at(7001), 3);
        // 🔑 The last entry of `row_y` is the top of the core, not a row: rounding must never
        // return it.
        assert_eq!(at(16800), 5, "clamped to the last real row, not to the core's top edge");
    }

    #[test]
    fn the_clamp_is_in_grid_units_not_dbu() {
        // ⛔ **The units contract of `init_position`, pinned.** `width`/`height` are SITES and
        // ROWS; the clamp is `grid_w - width`, `grid_h - height`. Passing DBU makes both bounds
        // negative, `.max(0)` collapses them to `clamp(0, 0)`, and every cell reports a start of
        // (0, 0) — after which `targetCost` measures displacement from the core's bottom-left
        // corner and drags the design there.
        //
        // ⚠️ Measured on `fragmented_row04` (FreePDK45, site 380, grid 32x4): the DEF places
        // `_277_` at (8360, 5600) and we reported `init_grid [0, 0]`.
        let row_y = [0, 2800, 5600, 8400, 11200];
        let grid_units = init_position(8360, 5600, 3800, 2800, 380, &row_y, 4, 1, 32, 4);
        assert_eq!(grid_units, (12, 1), "site 12 of row 1, which is where the DEF puts it");

        // The same call with the master's DBU footprint — the bug, kept as the witness.
        let dbu = init_position(8360, 5600, 3800, 2800, 380, &row_y, 1520, 2800, 32, 4);
        assert_eq!(dbu, (0, 0), "DBU collapses both clamps: this is what the bug looked like");
    }

    #[test]
    fn the_order_does_not_depend_on_the_input_order() {
        let mk = || vec![k(0, 2, 2, 3), k(4, 1, 1, 1), k(4, 2, 1, 7), k(0, 2, 2, 0)];
        let (mut a, mut b) = (mk(), mk());
        b.reverse();
        sort_by_negotiation_order(&mut a);
        sort_by_negotiation_order(&mut b);
        assert_eq!(a, b, "the sweep order must not depend on how the active set was built");
    }
}

// ── the assembled sweep ──────────────────────────────────────────────────────────────────────

/// A cell as the sweep sees it. Grid units throughout.
#[derive(Debug, Clone)]
pub struct SweepCell {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub init_x: i32,
    pub init_y: i32,
    pub width: i32,
    pub height: i32,
    /// The cell's width in the DPL GRID, `Grid::gridWidth` — `divCeil(width, site_width)`.
    ///
    /// ⛔ **A SECOND width, and it is not the same number as `width`.** `NegCell::width` is
    /// `round(width / site_width)` and drives usage, capacity, cost and `inDie`; `gridWidth` is
    /// `divCeil` and drives the occupancy stamp and every `PlacementDRC` / `checkPixels` test.
    /// They differ by one site for any master whose width is not a whole number of sites.
    ///
    /// ⚠️ Measured on `macro_placed_not_fixed`: a 100000-dbu macro on a 380-dbu site is 263.16
    /// sites — `round` 263, `divCeil` 264. Upstream stamps column 310 and refuses to place a
    /// cell there; we did not stamp it, and put `u3` one site left of the reference's answer.
    ///
    /// 🔑 The HEIGHT has the same split — `gridHeight(master)` against
    /// `gridEndY(gridYToDbu(y) + height)` — but the two agree wherever a master's height matches
    /// the rows it sits on, which is every design in this corpus. Kept as one field, and stated
    /// here because they are still two different questions.
    pub paint_width: i32,
    pub fixed: bool,
}

/// What one `negotiationIter` sweep needs from its surroundings.
pub struct SweepCtx<'a> {
    pub grid: &'a mut NegGrid,
    /// `(dx_lo, dx_hi, rows)` for a cell anchored at `(x, y)`.
    ///
    /// ⚠️ **Takes the grid**, because both halves of `buildSearchWindow` read CAPACITY:
    /// `horizontalWindowBounds`' `openAt` tests the footprint for `capacity == 0`, and
    /// `verticalWindowRows`' `rowUsable` tests it per square. A window built from die bounds
    /// alone cannot see a macro, and so never walks past one.
    #[allow(clippy::type_complexity)]
    pub window: &'a dyn Fn(&SweepCell, i32, i32, &NegGrid) -> (i32, i32, Vec<i32>),
    /// Can this cell's footprint legally sit here, ignoring congestion?
    pub placeable: &'a dyn Fn(&SweepCell, i32, i32) -> bool,
    /// How many of `PlacementDRC`'s four checks a position fails.
    ///
    /// ⚠️ **Takes the grid**, because three of the four rules read neighbouring squares. It is
    /// passed in rather than captured so the sweep can still hold the grid mutably; every call
    /// site reborrows it immutably for the duration of the check.
    ///
    /// 🔑 Called AFTER the cell has been ripped up, so the grid the rules see does not contain
    /// the cell being placed — which is what upstream's `ripUp` (an `erasePixel` on the DPL
    /// grid) arranges before `findBestLocation` runs.
    pub drc_violations: &'a dyn Fn(&SweepCell, i32, i32, &NegGrid) -> i32,
    /// `checkFixedSupplyVias` at a candidate (`-pdn_aware`): `tryLocation` drops a candidate that
    /// fails it right after the fence test, before pricing it.
    pub supply_vias_ok: &'a dyn Fn(&SweepCell, i32, i32) -> bool,
    /// Fixed-cell footprints, repainted into the occupancy map after every re-sync.
    pub fixed_paint: &'a [FixedPaint],
    /// Per-row y origins in DBU, so a row jump can be priced in SITE WIDTHS.
    ///
    /// 🔑 **Upstream caches exactly this** — `row_y_dbu_`, filled in `initFromDb` from
    /// `Grid::gridYToDbu` — and for the reason it states there: `findBestLocation` prices every
    /// position in every active cell's window on every iteration, so the per-row conversion is
    /// hoisted rather than recomputed per candidate. Non-uniform (hybrid) row heights are then
    /// exact rather than assumed equal.
    ///
    /// ⚠️ It carries `row_count + 1` entries, the last being the top of the core rather than a
    /// row — the same shape upstream adopted (*"one extra entry for the core top edge"*). Only
    /// DIFFERENCES are ever taken, so it does not matter that ours is core-relative.
    pub row_y: &'a [i32],
    pub site_width: i32,
    pub max_disp_multiplier: f64,
    pub max_disp_threshold: i64,
    pub drc_penalty: f64,
}

/// `syncAllCellsToDplGrid` — clear every movable cell from the occupancy map, repaint them all,
/// then repaint the FIXED cells last.
///
/// ⛔ **The three passes are not interchangeable and the order is load-bearing.** Erasing and
/// repainting in one pass would let a cell erased later blank a square an earlier cell had just
/// claimed. Repainting fixed cells last is upstream's own fix, with its reason in the source: a
/// movable cell painted over an endcap overwrites the slot, and *that cell's* next `erasePixel`
/// then clears the endcap from the grid, "making `checkOneSiteGap` blind to it".
///
/// 🔑 **Why it is needed at all**: during a sweep, a ripped-up cell blanks squares a co-located
/// cell still occupies (see [`NegPixel::cell`]). Upstream calls this before counting violations
/// so the scan sees the true placement rather than the holes the sweep punched.
pub fn sync_all_cells_to_grid(cells: &[SweepCell], fixed: &[FixedPaint], grid: &mut NegGrid) {
    // ⛔ `paint_width`, not `width` — the occupancy map is the DPL grid's and is measured with
    // `gridWidth`. Painting the re-sync with one width and the sweep with the other leaves a
    // map that disagrees with itself between iterations.
    for (i, c) in cells.iter().enumerate() {
        grid.erase_cell(i, c.x, c.y, c.paint_width, c.height);
    }
    for (i, c) in cells.iter().enumerate() {
        grid.paint_cell(i, c.x, c.y, c.paint_width, c.height);
    }
    for &(idx, x, y, w, h) in fixed {
        grid.paint_cell(idx, x, y, w, h);
    }
}

/// A fixed cell in the occupancy map: `(index, x, y, width, height)` in grid units.
///
/// ⛔ **Fixed cells are carried separately because they are not in the sweep.** They never move,
/// so nothing in `negotiation_iter` would place them — but `PlacementDRC` reads them through
/// `pixel->cell` like any other occupant, and a checker blind to a macro or an endcap approves
/// positions upstream refuses. Upstream keeps them in the same `cells_` vector behind a `fixed`
/// flag; this engine's sweep vector holds movable cells only, so their footprints ride alongside.
pub type FixedPaint = (usize, i32, i32, i32, i32);

/// `negotiationIter` — one rip-up / re-place sweep over the active cells.
///
/// ⛔ **The order is upstream's and each step matters:**
///
/// 1. `sortByNegotiationOrder` — most-overused first;
/// 2. skip fixed cells; **from `ISOLATION_PT` on, skip cells that are already legal**;
/// 3. `ripUp` — remove the cell's usage BEFORE searching, or it blocks itself;
/// 4. `findBestLocation` — wavefronts, cost, `ScanRank` tie-break;
/// 5. `place` — restore usage at the chosen position.
///
/// Returns the grid's total overuse afterwards.
pub fn negotiation_iter(cells: &mut [SweepCell], active: &mut Vec<usize>, iter: i32,
                        ctx: &mut SweepCtx) -> i32
{
    negotiation_iter_stats(cells, active, iter, ctx).violations
}

/// [`negotiation_iter`], with the counts its table row and `totalMoves` read: illegal sites are
/// the overused squares under the active cells, illegal cells those failing `isCellLegal`
/// (bystanders pulled in included), moves the cells swept.
pub fn negotiation_iter_stats(cells: &mut [SweepCell], active: &mut Vec<usize>, iter: i32,
                              ctx: &mut SweepCtx) -> IterStats
{
    // 1. Order the sweep — `sortByNegotiationOrder(activeCells)`, IN PLACE.
    order_active(active, cells, ctx.grid);
    // The sweep walks that order; cells pulled in below join the list, not this pass.
    let order: Vec<usize> = active.clone();

    let drc_penalty = ctx.drc_penalty * (1.0 + iter as f64);
    // ⚠️ **The sweep TRACE, and it is the only instrument that can settle an assignment.** Which
    // cell ends up in which slot is decided by the sweep ORDER and by what `findBestLocation`
    // returns for each cell in turn — neither of which any output artefact records. Upstream
    // prints exactly this line from `negotiationIter` under
    // `set_debug_level DPL negotiation 2`:
    //
    //     Negotiation iter {iter}, cell {name}, moves {n}, best location {x}, {y}
    //
    // ⛔ **The format is upstream's, character for character, so the two traces diff directly.**
    // Reformatting it would mean writing a comparison script that can itself be wrong.
    // `moves` counts cells actually swept (fixed and isolation-skipped cells do not increment
    // it), which is upstream's `moves_count`.
    let tracing = std::env::var_os("DPL_TRACE_NEGOTIATION").is_some();
    // One call's candidates, in `dpl-candidate-trace.py`'s `VYGN|` format (the reference's patched
    // `tryLocation`): `VYGES_DPL_CELL=<inst> VYGES_DPL_ITER=<iter>`.
    let probe_cell = std::env::var("VYGES_DPL_CELL").ok();
    let probe_iter: Option<usize> = std::env::var("VYGES_DPL_ITER").ok().and_then(|v| v.parse().ok());
    let mut moves_count = 0;
    // ⚠️ Hoisted and reused across cells. It held one allocation per cell per iteration, which on
    // a design with thousands of active cells and hundreds of iterations is millions of them for
    // a buffer whose contents are discarded each time.
    let mut cands: Vec<Candidate> = Vec::new();

    for &i in &order {
        if cells[i].fixed {
            continue;
        }
        // 2. ⚠️ The isolation point — from the SECOND iteration a legal cell is left alone.
        if iter >= consts::ISOLATION_PT && cell_is_legal(&cells[i], ctx) {
            continue;
        }
        // 3. ⛔ Rip up FIRST. A cell still counted in `usage` competes with itself for its own
        //    square and the search will refuse to stay put.
        let c = cells[i].clone();
        // ⛔ `ripUp` is `eraseCellFromDplGrid` THEN `addUsage(-1)` — both halves. The occupancy
        // stamp has to go too, or `findBestLocation`'s DRC term sees the cell as still sitting
        // where it was and refuses to put it back there.
        ctx.grid.erase_cell(i, c.x, c.y, c.paint_width, c.height);
        ctx.grid.add_usage(c.x, c.y, c.width, c.height, -1);

        // 4. Enumerate and score.
        let (ilo, ihi, irows) = (ctx.window)(&c, c.init_x, c.init_y, ctx.grid);
        let (clo, chi, crows) = if (c.x, c.y) != (c.init_x, c.init_y) {
            (ctx.window)(&c, c.x, c.y, ctx.grid)
        } else {
            (0, 0, Vec::new())
        };
        let congestion_floor = c.width as f64 * c.height as f64;
        let mut best = (INF_COST, ScanRank { window: 0, row_pos: usize::MAX, dx: i32::MAX },
                        c.x, c.y);
        let probe = probe_cell.as_deref() == Some(c.name.as_str()) && probe_iter == Some(iter as usize);
        let rows_of = |r: &[i32]| r.iter().map(|y| format!("{y},")).collect::<String>();
        if probe {
            eprintln!("VYGN|cell|{}|{}|init={},{}|cur={},{}|w={}|h={}", c.name, iter, c.init_x, c.init_y, c.x, c.y, c.width, c.height);
            eprintln!("VYGN|window|init|lo={ilo}|hi={ihi}|rows={}", rows_of(&irows));
            if (c.x, c.y) != (c.init_x, c.init_y) {
                eprintln!("VYGN|window|curr|lo={clo}|hi={chi}|rows={}", rows_of(&crows));
            }
        }
        let say = |cand: &Candidate, verdict: &str, cost: f64, drc: i64| {
            if probe {
                eprintln!("VYGN|try|{},{}|{},{},{}|{verdict}|cost={}|drc={drc}", cand.x, cand.y, cand.rank.window, cand.rank.row_pos, cand.rank.dx, g17(cost));
            }
        };
        cands.clear();
        enumerate_candidates(
            ctx.row_y, ctx.site_width,
            c.init_x, c.init_y, c.x, c.y, &irows, ilo, ihi, &crows, clo, chi,
            &|d| {
                target_cost_from_disp(d, ctx.max_disp_multiplier, ctx.max_disp_threshold)
                    + congestion_floor
                    > best.0
            },
            &mut cands,
        );
        for &cand in &cands {
            let target = target_cost(ctx.row_y, ctx.site_width,
                                     cand.x, cand.y, c.init_x, c.init_y,
                                     ctx.max_disp_multiplier, ctx.max_disp_threshold);
            // `tryLocation`'s lower-bound prune, FIRST, as upstream orders it: every footprint
            // pixel adds at least 1, so a candidate whose displacement plus that floor already
            // exceeds the incumbent can neither win nor tie.
            if target + congestion_floor > best.0 {
                say(&cand, "prune", target, 0);
                continue;
            }
            if !(ctx.placeable)(&c, cand.x, cand.y) {
                say(&cand, "place", 0.0, 0);
                continue;
            }
            if !(ctx.supply_vias_ok)(&c, cand.x, cand.y) {
                say(&cand, "vias", 0.0, 0);
                continue;
            }
            let mut cost = negotiation_cost(
                footprint_of(&c, cand.x, cand.y, ctx.grid), target, best.0);
            if cost > best.0 || (cost == best.0 && cand.rank >= best.1) {
                say(&cand, "lose", cost, 0);
                continue; // loses, or ties with a losing rank — skip the costly DRC term
            }
            let drc = (ctx.drc_violations)(&c, cand.x, cand.y, ctx.grid);
            cost += drc_penalty * drc as f64;
            say(&cand, "drc", cost, drc as i64);
            let wins = cost < best.0 || (cost == best.0 && cand.rank < best.1);
            say(&cand, if wins { "best" } else { "drc-lose" }, cost, -1);
            if wins {
                best = (cost, cand.rank, cand.x, cand.y);
            }
        }
        if probe {
            eprintln!("VYGN|best|{},{}|cost={}", best.2, best.3, g17(best.0));
        }

        // 5. Place — even if nothing better was found, which restores the cell where it was.
        cells[i].x = best.2;
        cells[i].y = best.3;
        // `place` is `addUsage(+1)` then `syncCellToDplGrid`, which is a `paintPixel`.
        ctx.grid.add_usage(best.2, best.3, c.width, c.height, 1);
        ctx.grid.paint_cell(i, best.2, best.3, c.paint_width, c.height);
        moves_count += 1;
        if tracing {
            eprintln!("Negotiation iter {}, cell {}, moves {}, best location {}, {}",
                      iter, c.name, moves_count, best.2, best.3);
        }
    }

    // 5b. ⛔ **Re-sync before counting.** The sweep above punches holes in the occupancy map:
    // ripping up a cell blanks squares a co-located cell still claims, and every DRC-driven
    // count below reads that map. Upstream puts `syncAllCellsToDplGrid()` exactly here, with
    // the reason in its own comment — "leaving bystander cells invisible to DRC checks".
    sync_all_cells_to_grid(cells, ctx.fixed_paint, ctx.grid);

    // 6. Count what is left. ⛔ **NOT `grid.total_overuse()`.**
    //
    // Upstream sums per-square overuse over the ACTIVE cells' footprints — so a square shared by
    // two active cells is counted twice — and then adds **one per illegal active cell**, where
    // illegal is the full `isCellLegal` including the DRC checks.
    //
    // ⚠️ Returning grid overuse alone made a design whose only fault was a DRC violation report
    // ZERO and converge on the first iteration. Measured on
    // `multi_height_one_site_gap_disallow`: a genuine one-site gap between two cells, one sweep,
    // "converged", gap still there.
    let mut violations = 0;
    let (mut illegal_cells, mut illegal_sites) = (0, 0);
    for &i in active.iter() {
        if cells[i].fixed {
            continue;
        }
        let c = &cells[i];
        for dy in 0..c.height {
            for dx in 0..c.width {
                if let (Ok(gx), Ok(gy)) = (usize::try_from(c.x + dx), usize::try_from(c.y + dy)) {
                    if gx < ctx.grid.width && gy < ctx.grid.height {
                        let overuse = ctx.grid.at(gx, gy).overuse();
                        violations += overuse;
                        if overuse > 0 {
                            illegal_sites += 1;
                        }
                    }
                }
            }
        }
        if !cell_is_legal(c, ctx) {
            violations += 1;
            illegal_cells += 1;
        }
    }

    // 7. ⛔ **Pull in bystanders that a move has just made illegal.** A cell outside the active
    // set can acquire a one-site gap because its neighbour moved; without this it is never
    // revisited and the run converges with the violation in place.
    let in_active: std::collections::HashSet<usize> = active.iter().copied().collect();
    for i in 0..cells.len() {
        if cells[i].fixed || in_active.contains(&i) {
            continue;
        }
        if !cell_is_legal(&cells[i], ctx) {
            active.push(i);
            violations += 1;
            illegal_cells += 1;
        }
    }

    // 8. History, and ⚠️ **only when something is still wrong** — upstream guards the update with
    // `totalViolations > 0`. Bumping history on a converged iteration would price up squares that
    // nobody is contesting.
    //
    // ⛔ **BOTH updates run, in this order**: `updateHistoryCosts` then `updateDrcHistoryCosts`.
    // They price two different faults — an overused square and a DRC-violating POSITION — and a
    // cell can be perfectly un-overlapped and still stuck on a position it must be pushed off.
    if violations > 0 {
        let footprints: Vec<Vec<usize>> = active
            .iter()
            .map(|&i| {
                let c = &cells[i];
                let mut f = Vec::new();
                for dy in 0..c.height {
                    for dx in 0..c.width {
                        let (gx, gy) = (c.x + dx, c.y + dy);
                        if gx >= 0 && gy >= 0
                            && (gx as usize) < ctx.grid.width && (gy as usize) < ctx.grid.height
                        {
                            f.push(gy as usize * ctx.grid.width + gx as usize);
                        }
                    }
                }
                f
            })
            .collect();
        update_history_costs(&mut ctx.grid.pixels, &footprints);

        // `updateDrcHistoryCosts` — bump every square under a cell that is CURRENTLY violating a
        // DRC rule, so the loop builds pressure to move it off that position over iterations.
        //
        // ⛔ **NOT deduped, unlike `updateHistoryCosts` right above it.** That one carries a
        // generation stamp so a square shared by several active cells is bumped once; this one
        // has no such guard, so a square under two DRC-violating cells is bumped TWICE. The
        // asymmetry is upstream's — transcribed, not tidied.
        //
        // ⚠️ **The bump is `drcCount`, not 1** — a position failing two rules gets twice the
        // pressure of one failing a single rule.
        //
        // 🔑 **Counting every cell BEFORE bumping any is equivalent to upstream's interleaved
        // loop, and only because `countDRCViolations` never reads `hist_cost`.** It reads
        // occupancy and capacity, which this block does not touch. Stated here because the
        // rewrite is forced by the borrow checker and would otherwise look like a liberty.
        let drc_footprints: Vec<(Vec<usize>, i32)> = active
            .iter()
            .filter(|&&i| !cells[i].fixed)
            .filter_map(|&i| {
                let c = &cells[i];
                let n = (ctx.drc_violations)(c, c.x, c.y, ctx.grid);
                if n <= 0 {
                    return None;
                }
                let mut f = Vec::new();
                for dy in 0..c.height {
                    for dx in 0..c.width {
                        let (gx, gy) = (c.x + dx, c.y + dy);
                        if gx >= 0 && gy >= 0
                            && (gx as usize) < ctx.grid.width && (gy as usize) < ctx.grid.height
                        {
                            f.push(gy as usize * ctx.grid.width + gx as usize);
                        }
                    }
                }
                Some((f, n))
            })
            .collect();
        update_drc_history_costs(&mut ctx.grid.pixels, &drc_footprints);
        // `sortByNegotiationOrder(activeCells)` again, on the costs just bumped: the order the
        // run's active list is LEFT in — which is the order a stall's `diamondRecovery` visits.
        order_active(active, cells, ctx.grid);
    }
    IterStats { violations, illegal_cells, illegal_sites, moves: moves_count }
}

/// `sortByNegotiationOrder(activeCells)` — the run's active list, sorted IN PLACE.
///
/// ⛔ **In place is behaviour.** Upstream sorts the `activeCells` vector itself, at the head of
/// `negotiationIter` and again after the history update, and whatever reads that vector next sees
/// that order — a stall's `diamondRecovery` among them, whose placements depend on who goes
/// first. Sorting a private copy for the sweep and leaving `active` in index order made
/// `obstruction2`'s recovery visit `_439_` first where upstream visits `_858_`.
pub fn order_active(active: &mut Vec<usize>, cells: &[SweepCell], grid: &NegGrid) {
    let mut keys: Vec<SortKey> = active
        .iter()
        .map(|&i| {
            let c = &cells[i];
            let mut ov = 0;
            for dy in 0..c.height {
                for dx in 0..c.width {
                    if let (Ok(gx), Ok(gy)) = (usize::try_from(c.x + dx), usize::try_from(c.y + dy)) {
                        if gx < grid.width && gy < grid.height {
                            ov += grid.at(gx, gy).overuse();
                        }
                    }
                }
            }
            SortKey { overuse: ov, height: c.height, width: c.width, idx: i }
        })
        .collect();
    sort_by_negotiation_order(&mut keys);
    *active = keys.into_iter().map(|k| k.idx).collect();
}

/// The squares a cell at `(x, y)` would cover, as `(usage, capacity, hist_cost)` — `None` for a
/// square off the grid.
///
/// ⛔ **Lazy, and it must stay lazy.** `findBestLocation` evaluates this for every candidate in
/// the window — hundreds per cell per iteration — so a version that collected into a `Vec`
/// allocated once per candidate. Measured 2026-09-02 on `aes` and `ibex`: with the allocating
/// version neither finished inside a 120-second budget. `negotiationCost` also aborts early once
/// the running cost passes the incumbent, and a lazy iterator means the squares past that point
/// are never even read.
fn footprint_of<'a>(c: &SweepCell, x: i32, y: i32, grid: &'a NegGrid)
    -> impl Iterator<Item = Option<(i32, i32, f64)>> + 'a
{
    let (w, h) = (c.width, c.height);
    (0..h).flat_map(move |dy| (0..w).map(move |dx| (x + dx, y + dy))).map(move |(gx, gy)| {
        if gx < 0 || gy < 0 || gx as usize >= grid.width || gy as usize >= grid.height {
            None
        } else {
            let p = grid.at(gx as usize, gy as usize);
            Some((p.usage, p.capacity, p.hist_cost))
        }
    })
}

fn cell_is_legal(c: &SweepCell, ctx: &SweepCtx) -> bool {
    is_legal_with(c, ctx.placeable, ctx.drc_violations, ctx.grid)
}

/// `isCellLegal` at the cell's current square: `inDie → isValidRow → respectsFence` (`placeable`),
/// then `checkDRC` (no violation counted), then the footprint's capacity and overuse.
fn is_legal_with(c: &SweepCell, placeable: &dyn Fn(&SweepCell, i32, i32) -> bool,
                 drc: &dyn Fn(&SweepCell, i32, i32, &NegGrid) -> i32, grid: &NegGrid) -> bool {
    if !placeable(c, c.x, c.y) || drc(c, c.x, c.y, grid) > 0 {
        return false;
    }
    footprint_is_legal(c, c.x, c.y, grid)
}

/// `isCellLegal`'s FINAL loop: every square of the footprint must have capacity and no overuse.
///
/// ⛔ **`capacity == 0` is how a BLOCKAGE reaches this test.** `Grid::markBlocked` only sets
/// `is_valid = false` on the squares a hard placement blockage covers; `buildGrid` then turns that
/// into `capacity = is_valid ? 1 : 0`. Nothing earlier in `isCellLegal` — not `inDie`, not
/// `isValidRow`, not `getSiteOrientation` — looks at validity, so **without this loop a cell
/// sitting inside a hard blockage reports as perfectly legal**.
///
/// ⚠️ Measured on `blockage01`: the design has a hard blockage over sites 0..15 of every row and
/// an instance the DEF leaves at `(0, 0)`. Our seeding scan tested overuse alone, called the cell
/// legal, never negotiated it, and left it inside the blockage at `3800`; the reference moves it
/// to `9880`, the first site past the blockage.
///
/// 🔑 `overuse()` is `max(0, usage - capacity)` and the cell IS counted in `usage` here, so a
/// cell alone on its own square reads 0.
///
/// ⬜ **Untested, and it cannot be tested from here.** `buildGrid` only ever assigns capacity 0
/// or 1, so `usage - capacity` and `usage - 1` agree on every square this engine can build. The
/// expression is upstream's; a test asserting it would pass either way and prove nothing.
fn footprint_is_legal(c: &SweepCell, x: i32, y: i32, grid: &NegGrid) -> bool {
    footprint_of(c, x, y, grid)
        .all(|sq| matches!(sq, Some((u, cap, _)) if cap > 0 && (u - cap).max(0) == 0))
}

// ── the driver ───────────────────────────────────────────────────────────────────────────────

use crate::grid::Grid;
use crate::place::{Legalized, LogLine, Placed};
use vyges_opendb::Db;

/// Families of behaviour the NEGOTIATION legalizer does not implement.
///
/// ⛔ Reported on every run for the same reason `place::NOT_DONE` is: a legalizer that quietly
/// omits a check reports fewer violations than it earned.
pub const NOT_DONE: &[&str] = &[
    // ✅ Regions are implemented: `initFenceRegions` + `respectsFence` in the snap, the candidate
    // filter and `isCellLegal`, and `groupInitPixels` before capacity is built — all five
    // negotiation region cases exact. ⬜ `canBePlaced`'s group and region tests are transcribed
    // but golden-blind: no case's negotiation reaches `diamondRecovery`.
    // ⬜ `-incremental`: upstream clears `setPlaced(false)` on every movable cell unless it is
    // given. This engine has no per-cell `placed` flag, so the flag would be inert.
    "incremental placement (-incremental)",
];

/// The tunables `detailed_placement` exposes, with upstream's own defaults.
///
/// ⛔ **Defaults transcribed, not chosen.** `Opendp::detailedPlacement` treats a max displacement
/// of `0` as "unset" and substitutes **500 sites / 100 rows**; the window, row and penalty
/// setters are only called when the Tcl passed a value, so their defaults are the
/// `NegotiationLegalizer` member initialisers. A changed default is a changed algorithm, and the
/// oracle prints these back — `DPL-0005` names the displacement caps and `DPL-1103`/`DPL-1104`
/// the window and penalty — so they can be checked against a run rather than trusted.
///
/// ⚠️ **`-disallow_one_site_gaps` is deliberately NOT here.** Upstream deprecated it: both
/// `detailed_placement` and `check_placement` warn (DPL-3 / DPL-4) and then ignore it, because
/// the value is DERIVED — `importDb` sets it from `!odb::hasOneSiteMaster(db_)`. Accepting a flag
/// that cannot change the answer would promise a control this engine does not have.
///
/// ⬜ **`-incremental` is not here either, and that is a gap rather than a decision.** It sets
/// `incremental_` and, when false, clears `setPlaced(false)` on every movable cell before
/// legalizing. This engine does not model a per-cell `placed` flag, so the flag would be inert;
/// it is named in `NOT_DONE` instead of accepted and dropped.
#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub max_displacement_x: i32,
    pub max_displacement_y: i32,
    pub site_search_window: i32,
    pub row_search_window: i32,
    pub drc_penalty: f64,
    pub disable_window_extension: bool,
    /// `detailed_placement -pdn_aware`: keep cells clear of fixed supply vias.
    pub pdn_aware: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            max_displacement_x: 500,
            max_displacement_y: 100,
            site_search_window: consts::SITE_SEARCH_WINDOW,
            row_search_window: consts::ROW_SEARCH_WINDOW,
            drc_penalty: consts::DRC_PENALTY,
            disable_window_extension: false,
            pdn_aware: false,
        }
    }
}

/// `NegotiationLegalizer::legalize` — the DEFAULT detailed-placement path.
///
/// ⚠️ **Default, not the fallback.** `use_diamond_legalizer_` defaults to false and
/// `isUseNegotiationLegalizer()` is its negation, so `diamondDPL` runs only when
/// `-use_diamond_legalizer` is passed — **4 of 67 upstream cases**.
///
/// **The call sequence, upstream's, in order:**
///
/// 1. `initFromDb` — cells enter the model by [`enters_model`]; each gets an
///    [`init_position`] in grid units that never changes afterwards;
/// 2. `buildGrid` — capacity 1 per valid site, `blockade` for fixed cells;
/// 3. seed `addUsage(+1)` for every movable cell where it currently sits;
/// 4. scan for illegal cells; the active set is those plus nothing else — ⚠️ a legal cell is
///    only ever revisited because a neighbour's search moved into it, which shows up as overuse;
/// 5. [`run_negotiation`] — two phases, [`negotiation_iter`] per iteration, history updated
///    after each, diamond recovery on a 3-iteration stall;
/// 6. sync back: grid units → absolute DBU, ⚠️ **orientation from the row landed in**.
///
/// Where `commitNegotiationPosToDpl` writes a cell — **legal or not**.
///
/// ```text
/// const int coreX = cell.x * site_width_;
/// const int coreY = opendp_->grid_->gridYToDbu(GridY{cell.y}).v;
/// cell.node->setLeft(DbuX(coreX));  cell.node->setBottom(DbuY(coreY));
/// ```
///
/// ⛔ **There is no legality guard on that loop.** Every non-fixed cell carrying a node is
/// committed at its GRID position, which is the position it was rounded to on entry by
/// `gridRoundX`/`gridRoundY` — never the raw DBU it arrived with. `updateDbInstLocations` then
/// adds the core origin and writes it to the database.
///
/// 🔑 So a cell the legalizer could not seat still MOVES, by however much the entry snap rounded
/// it. Treating "could not place" as "leave it alone" is a divergence of up to half a site.
///
/// Returns `None` only when the row index has no `row_y` entry, which upstream cannot reach
/// because `cell.y` is clamped into the grid at init.
pub fn committed_position(
    gx: i32, gy: i32, site_width: i32, row_y: &[i32], core: (i32, i32),
) -> Option<(i32, i32)> {
    let ny = *row_y.get(gy.max(0) as usize)?;
    Some((gx * site_width + core.0, ny + core.1))
}

pub fn legalize(db: &Db) -> Result<Legalized, String> {
    legalize_with(db, Options::default())
}

/// [`legalize`] with the tunables `detailed_placement` exposes.
pub fn legalize_with(db: &Db, opts: Options) -> Result<Legalized, String> {
    legalize_padded(db, opts, &Padding::default())
}

/// `set_placement_padding`: opendp's `Padding`, in sites.
///
/// ⛔ **Instance, then master, then global — and only for a PADDED TYPE** (`isPaddedType`: the
/// CORE classes, antenna cells and well taps included; endcaps, spacers, blocks, pads and covers
/// never). It lives in `Opendp`'s memory, not in the database, so a caller that set it must pass
/// it here.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Padding {
    pub global: (i32, i32),
    pub masters: std::collections::BTreeMap<String, (i32, i32)>,
    pub insts: std::collections::BTreeMap<String, (i32, i32)>,
}

impl Padding {
    /// `Padding::padLeft` / `padRight` of one instance.
    pub fn of(&self, inst: &str, master: &str, master_type: &str) -> (i32, i32) {
        if !is_padded_type(master_type) {
            return (0, 0);
        }
        self.insts.get(inst).or_else(|| self.masters.get(master)).copied().unwrap_or(self.global)
    }
}

/// `Padding::isPaddedType`.
pub fn is_padded_type(master_type: &str) -> bool {
    matches!(master_type, "CORE" | "CORE ANTENNACELL" | "CORE FEEDTHRU" | "CORE TIEHIGH" | "CORE TIELOW" | "CORE WELLTAP")
}

/// [`legalize_with`] with `set_placement_padding` in force.
pub fn legalize_padded(db: &Db, opts: Options, padding: &Padding) -> Result<Legalized, String> {
    let mut grid = Grid::build(db)?;
    let core = grid.core;
    let (gw, gh) = (grid.row_site_count as i32, grid.row_count as i32);
    let sw = grid.site_width;

    // `setUpPlacementGroups`, then — "Populate pixel->group for each fence region so
    // diamondRecovery's underlying diamondSearch correctly enforces region constraints" —
    // `groupInitPixels2` + `groupInitPixels`, BEFORE `buildGrid` reads `is_valid` into capacity.
    // ⛔ So a square they invalidate is a BLOCKAGE to negotiation too, not only to recovery.
    let groups = crate::regions::placement_groups(db, core, &crate::network::network_insts(db));
    if !groups.is_empty() {
        crate::regions::group_init_pixels(&mut grid, &groups);
    }
    let grid = grid;

    let mut out = Legalized {
        not_done: NOT_DONE.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    };
    // `legalize`'s opening lines. The displacement caps are Opendp's, after `detailedPlacement`
    // turned a 0 on either axis into the defaults.
    let (cap_x, cap_y) = if opts.max_displacement_x == 0 || opts.max_displacement_y == 0 {
        (500, 100)
    } else {
        (opts.max_displacement_x, opts.max_displacement_y)
    };
    out.log.push(LogLine::info(1103, format!(
        "Negotiation base search window: +/-{} sites horizontally, +/-{} rows vertically ",
        opts.site_search_window, opts.row_search_window)));
    out.log.push(LogLine::report(format!("\tAutomatic search window extension {}.",
        if opts.disable_window_extension { "disabled" } else { "enabled" })));
    if !opts.disable_window_extension {
        out.log.push(LogLine::report(format!(
            "\tSearch window extendable up to the max displacement cap of +/-{cap_x} sites, +/-{cap_y} rows near walls.")));
    }
    out.log.push(LogLine::info(1104, format!("NegotiationLegalizer DRC penalty: {}.", opts.drc_penalty)));
    // `initFromDb`'s closing lines: every cell in the model, fixed ones too, by height in rows.
    let mut heights: std::collections::BTreeMap<i32, usize> = std::collections::BTreeMap::new();

    // 2. The grid. A site is valid where the row model says a cell may sit.
    let valid = |x: usize, y: usize| grid.pixel(x as i64, y as i64).is_some_and(|p| p.is_valid);
    let mut ngrid = NegGrid::build(gw.max(0) as usize, gh.max(0) as usize, &valid);

    // 1. + 3. The cells.
    // Routing levels, shared with the power model (which reads pin geometry on ROUTING layers).
    let levels = {
        let layers = db.layers_with_direction().unwrap_or_default();
        let types: Vec<(String, String)> = layers
            .iter()
            .map(|(n, _)| (n.clone(), db.layer_get_type(n).unwrap_or_default()))
            .collect();
        crate::drc::routing_levels(&types)
    };
    let mut cells: Vec<SweepCell> = Vec::new();
    let mut sites: Vec<String> = Vec::new();
    let mut masters: Vec<String> = Vec::new();
    let mut multi: Vec<bool> = Vec::new();
    // `(SYMMETRY X, Y, R90)` from each movable cell's master, for `checkMasterSym`.
    let mut sym: Vec<(bool, bool, bool)> = Vec::new();
    // ⛔ **The occupancy map needs the fixed cells too.** They are not in the sweep — nothing
    // moves them — but `PlacementDRC` reads every occupant through `pixel->cell`, so leaving
    // them out makes each check blind to exactly the obstacles that matter most.
    let mut fixed_boxes: Vec<(i32, i32, i32, i32)> = Vec::new();
    let mut fixed_types: Vec<String> = Vec::new();
    // Master class per occupant, for the CR/WT/BL/SP pair rules `checkPadding` applies. Movable
    // cells first and the fixed ones after, so an index into this is an index in the map.
    let mut cell_types: Vec<String> = Vec::new();
    // Each occupant's padding, movable first and fixed after — the same index space as the classes.
    let mut cell_pads: Vec<(i32, i32)> = Vec::new();
    let mut fixed_pads: Vec<(i32, i32)> = Vec::new();
    // For `checkEdgeSpacing`: each movable cell's own orientation (the node's, kept where no row
    // site gives one), and each FIXED cell's master and DEF placement, core-relative.
    let mut init_orients: Vec<String> = Vec::new();
    let mut fixed_edge_at: Vec<(String, i32, i32, String)> = Vec::new();
    for name in db.inst_names() {
        let master = db.inst_master(&name);
        let (x, y) = db.inst_location(&name);
        let (w, h) = (db.master_get_width(&master) as i32, db.master_get_height(&master) as i32);
        let mtype = db.master_get_type(&master).unwrap_or_default();
        let status = db.inst_get_placement_status(&name);
        // ⛔ `initFromDb`'s two-test filter, in its order: status NONE, then the master class.
        //
        // ⛔ **Every exclusion is COUNTED and reported.** A filter that drops instances silently
        // is indistinguishable from a design that has none of them — see [`Legalized::filtered_out`].
        if !enters_model(&status, is_core_auto_placeable(&mtype)) {
            *out.filtered_out.entry(format!("{mtype}/{status}")).or_default() += 1;
            continue;
        }
        // ⛔ The STATUS, or a placed BLOCK's forced-fixed network node (#12071). Reading every
        // macro TYPE as an obstacle was wrong; only `BLOCK` exactly is `Node::isBlock`.
        let fixed = negotiation_fixed(&status, mtype == "BLOCK");

        if fixed {
            // ⛔ **`covering` returns HALF-OPEN bounds** — `xhi`/`yhi` are one past the last
            // square, which is why every other caller iterates `ylo..yhi`. Adding 1 here
            // blockaded one row and one column too many for EVERY fixed cell.
            //
            // ⚠️ Measured on `simple07`: the single fixed cell is one row tall, and the extra row
            // made the whole of row 1 above it capacity 0. `_276_` then found `(8, 1)` — the
            // square upstream puts it on, one row up and no sites across — at INF_COST, and
            // walked five sites sideways instead.
            //
            // 🔑 The symptom was a WRONG ROW, not a wrong column, on four cases at once. A
            // blockade that is one row too tall does not look like an off-by-one in the output;
            // it looks like a legalizer that will not move cells vertically.
            let (x0, y0, x1, y1) = grid.covering(x - core.0, y - core.1, w, h);
            // 🔑 **The cell's negotiation footprint is `gridCovering(getBbox(inst))`** (OpenROAD
            // #11856, in the f11b4276 pin): the ORIENTED box (width and height swapped for a
            // 90-degree orientation) at its actual location, covered — not `gridHeight(master)`.
            // Its height is what the height census below counts.
            let (ow, oh) = if swaps_width_height(&db.inst_get_orient(&name)) { (h, w) } else { (w, h) };
            let (bx, by) = (x - core.0, y - core.1);
            let (_, fy0, _, fy1) = grid.covering_rect(bx, by, bx + ow, by + oh);
            let fh = (fy1 - fy0) as i32;
            // ⛔ **Upstream `142cb954632` (at `4155ac3`): the blockade is `visitCellPixels(cell,
            // unpadded)` — the very squares `checkPlacement` tests for overlap.** For a master
            // with OVERLAP obstructions that is the obstruction shapes, not the whole box, and
            // for any other cell it is `gridCovering`, so an off-grid fixed cell's partly covered
            // edge squares are blocked too. Before it, the blockade was the negotiation footprint
            // (`gridX`/`gridRoundY` origin, rounded width), which is not what the grid checks.
            // `obstruction2` (a macro whose OVERLAP shapes leave its box partly open) converges
            // at iteration 0 by this rule and stalled at 467 violations without it.
            for (x0, y0, x1, y1) in crate::fillers::cell_pixel_rects(db, &grid, &name)? {
                ngrid.blockade(x0 as i32, y0 as i32, (x1 - x0) as i32, (y1 - y0) as i32);
            }
            *heights.entry(fh).or_default() += 1;
            // ⚠️ The occupancy stamp keeps `covering`'s footprint: `paintPixel(node)` is
            // `gridX(cell)`, `gridSnapDownY(cell)` and `gridWidth`, read off the node's own DBU
            // position, which for a fixed cell is where the DEF put it.
            fixed_boxes.push((x0 as i32, y0 as i32, (x1 - x0) as i32, (y1 - y0) as i32));
            fixed_types.push(mtype.clone());
            fixed_pads.push(padding.of(&name, &master, &mtype));
            fixed_edge_at.push((master.clone(), x - core.0, y - core.1, db.inst_get_orient(&name)));
            continue;
        }
        // ⛔ **`init_position` wants the footprint in GRID UNITS, not DBU**, because its clamp is
        // `grid_w - width` and `grid_h - height`. Passing the master's DBU width and height makes
        // both clamps negative, `.max(0)` turns them into `clamp(0, 0)`, and EVERY cell starts at
        // site 0 of row 0 — which then makes `targetCost` pull the whole design to the core's
        // bottom-left corner. Measured on `fragmented_row04`: the cell reported `init_grid
        // [0, 0]` for an instance the DEF places at (8360, 5600), and landed at site 0.
        let cw = cell_width_in_sites(w as i64, sw as i64);
        // ⛔ From the MASTER, not from where the cell sits. See `Grid::grid_height`.
        let ch = grid.grid_height(h, db.row_pattern(&db.master_get_site(&master))
                                          .map_or(0, |p| p.len()));
        let (gx, gy) = init_position(
            x as i64, y as i64, core.0 as i64, core.1 as i64, sw as i64,
            &grid.row_y, cw, ch, gw, gh,
        );
        // ⛔ **The snap, and it happens BEFORE the seeding.** `gridX`/`gridRoundY` do not ask
        // whether a site exists where they land, so a cell in a sparse or fragmented row rounds
        // onto invalid pixels. Upstream moves it to the nearest valid site and moves `init_x` /
        // `init_y` with it — see [`snap_to_valid_site`]. Seeding first and snapping after would
        // leave usage at the unreachable square.
        // ⛔ **The snap does NOT happen here — see the `initialSnap` pass after this loop.** It
        // needs every fixed cell blockaded first, and inside this loop only the fixed cells seen
        // so far are.
        // ⛔ Seeded where the cell IS — but NOT yet: see the usage pass below. `init_x/init_y`
        // are this point and never move again; `targetCost` measures displacement from them for
        // the whole run.
        *heights.entry(ch).or_default() += 1;
        cells.push(SweepCell {
            name: name.clone(), x: gx, y: gy, init_x: gx, init_y: gy,
            width: cw, height: ch,
            paint_width: grid_width_in_sites(w as i64, sw as i64),
            fixed: false,
        });
        sites.push(db.master_get_site(&master));
        masters.push(master.clone());
        // `node->getMaster()->isMultiRow()`, set from `Grid::isMultiHeight` in `createNetwork`.
        multi.push(grid.is_multi_height(h, db.row_pattern(&db.master_get_site(&master))
                                             .map_or(0, |p| p.len())));
        init_orients.push(db.inst_get_orient(&name));
        cell_types.push(mtype.clone());
        cell_pads.push(padding.of(&name, &master, &mtype));
        sym.push((
            db.master_get_symmetry_x(&master),
            db.master_get_symmetry_y(&master),
            db.master_get_symmetry_r90(&master),
        ));
    }

    out.log.push(LogLine::info(392, format!(
        "Negotiation cell height distribution ({} unique row-count(s)):", heights.len())));
    for (h, n) in &heights {
        out.log.push(LogLine::info(393, format!("  height {h} row(s): {n} cells")));
    }

    // ⛔ **Seed movable usage only after EVERY fixed cell has been blockaded**, because
    // `buildGrid` ASSIGNS `usage = 1` over a fixed footprint rather than incrementing it. A
    // single loop that interleaves the two in DEF order wipes the usage of any movable cell that
    // happened to be read before a fixed cell overlapping it.
    //
    // 🔑 **This is upstream's call sequence, and the sequence is the behaviour.** `legalize` runs
    // `buildGrid()` — which blockades every fixed cell — to completion, and only then loops
    // `addUsage(i, 1)` over the movable ones. Reading the two functions and not their order gives
    // exactly this bug: both halves correct, applied in the wrong sequence.
    //
    // ⚠️ Measured on `gcd`, whose DEF interleaves 255 FIXED components with the movable ones:
    // `_388_` scored an overuse of 17 where upstream scores at least 19, which put it ninth in
    // the sweep instead of seventh. Usage feeds the sort key, the cost, the violation count and
    // the history — the wrong seed is wrong for all four.
    // ⛔ **`initialSnap` — its OWN pass, after every fixed cell is blockaded and before usage is
    // seeded.** Upstream `fd9fad253e` promoted it out of `initFromDb` into `initialSnap()` and
    // says why at the call site:
    //
    // > Must run after buildGrid()/initFenceRegions() so it can see fixed-cell blockages and
    // > fence regions.
    //
    // ⛔ **We ran it INSIDE the instance loop, so it saw only the blockages of fixed cells that
    // happened to come earlier in DEF order** — a correct function called on the wrong inputs,
    // which is the call-sequence half of the transcription and the half a pure unit test cannot
    // see. Measured on `simple05`: upstream logs *"Instance '_283_' has an invalid initial
    // position at dbu (31040, 28000)"* and snaps it; ours snapped NOTHING on that design.
    //
    // ⛔ **And the predicate is CAPACITY, not "a site exists".** Upstream's `placeable` fails on
    // `gridAt(gx, gy).capacity == 0`, which is *"no site OR a fixed blockage"* — that is the
    // *"available space"* of `fd9fad253e`'s title. Testing `Grid::is_valid` alone asks only
    // whether the site exists, so a cell sitting squarely on a macro read as legal and was never
    // snapped.
    //
    // ℹ️ It deliberately ignores row legality, movable overlap and padding: negotiation handles
    // all three. And it does not read usage — which is why the seeding below comes after.
    // `initFenceRegions` — after `buildGrid`, before `initialSnap`, as `legalize` orders them.
    let fences = {
        let names: Vec<String> = cells.iter().map(|c| c.name.clone()).collect();
        crate::regions::Fences::build(db, &grid, &names)
    };
    let trace_snap = std::env::var_os("DPL_TRACE_SNAP").is_some();
    // `opendp_->disallow_one_site_gaps_` (derived in `importDb`, see the DRC term below)
    let snap_gaps_disallowed = !db.has_one_site_master();
    for c in cells.iter_mut() {
        let (cw, ch) = (c.width, c.height);
        let name = c.name.clone();
        let snapped = snap_to_valid_site(
            c.init_x, c.init_y, cw, ch, gw, gh, sw as i64, &grid.row_y,
            &|x, y| {
                if x < 0 || y < 0 || x + cw > gw || y + ch > gh {
                    return false;
                }
                (0..ch).all(|dy| (0..cw).all(|dx| {
                    ngrid.capacity_at(x + dx, y + dy) != 0
                })) && fences.respects(&name, x, y, cw, ch)
                    && !one_site_gap_to_fixed(snap_gaps_disallowed, x, y, cw, ch, &|gx, gy| ngrid.occupied_at(gx, gy))
            },
        );
        if let Some((nx, ny)) = snapped {
            if trace_snap {
                eprintln!("snap {}: ({}, {}) -> ({nx}, {ny})", c.name, c.init_x, c.init_y);
            }
            // ⛔ `init_x`/`init_y` move WITH the cell: they are what `targetCost` measures
            // displacement from for the whole run, so a snapped cell is negotiated from its new
            // home rather than pulled back toward a position it could never have occupied.
            c.init_x = nx;
            c.init_y = ny;
            c.x = nx;
            c.y = ny;
        }
    }

    for c in &cells {
        ngrid.add_usage(c.x, c.y, c.width, c.height, 1);
    }

    // Indices past the movable cells, so `pixel->cell` names exactly one occupant either way.
    let fixed_paint: Vec<FixedPaint> = fixed_boxes
        .iter()
        .enumerate()
        .map(|(k, &(x, y, w, h))| (cells.len() + k, x, y, w, h))
        .collect();
    let classes: Vec<crate::drc::Class> = cell_types
        .iter()
        .chain(fixed_types.iter())
        .map(|t| crate::drc::classify(t))
        .collect();
    ngrid.pads = cell_pads.iter().chain(fixed_pads.iter()).copied().collect();
    // `syncAllCellsToDplGrid` — the seeding call `legalize` makes right after `addUsage`, before
    // the first legality scan. ⛔ Without it the map is empty and every DRC check passes
    // vacuously on the first pass.
    sync_all_cells_to_grid(&cells, &fixed_paint, &mut ngrid);

    // The closures the sweep needs, bound to this database.
    //
    // ⚠️ `row_has_sites_` is "some square in this row has capacity", which is the NegGrid's
    // question, not "a pixel exists there".
    //
    // 🔑 Snapshotted rather than queried: `buildGrid` fixes capacity and the sweep only ever
    // changes USAGE, so this cannot go stale — and a closure holding the grid would stop the
    // sweep borrowing it mutably.
    let row_has_sites: Vec<bool> = (0..gh).map(|r| ngrid.row_has_sites(r)).collect();
    let row_has = |r: i32| r >= 0 && (r as usize) < row_has_sites.len()
                           && row_has_sites[r as usize];
    // ⚠️ Geometry is copied out so the closures below do not borrow `cells` — the sweep needs it
    // mutably. The dimensions never change during a run, so the copy cannot go stale.
    let dims: Vec<(i32, i32)> = cells.iter().map(|c| (c.width, c.height)).collect();
    // ⛔ **The DPL grid's footprint, and it is a DIFFERENT one.** `dims` is the negotiation
    // model's (`round` width) and answers usage, capacity, cost and `inDie`; this is
    // `Grid::gridWidth`'s (`divCeil`) and answers the occupancy stamp, `checkPadding`,
    // `checkOneSiteGap` and `checkPixels`. Handing either question the other's footprint is a
    // one-site error on every master whose width is not a whole number of sites.
    let dpl_dims: Vec<(i32, i32)> = cells.iter().map(|c| (c.paint_width, c.height)).collect();
    let power = PowerModel::build(db, &grid, &levels);

    // `isValidRow`, transcribed. ⛔ **The site map is consulted at the BOTTOM ROW and at the
    // cell's own x — once, not over the footprint.** Upstream calls
    // `getSiteOrientation(gridX, rowIdx, site)` with exactly those two coordinates; the rows
    // above only have to have SOME sites, and the columns to the right are not asked at all.
    //
    // 🔑 That is not a gap in upstream, because full-footprint validity arrives by another
    // route: `buildGrid` sets `capacity = is_valid ? 1 : 0` and `isCellLegal`'s final loop
    // rejects any square with `capacity == 0`. Site identity and square usability are two
    // different questions and upstream asks them in two different places.
    //
    // ⛔ Requiring the SITE at every square — which this did until 2026-09-02 — refuses cells
    // upstream accepts, because a `dbRow` registers its site only at the grid row of its ORIGIN.
    // A double-height row at y = 11200 puts `DoubleHeightSite` on grid row 4 and nothing on row
    // 5, so a 2-row cell seated there failed the second row and was dropped.
    // ⚠️ Measured on `multi_height_one_site_gap_disallow`: 2 of its 3 cells were reported as
    // failures and left untouched at their input positions.
    let site_ok = |i: usize, x: i32, y: i32| -> bool {
        let (cw, ch) = dims[i];
        // `rowIdx < 0 || rowIdx + cell.height > grid_h_`, plus our horizontal bound.
        if x < 0 || y < 0 || y + ch > gh || x + cw > gw {
            return false;
        }
        // Every row the cell spans must have sites.
        if !(0..ch).all(|dy| row_has(y + dy)) {
            return false;
        }
        // ⛔ **The whole site test is under `if (site != nullptr)`.** A master with no LEF
        // `SITE` — a macro, typically — is asked NEITHER which site the row offers NOR which
        // orientation it may take; upstream skips straight past both. Demanding a site match of
        // a siteless master refuses it everywhere on the die, which reads as a legalizer that
        // cannot place macros rather than as a missing guard.
        if !sites[i].is_empty() {
            // The bottom row must OFFER this cell's site, at this x. Upstream tests
            // `getSiteOrientation(...)` for a value and refuses the row when it has none —
            // the site being absent and the row being wrong are one question here.
            let Some(orient) = grid.site_orient_at(x as i64, y as i64, &sites[i]) else {
                return false;
            };
            // `checkMasterSym` — the master must be ALLOWED to take this row's orientation.
            if !check_master_sym(sym[i].0, sym[i].1, sym[i].2, &orient) {
                return false;
            }
        }
        // ⚠️ The power test is last: it is the expensive one, and upstream reaches it only for a
        // multi-row master.
        !multi[i] || power.compatible(&masters[i], y, ch)
    };

    // `checkDRC`'s one-site-gap term, from OCCUPANCY alone.
    //
    // ⛔ **`disallow_one_site_gaps_` is DERIVED**: `importDb` sets it to
    // `!odb::hasOneSiteMaster(db_)`. Where a one-site-wide master exists the gap is fillable and
    // upstream does not apply the rule at all.
    //
    // 🔑 `checkOneSiteGap` asks only whether a square holds A cell, never WHICH — but it asks
    // that of `pixel->cell`, not of usage, and the two disagree on a shared square. See
    // [`NegPixel::cell`].
    //
    // ✅ All four of `PlacementDRC`'s rules are wired: this one, `checkPadding`, `checkEdgeSpacing`
    // and `checkBlockedLayers` (below).
    let one_site_gaps_disallowed = !db.has_one_site_master();

    // `checkEdgeSpacing` — LEF58 cell-edge spacing (`makeCellEdgeSpacingTable` + `addMaster`'s edge
    // list). ⛔ An EMPTY table skips the check outright, as upstream's `hasCellEdgeSpacingTable`
    // does, so a technology without the rules is untouched by it.
    let edge_table = crate::drc::EdgeSpacingTable::build(&db.tech_cell_edge_spacing().unwrap_or_default());
    let mut master_edge_list: std::collections::HashMap<String, (crate::drc::EdgeBox, Vec<(usize, crate::drc::EdgeBox)>)> =
        std::collections::HashMap::new();
    // DPL-1282/1283 (OpenROAD #12448): the CELLROW unit per library, inferred while masters are
    // read; upstream warns from `importDb`, ahead of everything the legalizer logs.
    let mut cell_row_units = crate::drc::CellRowUnits::default();
    let mut cell_row_warnings: Vec<(u16, String)> = Vec::new();
    if !edge_table.is_empty() {
        for m in masters.iter().chain(fixed_edge_at.iter().map(|f| &f.0)) {
            if master_edge_list.contains_key(m) {
                continue;
            }
            let b = db.master_placement_boundary(m).unwrap_or_default();
            let bbox = if b.len() == 4 { (b[0], b[1], b[2], b[3]) } else { (0, 0, 0, 0) };
            let spacer = crate::drc::is_core_spacer(&db.master_get_type(m).unwrap_or_default());
            let rows = if spacer { 1 } else { cell_row_units.rows(db, &grid, m, bbox.3 - bbox.1, &mut cell_row_warnings) };
            let lef = db.master_edge_types(m).unwrap_or_default();
            master_edge_list.insert(m.clone(), (bbox, crate::drc::master_edges(bbox, &lef, rows, &edge_table, spacer)));
        }
    }
    // Ahead of every line `legalize` itself logs: they belong to the `importDb` before it.
    out.log.splice(0..0, cell_row_warnings.into_iter()
        .map(|(code, text)| LogLine { level: "WARNING", code, text, quiet: false }));
    let n_movable = masters.len();
    // An occupant's edges where it now sits: a movable cell at its painted square, oriented by the
    // row's site there (`syncCellToDplGrid`), else by its own; a fixed cell where the DEF put it.
    let placed_edges = |o: usize, g: &NegGrid| -> Vec<(usize, crate::drc::EdgeBox)> {
        let (master, x, y, orient) = if o < n_movable {
            let Some(Some((gx, gy))) = g.at.get(o).copied() else { return Vec::new() };
            let orient = grid.site_orient_at(gx as i64, gy as i64, &sites[o]).unwrap_or_else(|| init_orients[o].clone());
            (&masters[o], gx * sw, grid.row_y.get(gy as usize).copied().unwrap_or(0), orient)
        } else {
            let Some(f) = fixed_edge_at.get(o - n_movable) else { return Vec::new() };
            (&f.0, f.1, f.2, f.3.clone())
        };
        let Some((bbox, edges)) = master_edge_list.get(master) else { return Vec::new() };
        edges.iter().map(|&(t, e)| (t, crate::drc::transform_edge_rect(e, *bbox, &orient, x, y))).collect()
    };
    let edge_ok = |i: usize, x: i32, y: i32, g: &NegGrid| -> bool {
        if edge_table.is_empty() {
            return true;
        }
        let Some((bbox, edges)) = master_edge_list.get(&masters[i]) else { return true };
        // `targetOrient` — the row's site orientation there, else the cell's own.
        let orient = grid.site_orient_at(x as i64, y as i64, &sites[i]).unwrap_or_else(|| init_orients[i].clone());
        let (xr, yr) = (x * sw, grid.row_y.get(y as usize).copied().unwrap_or(0));
        let mine: Vec<(usize, crate::drc::EdgeBox)> =
            edges.iter().map(|&(t, e)| (t, crate::drc::transform_edge_rect(e, *bbox, &orient, xr, yr))).collect();
        let row_y = &grid.row_y;
        crate::drc::check_edge_spacing(
            &edge_table, i, &mine,
            &|v| v / sw,
            &|v| (f64::from(v) / f64::from(sw)).ceil() as i32,
            &|v| row_y.iter().position(|&ry| ry >= v).unwrap_or(row_y.len()) as i32,
            &|px, py| {
                if px < 0 || py < 0 || px as usize >= g.width || py as usize >= g.height {
                    None
                } else {
                    g.occupant(px, py)
                }
            },
            &|o| placed_edges(o, g),
        )
    };
    // `checkBlockedLayers` — the DPL grid's `blocked_layers` (vertical M2/M3 special straps) under
    // the cell's DPL footprint, against `Node::getUsedLayers` (each pin level and the one above).
    // It reads the STATIC mask, not occupancy, so it needs no `NegGrid`.
    let used_layers: Vec<u32> = masters.iter().map(|m| {
        crate::drc::used_layers(db.master_pin_boxes(m).unwrap_or_default().into_iter()
            .filter_map(|(ln, ..)| levels.get(&db.layer_name_by_number(ln)).copied()))
    }).collect();
    // ... and the via-metal pin stage (`fb9d98e5fe`): each master's pin shapes placed at the
    // candidate in `targetOrient` — the same orientation `edge_ok` takes — against the grid's
    // grown via / patch metal.
    let mut pin_models = crate::viametal::PinModels::new(&levels);
    let pin_model: Vec<std::rc::Rc<crate::viametal::PinModel>> = masters.iter().map(|m| pin_models.of(db, m)).collect();
    // Each movable cell's net per terminal: a pin may touch its own net's power metal.
    let pin_nets: Vec<Vec<String>> = (0..masters.len()).map(|i| pin_model[i].nets_of(db, &cells[i].name)).collect();
    let blocked_ok = |i: usize, x: i32, y: i32| -> bool {
        let (cw, ch) = dpl_dims[i];
        let orient = grid.site_orient_at(x as i64, y as i64, &sites[i]).unwrap_or_else(|| init_orients[i].clone());
        pin_model[i].check(&grid, used_layers[i], x, x + cw, y, y + ch, &orient, &pin_nets[i])
    };
    // `checkFixedSupplyVias` (`-pdn_aware`, upstream PR 11120): `initGrid(pdn_aware_)` builds the
    // model; without the flag it is cleared and the check passes everywhere.
    let supply = if opts.pdn_aware { crate::supplyvias::FixedSupplyVias::build(db, &grid) } else { None };
    // Names by value: `cells` moves into the run below, and the check outlives that.
    let supply_names: Vec<String> = cells.iter().map(|c| c.name.clone()).collect();
    let supply_nets: Vec<Vec<String>> = match &supply {
        Some(s) => (0..masters.len()).map(|i| s.nets_of(db, &supply_names[i], &masters[i])).collect(),
        None => Vec::new(),
    };
    let supply_ok = |i: usize, x: i32, y: i32| -> bool {
        let Some(s) = &supply else { return true };
        let orient = grid.site_orient_at(x as i64, y as i64, &sites[i]).unwrap_or_else(|| init_orients[i].clone());
        s.check(&supply_names[i], &masters[i], &supply_nets[i], x, y, &orient)
    };
    let gap_ok = |i: usize, x: i32, y: i32, g: &NegGrid| -> bool {
        // `checkOneSiteGap` measures the cell with `grid_->gridWidth(cell)`.
        let (cw, ch) = dpl_dims[i];
        crate::drc::check_one_site_gap(
            one_site_gaps_disallowed, x, x + cw, y, y + ch,
            crate::drc::EdgeReading::OffGridIsOccupied,
            &|px, py| {
                if px < 0 || py < 0 || px as usize >= g.width || py as usize >= g.height {
                    None // off the grid
                } else {
                    // ⛔ **`pixel->cell`, not `usage > 0`.** `checkOneSiteGap`'s `isAbutted` and
                    // `cellAtSite` both test the occupancy slot, and the two answers diverge on
                    // a shared square: rip-up clears the slot while `usage` still counts the
                    // co-located cell. Reading usage reports an abutment upstream does not see.
                    Some(g.occupant(px, py).is_some())
                }
            })
    };

    // `checkPadding` — and ⛔ **it is upstream's OVERLAP check, not merely a spacing one.** With
    // no padding set it still walks the footprint and fails on `hasPaddingConflict(cell,
    // pixel->cell)`: two CORE cells are `P` in the class matrix, so one sitting on another is a
    // violation worth `drc_penalty` in `findBestLocation`.
    //
    // 🔑 **That penalty is what separates a contested square from a free one**, because the
    // congestion term alone cannot. On `hybrid_cells` a cell one site away from an occupied
    // square costs `1 + h*(1+1)/1 = 3` there and `2 + h*(0+1)/1 = 3` on the free square — an
    // exact tie at `h = 1`, which the scan rank then breaks toward the NEARER, occupied one.
    // Upstream adds `5 * 1` to the occupied candidate and takes the free one.
    // ⚠️ Measured against upstream on three cut-down variants of that design: with the square
    // free the reference picks it, and with either a single- or a double-height cell on it the
    // reference steps one site over.
    //
    // ⛔ With `set_placement_padding` the scan is WIDENED by the cell's own padding, and a square
    // another cell's padding reserves conflicts just as its footprint does (`padding_reserved_by`).
    let pad_ok = |i: usize, x: i32, y: i32, g: &NegGrid| -> bool {
        // `checkPadding` walks `x - left .. x + grid_->gridWidth(cell) + right`.
        let (cw, ch) = dpl_dims[i];
        let (left, right) = g.pad(i);
        crate::drc::check_padding(
            x, x + cw, y, y + ch, left, right, classes[i],
            &|px, py| {
                if px < 0 || py < 0 || px as usize >= g.width || py as usize >= g.height {
                    return None; // off the grid — the core edge, skipped rather than failed
                }
                Some((g.occupant(px, py).map(|o| (classes[o], o == i)), g.reserver(px, py).map(|o| (classes[o], o == i))))
            })
    };

    // ── `isCellLegal`'s parts, defined ONCE ─────────────────────────────────────────────────
    //
    // ⛔ The seeding scan below and the sweep's `cell_is_legal` both evaluate them through
    // [`is_legal_with`]. The seeding used to be a hand-copy of the test, and went stale twice: the
    // fence and blocked-layer clauses reached the sweep and not the seeding.
    let names: Vec<String> = cells.iter().map(|c| c.name.clone()).collect();
    let by_name: std::collections::HashMap<&str, usize> =
        names.iter().enumerate().map(|(i, n)| (n.as_str(), i)).collect();
    // `inDie → isValidRow → respectsFence`, the filter `tryLocation` and `isCellLegal` share.
    let placeable = |c: &SweepCell, x: i32, y: i32| {
        site_ok(by_name[c.name.as_str()], x, y) && fences.respects(&c.name, x, y, c.width, c.height)
    };
    // `countDRCViolations` — all four of upstream's terms. ⚠️ A cost function missing a term
    // does not fail; it quietly prefers different locations, which is why blocked layers
    // (wired 2026-09-22, once the mask was built as `markBlocked` builds it) mattered.
    let drc = |c: &SweepCell, x: i32, y: i32, g: &NegGrid| -> i32 {
        let i = by_name[c.name.as_str()];
        let mut count = 0;
        // `countDRCViolations`, in upstream's order: edge spacing, padding, blocked layers,
        // one-site gaps.
        if !edge_ok(i, x, y, g) {
            count += 1;
        }
        if !pad_ok(i, x, y, g) {
            count += 1;
        }
        if !blocked_ok(i, x, y) {
            count += 1;
        }
        if !gap_ok(i, x, y, g) {
            count += 1;
        }
        // `include_fixed_supply_vias` (the default): legality and the history bump count it;
        // `findBestLocation` rejects such a candidate before pricing it, so there it adds 0.
        if !supply_ok(i, x, y) {
            count += 1;
        }
        count
    };
    let supply_ok_cell = |c: &SweepCell, x: i32, y: i32| supply_ok(by_name[c.name.as_str()], x, y);

    // 4. Who starts illegal.
    //
    // ⛔ Upstream's seeding scan is `isCellLegal`, which CALLS `checkDRC`. Leaving the DRC out
    // here would seed a cell that violates a placement rule as already legal, and the sweep would
    // never look at it again.
    let mut illegal: Vec<usize> = Vec::new();
    for i in 0..cells.len() {
        let c = &cells[i];
        // ⛔ The SAME footprint test the sweep's isolation skip uses — capacity AND overuse.
        // Testing overuse alone here let a cell inside a hard blockage seed as legal.
        //
        // ⛔ `isCellLegal` itself, through the SAME parts the sweep uses. A cell whose only fault
        // was a power strap over it once seeded as legal here and was never moved
        // (`dpl-witness.py legalize_off_m2_strap`: the reference moves it one site).
        if !is_legal_with(c, &placeable, &drc, &ngrid) {
            illegal.push(i);
        }
    }
    // `DPL-0502` is printed by the first supply-via check that meets an unconnected supply pin,
    // which on the reference is this seeding scan, after the height distribution.
    let drain_supply = |log: &mut Vec<LogLine>| {
        for text in supply.as_ref().map(|s| s.take_warnings()).unwrap_or_default() {
            log.push(LogLine { level: "WARNING", code: 502, text, quiet: false });
        }
    };
    drain_supply(&mut out.log);

    // ⛔ **The active set is the illegal cells PLUS every movable cell inside their search
    // windows** — upstream's comment: "so the loop can create space organically". A run that
    // negotiates only the illegal cells has nowhere to push their neighbours to, and a cell
    // wedged between two legal ones simply never finds a site.
    //
    // 🔑 Seeded ONCE, before the phases; the set does not grow afterwards.
    //
    // ⚠️ Upstream buckets movable cells by row and binary-searches the x-range so the cost is
    // proportional to what is actually inside the windows, not to the design size. Transcribed,
    // because on a design where most cells are legal a linear scan per seed is the difference
    // between seconds and minutes.
    let active = {
        let mut set: std::collections::BTreeSet<usize> = illegal.iter().copied().collect();
        let mut buckets: Vec<Vec<(i32, usize)>> = vec![Vec::new(); gh.max(0) as usize];
        for (i, c) in cells.iter().enumerate() {
            if c.fixed || c.y < 0 || c.y >= gh || set.contains(&i) {
                continue;
            }
            buckets[c.y as usize].push((c.x, i));
        }
        for b in &mut buckets {
            b.sort_unstable();
        }
        for &idx in &illegal {
            let seed = &cells[idx];
            let site_window = effective_site_window(
                opts.site_search_window, seed.width, opts.max_displacement_x,
                !opts.disable_window_extension);
            let row_cap = effective_row_cap(opts.row_search_window, seed.height,
                                            opts.max_displacement_y,
                                            !opts.disable_window_extension);
            let (xlo, xhi) = (seed.x - site_window, seed.x + seed.width + site_window);
            let ylo = (seed.y - row_cap).max(0);
            let yhi = (seed.y + seed.height + row_cap).min(gh - 1);
            for yy in ylo..=yhi {
                for &(bx, bi) in &buckets[yy as usize] {
                    if bx > xhi {
                        break; // sorted by x — nothing further can be in range
                    }
                    if bx >= xlo {
                        set.insert(bi);
                    }
                }
            }
        }
        // ⚠️ A `BTreeSet`, where upstream uses an `unordered_set`. The ORDER out of it does not
        // matter — `sortByNegotiationOrder` re-sorts the vector every iteration with a trailing
        // index tie-break — but a deterministic one costs nothing and makes a trace comparable.
        set.into_iter().collect::<Vec<usize>>()
    };

    // 5. Run it. ⚠️ The window is rebuilt per candidate anchor, as upstream does — hoisting it
    //    out of the loop would freeze the reach at the cell's start position.
    // `ngrid = run.grid` hands the grid back after the run; nothing reads it afterwards.
    // `getIllegalNodes` after the run: every non-fixed cell still illegal, in cell order.
    let mut illegal_after: Vec<usize> = Vec::new();
    #[allow(unused_assignments)]
    let outcome = if active.is_empty() {
        Outcome::Converged { phase: 1, iter: 0 }
    } else {
        let window = |c: &SweepCell, x: i32, y: i32, g: &NegGrid| -> (i32, i32, Vec<i32>) {
            let i = by_name[c.name.as_str()];
            let (cw, ch) = (c.width, c.height);
            let cap_at = |px: i32, py: i32| -> i32 {
                if px < 0 || py < 0 || px as usize >= g.width || py as usize >= g.height {
                    return 0;
                }
                g.at(px as usize, py as usize).capacity
            };
            // `offDie` — upstream's `inDie(target_x, target_y, width, height)`, negated: the
            // whole FOOTPRINT must fit, not just the origin.
            let off_die = |px: i32| !(px >= 0 && y >= 0 && px + cw <= gw && y + ch <= gh);
            // ⛔ **`openAt` tests CAPACITY over the footprint, not die bounds.** Upstream's own
            // comment: "fixed cells, macros and row-less gaps all have capacity == 0". A walk
            // that calls every on-die square open spends its whole budget inside a macro and
            // stops there, so the window never reaches the free sites on the far side.
            //
            // ⚠️ Measured on `cell_on_block1`: a 264-site macro with four cells sitting on it.
            // Upstream walks 80 blocked steps — blocked steps cost no budget — and finds the
            // first open site past the macro's right edge; ours reached 20 sites and gave up,
            // leaving the cell where it was, on the blockage.
            let open_at = |px: i32| (0..ch).all(|dy| (0..cw).all(|dx| cap_at(px + dx, y + dy) > 0));
            let w = build_search_window(
                x, y,
                opts.site_search_window, opts.row_search_window,
                c.width,
                opts.max_displacement_x, opts.max_displacement_y,
                !opts.disable_window_extension,
                &off_die,
                &open_at,
                c.height, gh,
                &row_has,
                // `rowUsable` — SOME square in the horizontal span has capacity AND offers the
                // cell's row. ⛔ Both terms: capacity alone would call a macro's rows usable,
                // and `isValidRow` alone would call a blockaded row usable.
                // ⚠️ The probe's right edge is `grid_w - cell.width`, not `grid_w - 1`: it is an
                // ORIGIN that has to fit the footprint.
                &|r, lo, hi| {
                    (lo.max(0)..=hi.min(gw - cw))
                        .any(|px| cap_at(px, r) > 0 && site_ok(i, px, r))
                },
            );
            (w.dx_lo, w.dx_hi, w.rows)
        };
        // `countDRCViolations` — all four of upstream's terms. ⚠️ A cost function missing a term
        // does not fail; it quietly prefers different locations, which is why blocked layers
        // (wired 2026-09-22, once the mask was built as `markBlocked` builds it) diamond search does not tolerate it at all. A recovery that
        // reused `isCellLegal` would hand a stuck cell a square another cell already holds.
        //
        // ⚠️ **The one-site-gap term here uses `Place.cpp`'s edge reading**, where an off-grid
        // square holds NO cell — the opposite of `PlacementDRC`'s. A cell one empty site from the
        // core edge is clean here and a violation there. See [`crate::drc::EdgeReading`].
        // `Node::getGroup` per cell: set by `setUpPlacementGroups` for a group's network cells.
        let cell_group: Vec<Option<usize>> = cells.iter().map(|c| {
            groups.iter().position(|g| g.cells.contains(&c.name))
        }).collect();
        let region_rtree = crate::regions::Regions::from_groups(&groups, &|_| None);
        let can_be_placed = |i: usize, x: i32, y: i32, g: &NegGrid| -> bool {
            // `checkPixels`' bounds are `x_end = x + gridWidth(cell)` and
            // `y_end = gridEndY(gridYToDbu(y) + height)` — the DPL footprint, not the model's.
            let (cw, ch) = dpl_dims[i];
            // `bin_y >= getRowCount()`, then `x_end > getRowSiteCount()`.
            if x < 0 || y < 0 || y >= gh || x + cw > gw || y + ch > gh {
                return false;
            }
            // `checkRegionOverlap`, with no region — see [`crate::regions::Regions::no_region_overlap`].
            if !region_rtree.no_region_overlap(x, y, x + cw, y + ch, sw, &grid.row_y, core.3) {
                return false;
            }
            for dy in 0..ch {
                let first_row = dy == 0;
                for dx in 0..cw {
                    let (gx, gy) = ((x + dx) as usize, (y + dy) as usize);
                    // `cell->inGroup() && pixel->group != cell->getGroup()` and
                    // `!cell->inGroup() && pixel->group`: one test, the square's group must be
                    // the cell's, `None` for both when ungrouped. ⬜ No golden: no case's
                    // negotiation reaches `diamondRecovery`.
                    if grid.pixel(gx as i64, gy as i64).and_then(|p| p.group) != cell_group[i] {
                        return false;
                    }
                    // `!pixel->is_valid` and `pixel->cell` — both refuse.
                    //
                    // ⛔ **`is_valid` is the DPL grid's, NOT negotiation capacity.** The two agree
                    // except under a FIXED cell that `initFromDb` clamped: every cell's grid x is
                    // `min(x, grid_w − width)`, so a macro hanging past the row's end is blockaded
                    // in the negotiation grid from the clamped x — while `canBePlaced` reads the
                    // DPL pixels, where `paintPixel` stamps the macro at its REAL position. On
                    // `obstruction2` the 142-site RAM at site 165 blocks capacity from 90 on;
                    // upstream's diamond recovery then places cells at 148 (free, valid DPL
                    // pixels), where reading capacity refused every candidate: 0/31 recovered.
                    if !valid(gx, gy) || g.occupant(x + dx, y + dy).is_some() {
                        return false;
                    }
                    // ⛔ **`first_row && !getSiteOrientation(x1, y1, site)`, per COLUMN.**
                    // `isValidRow` asks this once, at the cell's own x; `checkPixels` asks it at
                    // every column of the bottom row. Two functions, two questions — sharing one
                    // predicate between them makes the diamond search accept what upstream
                    // refuses.
                    if first_row && grid.site_orient_at(gx as i64, gy as i64, &sites[i]).is_none() {
                        return false;
                    }
                }
            }
            // ⛔ **A master with NO SITE is refused here, and that is not an oversight.**
            // `getSiteOrientation(x, y, nullptr)` finds no entry and returns nullopt, so the
            // loop above rejects a siteless master at EVERY position on the die — while
            // `isValidRow` skips the whole site block under `if (site != nullptr)` and accepts
            // it anywhere. The asymmetry is upstream's and it decides a case:
            //
            // ⚠️ Measured on `macro_placed_not_fixed`, whose macro is PLACED and so movable:
            // upstream reports "recovered 4/5 stuck cells" — the four std cells move and the
            // macro cannot. Ours recovered the macro too, which shifted its footprint and freed
            // the column `u3` then took, one site left of the reference's answer.
            let Some(orient) = grid.site_orient_at(x as i64, y as i64, &sites[i]) else {
                return false;
            };
            // `checkMasterSym`, then the multi-row power stack.
            if !check_master_sym(sym[i].0, sym[i].1, sym[i].2, &orient) {
                return false;
            }
            if multi[i] && !power.compatible(&masters[i], y, ch) {
                return false;
            }
            if !crate::drc::check_one_site_gap(
                one_site_gaps_disallowed, x, x + cw, y, y + ch,
                crate::drc::EdgeReading::OffGridIsEmpty,
                &|px, py| {
                    if px < 0 || py < 0 || px as usize >= g.width || py as usize >= g.height {
                        None
                    } else {
                        Some(g.occupant(px, py).is_some())
                    }
                })
            {
                return false;
            }
            // The trailing `drc_engine_->checkDRC(...)`: blocked layers, one-site gap, padding,
            // edge spacing.
            blocked_ok(i, x, y) && gap_ok(i, x, y, g) && pad_ok(i, x, y, g) && edge_ok(i, x, y, g)
        };

        // ⚠️ **`calcDist` is in DBU, not in grid steps** — `|dx| * site_width` plus the DBU
        // distance between the two rows. On a design with rows of differing heights a step up is
        // not a step across, and ordering the diamond by grid steps visits candidates in a
        // different order and so returns a different site.
        let row_dbu = |r: i64| -> i64 {
            grid.row_y.get(usize::try_from(r).unwrap_or(usize::MAX)).copied().unwrap_or(0) as i64
        };
        let calc_dist = |a: (i64, i64), b: (i64, i64)| -> i64 {
            (a.0 - b.0).abs() * sw as i64 + (row_dbu(a.1) - row_dbu(b.1)).abs()
        };

        // ⚠️ The active set GROWS during the run — `negotiationIter` appends bystanders a move
        // has just made illegal — so it lives in the run state with everything else the two
        // callbacks both touch.
        struct Run {
            cells: Vec<SweepCell>,
            active: Vec<usize>,
            grid: NegGrid,
        }
        let mut run = Run { cells, active, grid: ngrid };
        // ⚠️ A macro rather than a closure: the two callbacks below each borrow the grid for a
        // different lifetime, and a closure returning `SweepCtx<'_>` cannot be generic over both.
        macro_rules! ctx_for {
            ($g:expr) => {
                SweepCtx {
                    grid: $g, window: &window, placeable: &placeable,
                    drc_violations: &drc,
                    supply_vias_ok: &supply_ok_cell,
                    fixed_paint: &fixed_paint,
                    row_y: &grid.row_y,
                    site_width: sw,
                    max_disp_multiplier: consts::MAX_DISP_MULTIPLIER,
                    max_disp_threshold: consts::MAX_DISP_THRESHOLD,
                    drc_penalty: opts.drc_penalty,
                }
            };
        }
        let (outcome, counts) = run_negotiation_logged(
            consts::MAX_ITER_NEG,
            consts::MAX_ITER_NEG2,
            &mut run,
            |r, iter| {
                let mut ctx = ctx_for!(&mut r.grid);
                // ⛔ The history update lives INSIDE the iteration, gated on the violation count,
                // exactly where upstream puts it.
                negotiation_iter_stats(&mut r.cells, &mut r.active, iter, &mut ctx)
            },
            |r| {
                // `diamondRecovery` — the stall escape hatch, run once per phase.
                //
                // ⛔ **Rip up FIRST.** `diamondSearch` reads the occupancy map through
                // `canBePlaced`, so a cell still stamped where it sits blocks itself and the
                // search returns its own square or nothing.
                //
                // 🔑 **A cell with no legal site is put BACK where it was**, not dropped:
                // upstream's `else` branch re-places it at its current position "so the
                // negotiation loop can keep trying". Leaving it ripped up would lose its usage
                // and its stamp and make the next iteration's counts wrong.
                let tracing = std::env::var_os("DPL_TRACE_NEGOTIATION").is_some();
                let (mut recovered, mut considered) = (0, 0);
                let active = r.active.clone();
                // The illegal cells upstream collects BEFORE recovering any — the count its
                // stall warning and its recovery line print.
                let handed: Vec<usize> = {
                    let ctx = ctx_for!(&mut r.grid);
                    active.iter().copied().filter(|&i| !r.cells[i].fixed && !cell_is_legal(&r.cells[i], &ctx)).collect()
                };
                let illegal = handed.len();
                for idx in active {
                    let c = r.cells[idx].clone();
                    if c.fixed {
                        continue;
                    }
                    {
                        let ctx = ctx_for!(&mut r.grid);
                        if cell_is_legal(&c, &ctx) {
                            continue;
                        }
                    }
                    r.grid.erase_cell(idx, c.x, c.y, c.paint_width, c.height);
                    r.grid.add_usage(c.x, c.y, c.width, c.height, -1);
                    // Upstream's bounds: the DPL displacement budget around the CURRENT
                    // position, clipped to the grid. ⚠️ `x_max`/`y_max` clip to the COUNTS, one
                    // past the last index, and the candidate is generated and then refused —
                    // transcribed rather than tightened.
                    let bounds = (
                        // `max_displacement_x_` / `_y_`, the same caps the search windows use.
                        (c.x - opts.max_displacement_x).max(0) as i64,
                        (c.y - opts.max_displacement_y).max(0) as i64,
                        (c.x + opts.max_displacement_x).min(gw) as i64,
                        (c.y + opts.max_displacement_y).min(gh) as i64,
                    );
                    let found = crate::place::diamond_points(
                        c.x as i64, c.y as i64, bounds, &calc_dist, 200_000,
                    )
                    .into_iter()
                    .find(|&(px, py)| can_be_placed(idx, px as i32, py as i32, &r.grid));
                    let (nx, ny) = found.map_or((c.x, c.y), |(px, py)| (px as i32, py as i32));
                    r.cells[idx].x = nx;
                    r.cells[idx].y = ny;
                    r.grid.add_usage(nx, ny, c.width, c.height, 1);
                    r.grid.paint_cell(idx, nx, ny, c.paint_width, c.height);
                    considered += 1;
                    if found.is_some() {
                        recovered += 1;
                        if tracing {
                            eprintln!("diamondRecovery: cell {} recovered at ({}, {}).",
                                      c.name, nx, ny);
                        }
                    }
                }
                if tracing {
                    eprintln!("diamond recovery: seated {recovered}/{considered} stuck cells.");
                }
                // The count reported is the handed cells that are legal AFTER the pass, not the
                // ones the search seated: the search reads only the placement grid, so a cell it
                // seated can still overuse the negotiation grid (OpenROAD #12314).
                let still_illegal = {
                    let ctx = ctx_for!(&mut r.grid);
                    handed.iter().filter(|&&i| !cell_is_legal(&r.cells[i], &ctx)).count()
                };
                (illegal, recovered_after_recheck(illegal, still_illegal))
            },
            false,
            &mut out.log,
        );
        illegal_after = {
            let ctx = ctx_for!(&mut run.grid);
            (0..run.cells.len()).filter(|&i| !run.cells[i].fixed && !cell_is_legal(&run.cells[i], &ctx)).collect()
        };
        cells = run.cells;
        ngrid = run.grid;
        out.total_moves = counts.total_moves;
        outcome
    };

    // 6. Sync back.
    //
    // ⛔ **`updateDbInstLocations` writes only `!isFixed() && isStdCell()`.** A swept macro's new
    // position is computed and then thrown away, so writing it back moves an instance upstream
    // leaves alone — measured on `macro_placed_not_fixed`, where the macro drifted from
    // (20000, 20000) to (19760, 19600) purely by being snapped to the site grid.
    for (i, c) in cells.iter().enumerate() {
        if !is_std_cell(&cell_types[i]) {
            // ⚠️ **Discarded from the database, NOT from the displacement.** `commitNegotiationPosToDpl`
            // skips only `cell.fixed` (the dbInst status), so it still writes the swept macro's
            // final grid position into its network NODE; `findDisplacementStats` then measures that
            // node against the untouched dbInst. Instrumented on `macro_placed_not_fixed`: block1
            // init (18100, 20000), node (18240, 19600), 540 dbu of the reference's 66.6 u.
            if node_takes_discarded_position(c.fixed) {
                if let Some(p) = committed_position(c.x, c.y, sw, &grid.row_y, (core.0, core.1)) {
                    out.discarded.push((c.name.clone(), p.0, p.1));
                }
            }
            continue;
        }
        if !site_ok(i, c.x, c.y) {
            // ⛔ **Say WHICH test refused it.** A failure list of bare names cannot be debugged:
            // geometry, the site name and the power rails are three different bugs and they all
            // read as "failed" without this.
            let (cw, ch) = (c.width, c.height);
            let why = if c.x < 0 || c.y < 0 || c.y + ch > gh || c.x + cw > gw {
                format!("a {cw}x{ch} cell at ({}, {}) does not fit the {gw}x{gh} grid", c.x, c.y)
            } else if let Some(r) = (0..ch).map(|dy| c.y + dy).find(|&r| !row_has(r)) {
                format!("row {r} has no sites")
            } else if !grid.site_valid_at(c.x as i64, c.y as i64, &sites[i]) {
                format!("row {} does not offer site `{}` at x {}", c.y, sites[i], c.x)
            } else {
                format!("power rails do not match row {} for a {ch}-row cell", c.y)
            };
            out.failures.push(format!("{}: {why}", c.name));
            // ⛔ **AND FALL THROUGH — the refusal decides the FAILURE LIST, not whether the cell
            // is written.** `commitNegotiationPosToDpl` has no legality guard at all: it writes
            // `coreX = cell.x * site_width_` for every non-fixed cell with a node, converged or
            // not, and `updateDbInstLocations` then writes that to the database. So a cell the
            // legalizer could not seat is still written at its SNAPPED grid position — the
            // position it was rounded to on entry, never the raw one it arrived with.
            //
            // ⚠️ `continue`ing here left such a cell at its input DBU, which is only the same
            // answer when the input was already on-grid. Measured on `fragmented_row03`, whose
            // one cell cannot be placed at all because both rows are a single site wide and far
            // away: input x = 31230, and `gridRoundX(31230 - 28000) = round(8.5) = 9`, so
            // upstream writes 9 * 380 + 28000 = 31420 while we wrote back 31230 — half a site,
            // the exact width of the rounding this guard was discarding.
            //
            // 🔑 Both engines correctly FAIL to place it: the golden carries `DPL-0004 Placed in
            // rows check failed (1)` and DPL-0701's non-convergence. The divergence was never
            // about legality, only about where an unplaceable cell is left.
        }
        // ⚠️ A refused cell can sit on a row index with no `row_y` entry, so this must not index
        // blindly; upstream's `gridYToDbu` is total over the grid's row range.
        let Some((px, py)) = committed_position(c.x, c.y, sw, &grid.row_y, (core.0, core.1)) else {
            continue;
        };
        // ⛔ **Orientation is set ONLY when the site HAS one**, matching
        // `if (orient.has_value()) { cell.node->setOrient(orient.value()); }`. A cell sitting
        // where no row offers its site has no site orientation, and upstream leaves the
        // instance's own orientation alone — defaulting it to `R0` would rotate a cell the
        // reference never touches.
        let orient = grid.site_orient_at(c.x as i64, c.y as i64, &sites[i]);
        out.placed.push(Placed {
            name: c.name.clone(),
            x: px,
            y: py,
            orient,
            moved: c.x != c.init_x || c.y != c.init_y,
            init_grid: Some((c.init_x, c.init_y)),
            footprint: Some((c.width, c.height)),
        });
    }
    if !matches!(outcome, Outcome::Converged { .. }) {
        out.not_done.push(format!("did not converge: {:?}", outcome));
        // ⛔ **A non-converged run is a FAILED legalization, and must not report `legalized`.**
        //
        // `Opendp::detailedPlacement` warns DPL-701 *"NegotiationLegalizer did not fully
        // converge"* and then calls `saveFailures(..., getIllegalNodes(), ...)` — the illegal
        // cells go into the FAILURE report, not just a count into a log line.
        //
        // ⚠️ **Without this the status was a LIE.** `status` is decided by `failures` being
        // empty, so a run that seated every cell and left thousands ILLEGAL reported `legalized`
        // and exited 0 — and this engine's own descriptor asserts
        // `pass_when status == "legalized"`, so a flow gate or MCP client read it as success.
        // Measured 2026-09-03 on a real sky130 block (`rv_plic_lite`, 19,757 instances): the run
        // ended `Exhausted { violations: 2487 }`, `check-placement` on its output then found 930
        // violations, and this engine had already called it legalized.
        // ⟹ **A pass word must never come from a run that failed** — the `vacuous` convention,
        // applied to convergence.
        //
        // ℹ️ Upstream WARNS rather than erroring, so this is not an `error`; it is a failed
        // legalization, which is what `failed` means here.
        //
        // ℹ️ The failure and its count follow `numViolations()`, the cells still illegal AFTER
        // the last recovery — see [`non_convergence_lines`].
    }
    drain_supply(&mut out.log);
    if !illegal_after.is_empty() {
        let named: Vec<(String, String, i32, i32)> = illegal_after.iter().map(|&i| {
            let c = &cells[i];
            let (x, y) = committed_position(c.x, c.y, sw, &grid.row_y, (core.0, core.1))
                .unwrap_or((core.0 + c.x * sw, core.1));
            (c.name.clone(), db.inst_master(&c.name), x, y)
        }).collect();
        out.log.extend(non_convergence_lines(&named));
        out.failures.push(format!(
            "negotiation did not converge: {} cell(s) remain illegal", illegal_after.len()
        ));
    }
    Ok(out)
}

/// `detailedPlacement` after a negotiation that left cells illegal: DPL-701 with the count, then
/// (OpenROAD #12314) the first ten of them, `name (master) at dbu (x, y)` in cell order, and how
/// many more there are. None of it is quiet-gated.
pub fn non_convergence_lines(illegal: &[(String, String, i32, i32)]) -> Vec<LogLine> {
    const SHOWN: usize = 10;
    let mut v = vec![LogLine { level: "WARNING", code: 701, text: format!("NegotiationLegalizer did not fully converge. Violations remain: {}", illegal.len()), quiet: false }];
    for (name, master, x, y) in illegal.iter().take(SHOWN) {
        v.push(LogLine { level: "", code: 0, text: format!("  {name} ({master}) at dbu ({x}, {y})"), quiet: false });
    }
    if illegal.len() > SHOWN {
        v.push(LogLine { level: "", code: 0, text: format!("  ... and {} more (see -report_file_name).", illegal.len() - SHOWN), quiet: false });
    }
    v
}

/// `diamondRecovery`'s reported count: the handed cells minus those still illegal after the pass.
pub fn recovered_after_recheck(handed: usize, still_illegal: usize) -> usize {
    handed - still_illegal
}

// ── power-rail alignment, bound to a database ────────────────────────────────────────────────

/// The design's power model: each master's `(top, bottom)` rails, and each row's `(bottom, top)`.
pub struct PowerModel {
    master: std::collections::HashMap<String, (crate::drc::Power, crate::drc::Power)>,
    /// Per grid row, `(bottom, top)`.
    rows: Vec<(crate::drc::Power, crate::drc::Power)>,
    /// Whether anything was actually determined. ⚠️ When false every check passes — say so.
    pub known: bool,
}

impl PowerModel {
    /// Build it the way `importDb` does: read every master's rails, infer the R0 convention from
    /// the first single-height CORE master that shows one, then assign each row by its orientation.
    ///
    /// ⛔ **Instance order decides the convention**, because `inferR0RowPower` takes the FIRST
    /// master that settles it — so the block's instances are walked in their own order, not the
    /// master table's.
    pub fn build(db: &Db, grid: &Grid, levels: &std::collections::HashMap<String, i32>)
        -> PowerModel
    {
        use crate::drc::Power;
        let mut master: std::collections::HashMap<String, (Power, Power)> =
            std::collections::HashMap::new();
        let mut rails_of = |db: &Db, m: &str| -> (Power, Power) {
            if let Some(&v) = master.get(m) {
                return v;
            }
            let (mut pwr, mut gnd) = (Vec::new(), Vec::new());
            for (term, sig) in db.master_mterms(m).unwrap_or_default() {
                let is_pwr = sig.eq_ignore_ascii_case("POWER");
                let is_gnd = sig.eq_ignore_ascii_case("GROUND");
                if !is_pwr && !is_gnd {
                    continue;
                }
                for (ln, _, y0, _, y1) in db.mterm_pin_boxes(m, &term).unwrap_or_default() {
                    // ⚠️ ROUTING layers only — wells, implants and cuts are skipped, and a well
                    // rectangle spans the whole cell height so counting one would decide every
                    // master's rails wrongly.
                    if !levels.contains_key(&db.layer_name_by_number(ln)) {
                        continue;
                    }
                    let y_centre = (y0 + y1) / 2;
                    if is_pwr { pwr.push(y_centre) } else { gnd.push(y_centre) }
                }
            }
            let v = crate::drc::master_power(&pwr, &gnd);
            master.insert(m.to_string(), v);
            v
        };

        // `inferR0RowPower` — the first single-height CORE master, in INSTANCE order.
        let mut candidates = Vec::new();
        for name in db.inst_names() {
            let m = db.inst_master(&name);
            let ty = db.master_get_type(&m).unwrap_or_default();
            if !ty.eq_ignore_ascii_case("CORE") {
                continue;
            }
            let h = db.master_get_height(&m) as i32;
            if grid.grid_height(h, db.row_pattern(&db.master_get_site(&m)).map_or(0, |p| p.len()))
                > 1
            {
                continue; // multi-height masters are skipped
            }
            candidates.push(rails_of(db, &m));
        }
        let (r0_top, r0_bot) = crate::drc::infer_r0_row_power(candidates.into_iter());

        let rows: Vec<(Power, Power)> = if r0_bot == Power::Unknown {
            // ⛔ Nothing settled it, so EVERY row stays unknown and the check is a no-op.
            vec![(Power::Unknown, Power::Unknown); grid.row_count]
        } else {
            (0..grid.row_count)
                .map(|r| crate::drc::row_power(r0_top, r0_bot,
                                               grid.row_orient.get(r).map_or("R0", |s| s)))
                .collect()
        };
        let known = r0_bot != Power::Unknown;
        // Make sure every master a caller may ask about is cached, not just the candidates.
        for name in db.inst_names() {
            let m = db.inst_master(&name);
            rails_of(db, &m);
        }
        PowerModel { master, rows, known }
    }

    /// A master's `(top, bottom)` rails, `Unknown` for one never read.
    pub fn master_rails(&self, master: &str) -> (crate::drc::Power, crate::drc::Power) {
        *self.master.get(master).unwrap_or(&(crate::drc::Power::Unknown, crate::drc::Power::Unknown))
    }

    /// A grid row's `(bottom, top)` rails, `Unknown` off the grid or when nothing settled them.
    pub fn row_rails(&self, row: usize) -> (crate::drc::Power, crate::drc::Power) {
        self.rows.get(row).copied().unwrap_or((crate::drc::Power::Unknown, crate::drc::Power::Unknown))
    }

    /// `Opendp::checkRowPowerCompatible` — may this master start in this grid row?
    ///
    /// ⚠️ Returns `true` when the model is unknown, which is what upstream does: `powerCompatible`
    /// treats `Power_UNK` as matching anything.
    pub fn compatible(&self, master: &str, row: i32, rows_spanned: i32) -> bool {
        if !self.known || row < 0 {
            return true;
        }
        let (top, bot) = *self.master.get(master)
            .unwrap_or(&(crate::drc::Power::Unknown, crate::drc::Power::Unknown));
        crate::drc::power_compatible(
            bot, top, row as usize, rows_spanned.max(0) as usize, self.rows.len(),
            &|r| self.rows.get(r).map_or(crate::drc::Power::Unknown, |p| p.0),
            &|r| self.rows.get(r).map_or(crate::drc::Power::Unknown, |p| p.1),
        ).0
    }
}

/// `%.17g`, as the reference's candidate trace prints a cost.
fn g17(v: f64) -> String {
    if v == 0.0 {
        return "0".into();
    }
    let e = v.abs().log10().floor() as i32;
    if !(-5..17).contains(&e) {
        let t = format!("{v:.16e}");
        let (m, x) = t.split_once('e').unwrap();
        let m = if m.contains('.') { m.trim_end_matches('0').trim_end_matches('.') } else { m };
        let x: i32 = x.parse().unwrap();
        return format!("{m}e{}{:02}", if x < 0 { '-' } else { '+' }, x.abs());
    }
    let t = format!("{:.*}", (16 - e).max(0) as usize, v);
    if t.contains('.') { t.trim_end_matches('0').trim_end_matches('.').to_string() } else { t }
}
