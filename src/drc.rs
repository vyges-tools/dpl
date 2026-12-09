// SPDX-License-Identifier: Apache-2.0
//! `PlacementDRC` — the placement design-rule checks.
//!
//! Reference: OpenROAD `src/dpl/src/PlacementDRC.cpp` (495 lines) at
//! `945a9f48dc6e5cc91d865daa92c45a1094cb682c`, tree verified with `git rev-parse HEAD`.
//!
//! 🔑 **Why this engine matters out of proportion to its size.** It is the third independent
//! blocker for the negotiation legalizer: `isCellLegal` fails every cell without it,
//! `findBestLocation` loses its penalty term, and `updateDrcHistoryCosts` has nothing to bump.
//!
//! `checkDRC` composes four checks. ⚠️ **The fast path evaluates them cheapest-first and bails on
//! the first failure** — `blocked layers → one-site gap → padding → edge spacing` — while the debug
//! path runs all four so a report can show each. The ORDER differs between them, which is safe only
//! because each check is independent of the others.

/// The master classes the padding matrix is defined over.
///
/// ```text
/// CR = CORE, CORE_FEEDTHRU, CORE_TIEHIGH, CORE_TIELOW, CORE_ANTENNACELL
/// WT = CORE_WELLTAP
/// SP = CORE_SPACER, ENDCAP_*
/// BL = BLOCK, BLOCK_BLACKBOX, BLOCK_SOFT
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// Core logic — the cells being placed.
    Cr,
    /// Well taps.
    Wt,
    /// Blocks / macros.
    Bl,
    /// Spacers and endcaps.
    Sp,
    /// Covers, rings and pads — ⚠️ *"completely ignored by the placer"*.
    Ignored,
}

/// A master type in one spelling, whatever spelling it arrived in.
///
/// ⛔ **`dbMasterType::getString` returns the LEF spelling, with SPACES** — `"CORE WELLTAP"`,
/// `"BLOCK BLACKBOX"`, `"ENDCAP TOPEDGE"` — not the C++ enum name. A matcher written from the
/// enum (`CORE_WELLTAP`) reads the source correctly and then matches nothing at all.
///
/// ⚠️ **Measured on `gcd`, which is 255 `CORE WELLTAP` tap cells**: they matched no arm of the
/// model filter, so every one was dropped from the model — no cell, no blockade, no occupancy.
/// The design simply had no fixed cells as far as this engine was concerned, and nothing said so.
///
/// 🔑 **And the LEF58 endcaps lose their prefix**: `ENDCAP_LEF58_TOPEDGE` stringifies as
/// `"ENDCAP TOPEDGE"`, so a test for `LEF58` in the name never fires on real data either.
pub fn canonical_master_type(master_type: &str) -> String {
    master_type.trim().replace(' ', "_").to_ascii_uppercase()
}

/// `dbMasterType::CORE_SPACER`, in either spelling odb may hand back (`CORE SPACER` from LEF,
/// `CORE_SPACER` from the enum).
///
/// ⛔ Compare master types through this or [`canonical_master_type`], never as raw strings: two
/// sites compared `== "CORE_SPACER"` and so would have given a LEF-spelled filler its LEF58 edges,
/// which upstream's `addMaster` withholds from every spacer.
pub fn is_core_spacer(master_type: &str) -> bool {
    canonical_master_type(master_type) == "CORE_SPACER"
}

/// Classify a master type string as the placer does.
///
/// ⚠️ Upstream uses a `switch` over the enum *"so if new types are added we get a compiler
/// warning"*. Matching on strings here cannot get that warning, so an unknown type maps to
/// [`Class::Ignored`] — the same answer upstream's fall-through gives.
pub fn classify(master_type: &str) -> Class {
    match canonical_master_type(master_type).as_str() {
        "CORE" | "CORE_FEEDTHRU" | "CORE_TIEHIGH" | "CORE_TIELOW" | "CORE_ANTENNACELL" => Class::Cr,
        "CORE_WELLTAP" => Class::Wt,
        "BLOCK" | "BLOCK_BLACKBOX" | "BLOCK_SOFT" => Class::Bl,
        t if t == "CORE_SPACER" || t == "ENDCAP" || t.starts_with("ENDCAP_") => Class::Sp,
        _ => Class::Ignored,
    }
}

/// `isCrWtBlClass` — is this class in the padded-overlap matrix at all?
fn in_matrix(c: Class) -> bool {
    matches!(c, Class::Cr | Class::Wt | Class::Bl)
}

/// `allowOverlap` — BLOCK/BLOCK pairs may overlap outright.
pub fn allow_overlap(a: Class, b: Class) -> bool {
    a == Class::Bl && b == Class::Bl
}

/// `allowPaddingOverlap` — may these two classes overlap once padding is counted?
///
/// ⛔ **Well tap against well tap is the exception**: both are in the matrix, yet they are allowed
/// to overlap each other's padding. Every other in-matrix pair is not.
pub fn allow_padding_overlap(a: Class, b: Class) -> bool {
    !in_matrix(a) || !in_matrix(b) || (a == Class::Wt && b == Class::Wt)
}

/// `hasPaddingConflict` — do these two cells conflict?
///
/// ⚠️ **A cell never conflicts with itself**, which is what lets the scan walk its own footprint.
pub fn has_padding_conflict(a: Class, b: Class, same_cell: bool) -> bool {
    !same_cell && !allow_padding_overlap(a, b) && !allow_overlap(a, b)
}

/// Which rule governs a pair of classes, as `PlacementDRC::hasPaddingConflict` applies it.
///
/// | | CR | WT | BL | SP |
/// | --- | --- | --- | --- | --- |
/// | **CR** | padded | padded | padded | plain |
/// | **WT** | padded | plain | padded | plain |
/// | **BL** | padded | padded | *allowed* | plain |
/// | **SP** | plain | plain | plain | plain |
///
/// - **padded** — the PADDED footprints may not overlap;
/// - **plain** — the bodies may not overlap, and padding is ignored;
/// - ***allowed*** — no overlap check at all, so two macros may sit on top of each other.
///
/// ⚠️ **Symmetric, and the diagonal is not uniform**: CR/CR is padded, WT/WT and SP/SP are plain,
/// BL/BL is unchecked. A reader who assumes a class never conflicts with itself gets three of the
/// four wrong.
///
/// 🔑 The rules apply to FIXED and PLACED instances alike — being fixed does not exempt a cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairRule {
    /// `P` — the padded footprints may not overlap.
    NoPaddedOverlap,
    /// `O` — the footprints may not overlap, but padding is ignored.
    NoOverlap,
    /// `-` — overlap is allowed outright.
    OverlapAllowed,
}

/// Which rule governs a pair of classes.
pub fn pair_rule(a: Class, b: Class) -> PairRule {
    if allow_overlap(a, b) {
        return PairRule::OverlapAllowed;
    }
    if allow_padding_overlap(a, b) {
        PairRule::NoOverlap
    } else {
        PairRule::NoPaddedOverlap
    }
}

/// `checkPadding` — walk the cell's footprint WIDENED by its padding and look for a conflict.
///
/// ⛔ **Padding widens the scan in X only** (`x - left_pad` .. `x_end + right_pad`); the Y range is
/// the cell's own rows. Padding in this engine is a horizontal spacing rule.
///
/// ⚠️ **Both `pixel->cell` AND `pixel->padding_reserved_by` are checked.** The second is how a
/// fixed cell's padding claim is honoured — a square nobody occupies can still be reserved, and
/// missing it lets a cell sit in another's spacing.
///
/// ℹ️ A pixel off the grid (`None`) is skipped, not failed — that is the core edge.
#[allow(clippy::type_complexity)]
pub fn check_padding(
    x: i32, x_end: i32, y: i32, y_end: i32, left_pad: i32, right_pad: i32,
    cell: Class,
    // `(occupant, padding_reserver)` at a square, each with whether it is this same cell.
    at: &dyn Fn(i32, i32) -> Option<(Option<(Class, bool)>, Option<(Class, bool)>)>,
) -> bool {
    for gx in (x - left_pad)..(x_end + right_pad) {
        for gy in y..y_end {
            let Some((occupant, reserver)) = at(gx, gy) else { continue };
            for other in [occupant, reserver].into_iter().flatten() {
                if has_padding_conflict(cell, other.0, other.1) {
                    return false;
                }
            }
        }
    }
    true
}

/// `kMaxPinLevel` — the highest routing level tracked for pin layers and blocked layers.
pub const MAX_PIN_LEVEL: i32 = 3;

/// `checkBlockedLayers` — does the cell, placed here, collide with power metal on a layer it uses?
///
/// Two stages, in the reference's order:
///
/// 1. Over the footprint: any square whose `blocked_layers` meets the cell's `used_layers` fails AT
///    ONCE. Meanwhile the squares' `blocked_pin_layers` met with the cell's `pin_layers` are OR-ed.
/// 2. If any pin layer was met, each such level, ascending: [`pin_hit`](level) asks whether one of
///    the master's pin shapes on that level, placed at this position and orientation, touches the
///    via metal there. Any hit fails.
///
/// ℹ️ `blocked_layers` is set by `Grid::markBlocked` from **vertical M2/M3 special-net wires only**
/// (`routing_level` 2 or 3, `getDir() != horizontal`): power straps crossing a cell. The pin
/// stage (`761784900`, geometric since `fb9d98e5fe`) is about via stacks and patches beside them;
/// its pixel mask is only a coarse filter, because via metal is much smaller than a square.
#[allow(clippy::too_many_arguments)]
pub fn check_blocked_layers(
    x: i32, x_end: i32, y: i32, y_end: i32, used_layers: u32, pin_layers: u32,
    blocked_at: &dyn Fn(i32, i32) -> Option<(u32, u32)>,
    pin_hit: &dyn Fn(usize) -> bool,
) -> bool {
    let mut met = 0u32;
    for gy in y..y_end {
        for gx in x..x_end {
            if let Some((blocked, blocked_pins)) = blocked_at(gx, gy) {
                if blocked & used_layers != 0 {
                    return false;
                }
                met |= blocked_pins & pin_layers;
            }
        }
    }
    if met == 0 {
        return true;
    }
    !(1..=MAX_PIN_LEVEL as usize).any(|l| met & (1 << l) != 0 && pin_hit(l))
}

/// `Master::getPinShapes` per level, and the node's `pin_layers` they imply.
///
/// Rule (`Network::createMaster`, `f4798386d5`): every NON-SUPPLY terminal's geometry on a ROUTING
/// layer of level `<= kMaxPinLevel`, whether or not the terminal is connected — "pin shapes can
/// short to power metal whether or not they are connected". So an unconnected cell is tested too,
/// unlike `used_layers`, which models routing access. `pin_layers` = the levels with a shape.
pub fn master_pin_shapes(
    terms: &[(String, String)],
    boxes_of: &dyn Fn(&str) -> Vec<(i32, EdgeBox)>,
) -> (Vec<Vec<(EdgeBox, usize)>>, u32) {
    // Each shape keeps the index (into `terms`) of the terminal it belongs to — `PinShape`'s
    // `mterm` (upstream `102fa081cbd`): the exact blockage test asks that terminal's net.
    let mut shapes = vec![Vec::new(); MAX_PIN_LEVEL as usize + 1];
    for (k, (term, sig)) in terms.iter().enumerate() {
        if sig == "POWER" || sig == "GROUND" {
            continue;
        }
        for (level, b) in boxes_of(term) {
            if (1..=MAX_PIN_LEVEL).contains(&level) {
                shapes[level as usize].push((b, k));
            }
        }
    }
    let mask = (1..=MAX_PIN_LEVEL as usize).filter(|&l| !shapes[l].is_empty()).fold(0, |m, l| m | (1 << l));
    (shapes, mask)
}

/// Closed rectangle intersection — touching counts, as `boost::geometry::index::intersects` on
/// boxes. A pin AT the grown blockage's edge is one DBU short of min spacing: a violation.
pub fn rects_touch(a: EdgeBox, b: EdgeBox) -> bool {
    a.0 <= b.2 && b.0 <= a.2 && a.1 <= b.3 && b.1 <= a.3
}

/// The area of `a` not covered by `b`, as rectangles of positive area (they may overlap each other
/// when `a`'s do). Stands in for `polygon_90_set -=` + `get_rectangles`: what is asked of the result
/// is a question about its union, which this preserves.
pub fn rects_minus(a: &[EdgeBox], b: &[EdgeBox]) -> Vec<EdgeBox> {
    let mut out: Vec<EdgeBox> = a.iter().copied().filter(|r| r.0 < r.2 && r.1 < r.3).collect();
    for &c in b {
        let mut next = Vec::with_capacity(out.len());
        for r in out {
            // strict overlap only: a shared edge removes nothing
            if !(r.0 < c.2 && c.0 < r.2 && r.1 < c.3 && c.1 < r.3) {
                next.push(r);
                continue;
            }
            if r.1 < c.1 { next.push((r.0, r.1, r.2, c.1)); }
            if c.3 < r.3 { next.push((r.0, c.3, r.2, r.3)); }
            let (y0, y1) = (r.1.max(c.1), r.3.min(c.3));
            if r.0 < c.0 { next.push((r.0, y0, c.0, y1)); }
            if c.2 < r.2 { next.push((c.2, y0, r.2, y1)); }
        }
        out = next;
    }
    out
}

/// Which spelling of the one-site-gap neighbour test to use.
///
/// ⛔ **Upstream implements this check TWICE, and the two disagree at the core edge.**
///
/// | | `cellAtSite(x, y)` |
/// | --- | --- |
/// | `Place.cpp::checkPixels` | `pixel != nullptr && pixel->cell` — off-grid means NO cell |
/// | `PlacementDRC::checkOneSiteGap` | `pixel == nullptr \|\| pixel->cell` — off-grid means THERE IS one |
///
/// ⚠️ In `PlacementDRC` that makes `cellAtSite` **byte-identical to `isAbutted`**, which reads like
/// a copy-paste slip rather than a decision. The consequence is real: a cell one empty site from
/// the core edge is a violation under `PlacementDRC` and clean under `Place.cpp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeReading {
    /// `PlacementDRC`'s: off-grid counts as occupied. **This engine's default** — it is the
    /// behaviour of the file being transcribed.
    OffGridIsOccupied,
    /// `Place.cpp`'s: off-grid counts as empty.
    OffGridIsEmpty,
}

/// `checkOneSiteGap` — forbid leaving exactly one empty site between two cells.
///
/// Scanned per row: the square immediately left of the cell and the one immediately right. A
/// violation is *"that square is empty **and** the one beyond it holds a cell"* — i.e. a gap
/// exactly one site wide, which no filler can occupy.
///
/// ⚠️ **Off by default.** Upstream returns `true` immediately unless `disallow_one_site_gap_` is
/// set, so a design that never asks for it is never checked.
pub fn check_one_site_gap(
    enabled: bool, x: i32, x_end: i32, y: i32, y_end: i32,
    reading: EdgeReading,
    // `None` = off the grid; `Some(true)` = a cell is here.
    occupied_at: &dyn Fn(i32, i32) -> Option<bool>,
) -> bool {
    if !enabled {
        return true;
    }
    // `isAbutted`: off-grid or occupied — either way there is no gap to worry about.
    let is_abutted = |gx: i32, gy: i32| occupied_at(gx, gy).is_none_or(|c| c);
    let cell_at_site = |gx: i32, gy: i32| match reading {
        EdgeReading::OffGridIsOccupied => occupied_at(gx, gy).is_none_or(|c| c),
        EdgeReading::OffGridIsEmpty => occupied_at(gx, gy).unwrap_or(false),
    };
    for gy in y..y_end {
        if !is_abutted(x - 1, gy) && cell_at_site(x - 2, gy) {
            return false;
        }
        if !is_abutted(x_end, gy) && cell_at_site(x_end + 1, gy) {
            return false;
        }
    }
    true
}

/// One entry of the LEF58 cell-edge spacing table.
///
/// ⚠️ **`except_abutted` is PARSED AND NEVER READ** by `checkEdgeSpacing` at this pin — the entry
/// carries it, the check consults only `spc` and `is_exact`. Kept so the shape matches, and so
/// that wiring it up later is an addition rather than a re-parse.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct EdgeSpacingEntry {
    pub spc: i32,
    pub is_exact: bool,
    pub except_abutted: bool,
}

/// The symmetric edge-type spacing table — `makeCellEdgeSpacingTable`.
///
/// Edge-type names are assigned indices in **encounter order** across the rules, and each rule
/// fills **both** `[i][j]` and `[j][i]`: the relation is symmetric.
#[derive(Debug, Default, Clone)]
pub struct EdgeSpacingTable {
    names: Vec<String>,
    table: Vec<Vec<EdgeSpacingEntry>>,
}

impl EdgeSpacingTable {
    /// Build from `(first_edge, second_edge, spacing, exact, except_abutted)` rules.
    pub fn build(rules: &[(String, String, i32, bool, bool)]) -> EdgeSpacingTable {
        if rules.is_empty() {
            return EdgeSpacingTable::default();
        }
        // ⚠️ Encounter order, first edge then second, exactly as the two `try_emplace` calls run.
        let mut names: Vec<String> = Vec::new();
        let mut idx_of = std::collections::HashMap::new();
        for (a, b, ..) in rules {
            for n in [a, b] {
                if !idx_of.contains_key(n) {
                    idx_of.insert(n.clone(), names.len());
                    names.push(n.clone());
                }
            }
        }
        let n = names.len();
        let mut table = vec![vec![EdgeSpacingEntry::default(); n]; n];
        for (a, b, spc, exact, except_abutted) in rules {
            let e = EdgeSpacingEntry { spc: *spc, is_exact: *exact,
                                       except_abutted: *except_abutted };
            let (i, j) = (idx_of[a], idx_of[b]);
            table[i][j] = e;
            table[j][i] = e;
        }
        EdgeSpacingTable { names, table }
    }

    /// ⚠️ **An empty table means the check is skipped entirely** — `checkEdgeSpacing` returns true
    /// before doing anything when the technology states no rules.
    pub fn is_empty(&self) -> bool {
        self.table.is_empty()
    }

    pub fn index_of(&self, edge_type: &str) -> Option<usize> {
        self.names.iter().position(|n| n == edge_type)
    }

    pub fn entry(&self, a: usize, b: usize) -> EdgeSpacingEntry {
        self.table[a][b]
    }

    /// `getMaxSpacing` — the widest spacing this edge type demands against anything.
    pub fn max_spacing(&self, edge_type_idx: usize) -> i32 {
        self.table[edge_type_idx].iter().map(|e| e.spc).max().unwrap_or(0)
    }

    /// The search radius for an edge — `getMaxSpacing(...) + 1`.
    ///
    /// ⛔ **The `+1` is "to account for EXACT rules"**, in upstream's words. An exact rule fires
    /// when the distance EQUALS the spacing, so a query bloated by exactly `spc` would put a
    /// neighbour at distance `spc` on the boundary and risk missing it.
    pub fn query_radius(&self, edge_type_idx: usize) -> i32 {
        self.max_spacing(edge_type_idx) + 1
    }
}

/// Is the spacing between two parallel edges a violation?
///
/// ⛔ **An EXACT rule fires when the distance EQUALS the spacing — not when it is less.** So a
/// closer neighbour passes an exact rule and a farther one passes too; only the stated distance is
/// forbidden. Reading `is_exact` as "at least" inverts the rule for every distance below `spc`.
pub fn edge_spacing_violation(dist: i32, entry: EdgeSpacingEntry) -> bool {
    if entry.is_exact {
        dist == entry.spc
    } else {
        dist < entry.spc
    }
}

/// `getQueryRect` — bloat the edge box across its own direction by `spc`.
///
/// ⚠️ **A VERTICAL edge bloats HORIZONTALLY** and vice versa: the search widens across the gap the
/// edge faces, not along the edge itself.
pub fn query_rect(
    (xlo, ylo, xhi, yhi): (i32, i32, i32, i32), spc: i32, is_vertical: bool,
) -> (i32, i32, i32, i32) {
    if is_vertical {
        (xlo - spc, ylo, xhi + spc, yhi)
    } else {
        (xlo, ylo - spc, xhi, yhi + spc)
    }
}

/// The distance between two parallel edges — the span of their merged rect.
///
/// ⚠️ **`dx` for vertical edges, `dy` for horizontal** — measured ACROSS the gap. Upstream calls
/// this the "generalized intersection": merge the two boxes and take the span in the direction the
/// edges face.
pub fn edge_distance(
    a: (i32, i32, i32, i32), b: (i32, i32, i32, i32), is_vertical: bool,
) -> i32 {
    let (xlo, ylo) = (a.0.min(b.0), a.1.min(b.1));
    let (xhi, yhi) = (a.2.max(b.2), a.3.max(b.3));
    if is_vertical { xhi - xlo } else { yhi - ylo }
}

/// A box `(x_min, y_min, x_max, y_max)`; a cell edge is one with zero width or height.
pub type EdgeBox = (i32, i32, i32, i32);

/// `dbMasterEdgeType::EdgeDir` — the enum's order, which the DEFAULT pass walks.
pub const EDGE_TOP: i32 = 0;
pub const EDGE_RIGHT: i32 = 1;
pub const EDGE_LEFT: i32 = 2;
pub const EDGE_BOTTOM: i32 = 3;

/// `getBoundarySegment` — one side of the placement boundary, as a zero-thickness box.
pub fn boundary_segment(b: EdgeBox, dir: i32) -> EdgeBox {
    match dir {
        EDGE_RIGHT => (b.2, b.1, b.2, b.3),
        EDGE_LEFT => (b.0, b.1, b.0, b.3),
        EDGE_TOP => (b.0, b.3, b.2, b.3),
        _ => (b.0, b.1, b.2, b.1),
    }
}

/// `difference(parent, segs)` — the parts of a side NOT covered by the typed segments on it.
///
/// ⚠️ Transcribed as written: segments sorted by start, merged where they INTERSECT (touching
/// counts, `Rect::intersects` is inclusive), then the gaps between them from the side's start.
pub fn segment_difference(parent: EdgeBox, segs: &[EdgeBox]) -> Vec<EdgeBox> {
    if segs.is_empty() {
        return vec![parent];
    }
    let horizontal = parent.1 == parent.3;
    let start = |r: &EdgeBox| if horizontal { r.0 } else { r.1 };
    let end = |r: &EdgeBox| if horizontal { r.2 } else { r.3 };
    let mut sorted = segs.to_vec();
    sorted.sort_by_key(|r| start(r));
    let mut merged: Vec<EdgeBox> = Vec::new();
    for r in sorted {
        match merged.last_mut() {
            Some(p) if r.0 <= p.2 && p.0 <= r.2 && r.1 <= p.3 && p.1 <= r.3 => {
                *p = (p.0.min(r.0), p.1.min(r.1), p.2.max(r.2), p.3.max(r.3));
            }
            _ => merged.push(r),
        }
    }
    let (lo, hi) = (start(&parent), end(&parent));
    let mut cur = lo;
    let mut out = Vec::new();
    let piece = |a: i32, b: i32| if horizontal { (a, parent.1, b, parent.3) } else { (parent.0, a, parent.2, b) };
    for r in &merged {
        if start(r) > cur {
            out.push(piece(cur, start(r)));
        }
        cur = end(r);
    }
    if cur < hi {
        out.push(piece(cur, hi));
    }
    out
}

/// `Network::addMaster`'s edge list — `(edge-type index, box in master coordinates)`.
///
/// Each LEF58 edge is its side of the placement boundary, narrowed: a TOP/BOTTOM edge by its
/// `RANGE`, a LEFT/RIGHT edge to its `CELLROW` (or `HALFROW`) of the master's rows. Only edge
/// types the spacing table names are kept; with a `DEFAULT` type in the table, the untyped rest of
/// every side is added as `DEFAULT`, sides in `EdgeDir` order. A CORE_SPACER (filler) master and
/// an empty table give no edges.
///
/// ⚠️ **The row narrowing reads the UPDATED `yMin`**: `set_ylo(yMin + (row-1)*h)` first, then
/// `set_yhi(min(yMax, yMin + h))` — the second `yMin` is the new one.
pub fn master_edges(
    bbox: EdgeBox,
    lef_edges: &[(String, i32, i32, i32, i32, i32)],
    num_rows: i32,
    table: &EdgeSpacingTable,
    is_core_spacer: bool,
) -> Vec<(usize, EdgeBox)> {
    let mut out = Vec::new();
    if table.is_empty() || is_core_spacer {
        return out;
    }
    let mut typed: std::collections::BTreeMap<i32, Vec<EdgeBox>> = std::collections::BTreeMap::new();
    for (etype, dir, cell_row, half_row, range_begin, range_end) in lef_edges {
        let mut r = boundary_segment(bbox, *dir);
        if *dir == EDGE_TOP || *dir == EDGE_BOTTOM {
            if *range_begin != -1 {
                let x0 = r.0;
                r.0 = x0 + range_begin;
                r.2 = x0 + range_end;
            }
        } else {
            let row_height = (r.3 - r.1) / num_rows.max(1);
            let half = row_height / 2;
            if *cell_row != -1 {
                r.1 += (cell_row - 1) * row_height;
                r.3 = r.3.min(r.1 + row_height);
            } else if *half_row != -1 {
                r.1 += (half_row - 1) * half;
                r.3 = r.3.min(r.1 + half);
            }
        }
        typed.entry(*dir).or_default().push(r);
        if let Some(idx) = table.index_of(etype) {
            out.push((idx, r));
        }
    }
    let Some(default_idx) = table.index_of("DEFAULT") else { return out };
    for dir in [EDGE_TOP, EDGE_RIGHT, EDGE_LEFT, EDGE_BOTTOM] {
        let parent = boundary_segment(bbox, dir);
        for seg in segment_difference(parent, typed.get(&dir).map_or(&[][..], |v| v.as_slice())) {
            out.push((default_idx, seg));
        }
    }
    out
}

/// The CELLROW count a master's LEF58 edges declare — the highest `CELLROW`, or `HALFROW` taken as
/// whole rows rounded UP (`HALFROW 3` reaches into row 2). Unset fields are `-1` and count as 0.
pub fn max_declared_cell_row(lef_edges: &[(String, i32, i32, i32, i32, i32)]) -> i32 {
    lef_edges.iter().fold(0, |acc, (_, _, cell_row, half_row, _, _)| acc.max(*cell_row).max((half_row + 1) / 2))
}

/// `Network::getCellRowUnit` (OpenROAD #12448) — the height in DBU of ONE `CELLROW` for a library,
/// or 0 for "count rows on the grid as before".
///
/// Rules, paraphrased from upstream:
/// - 0 when the floorplan has hybrid rows, or at most one distinct row-site height (non-ROWPATTERN
///   sites only) — a single-height design is untouched by the inference.
/// - Each master whose site has no ROWPATTERN and whose edges declare **at least two** rows
///   ([`max_declared_cell_row`]) proposes `dy / rows` when that divides exactly; `CELLROW 1` is
///   ambiguous (half-height cell or a partially declared tall one) and proposes nothing.
/// - A proposal counts only if it equals a row-site height of the floorplan; the unit is the
///   SMALLEST counted proposal, 0 if none.
///
/// `masters` is `(site has a ROWPATTERN, declared rows, placement-boundary dy)` per master of the
/// library; order does not matter (a minimum).
pub fn infer_cell_row_unit(masters: impl IntoIterator<Item = (bool, i32, i32)>,
                           row_site_heights: &std::collections::BTreeSet<i32>, hybrid_rows: bool) -> i32 {
    if hybrid_rows || row_site_heights.len() <= 1 {
        return 0;
    }
    let mut unit = 0;
    for (row_pattern, rows, dy) in masters {
        if row_pattern || rows < 2 || dy <= 0 || dy % rows != 0 {
            continue;
        }
        let candidate = dy / rows;
        if row_site_heights.contains(&candidate) {
            unit = if unit == 0 { candidate } else { unit.min(candidate) };
        }
    }
    unit
}

/// `addMaster`'s row count for the CELLROW/HALFROW narrowing (OpenROAD #12448): `master_dy / unit`
/// when a unit was inferred and divides the master exactly, else the grid's count.
///
/// ⚠️ The one exception: the unit would make a master ONE row while the grid counts more and the
/// master is taller than its own site — then the grid count stands and DPL-1283 is warned (the
/// bool). A master on a ROWPATTERN site passes `unit = 0`.
pub fn edge_num_rows(grid_rows: i32, unit: i32, master_dy: i32, master_site_height: Option<i32>) -> (i32, bool) {
    if unit <= 0 || master_dy <= 0 || master_dy % unit != 0 {
        return (grid_rows, false);
    }
    let inferred = master_dy / unit;
    if inferred == 1 && grid_rows > 1 && master_site_height.is_some_and(|h| h < master_dy) {
        return (grid_rows, true);
    }
    (inferred, false)
}

/// The per-library CELLROW units of one network build (`Network::lib_cell_row_unit_`, cleared with
/// the network: upstream re-infers — and re-warns — on every `importDb`).
#[derive(Default)]
pub struct CellRowUnits {
    by_lib: std::collections::HashMap<String, i32>,
}

impl CellRowUnits {
    /// The rows [`master_edges`] narrows by, for master `m` — the grid count overridden by the
    /// library's CELLROW unit. Warnings (DPL-1282 once per library, DPL-1283 per master) are
    /// appended to `warn` as `(code, text)`, in the order upstream emits them.
    pub fn rows(&mut self, db: &vyges_opendb::Db, grid: &crate::grid::Grid, m: &str, master_dy: i32,
                warn: &mut Vec<(u16, String)>) -> i32 {
        let site = db.master_get_site(m);
        let site_row_pattern = !site.is_empty() && db.site_has_row_pattern(&site);
        let grid_rows = grid.grid_height(db.master_get_height(m) as i32,
                                         db.row_pattern(&site).map_or(0, |p| p.len()));
        let unit = if site_row_pattern { 0 } else { self.unit(db, grid, &db.master_get_lib(m), warn) };
        let site_h = (!site.is_empty()).then(|| db.site_get_height(&site));
        let (rows, fallback) = edge_num_rows(grid_rows, unit, master_dy, site_h);
        if fallback {
            warn.push((1283, format!(
                "Inferred CELLROW height ({unit} DBU) yields 1 row for multi-row master {m} (grid height {grid_rows}); falling back to grid row count.")));
        }
        rows
    }

    fn unit(&mut self, db: &vyges_opendb::Db, grid: &crate::grid::Grid, lib: &str, warn: &mut Vec<(u16, String)>) -> i32 {
        if let Some(&u) = self.by_lib.get(lib) {
            return u;
        }
        let masters = db.lib_get_masters(lib).into_iter().map(|m| {
            let site = db.master_get_site(&m);
            let rp = !site.is_empty() && db.site_has_row_pattern(&site);
            let b = db.master_placement_boundary(&m).unwrap_or_default();
            let dy = if b.len() == 4 { b[3] - b[1] } else { 0 };
            (rp, max_declared_cell_row(&db.master_edge_types(&m).unwrap_or_default()), dy)
        });
        let unit = infer_cell_row_unit(masters, grid.row_site_heights(), grid.has_hybrid_rows());
        if unit > 0 {
            if let Some(h) = grid.uniform_row_height().filter(|&h| h != unit) {
                warn.push((1282, format!(
                    "Library {lib} inferred CELLROW height ({unit} DBU) differs from grid row height ({h} DBU); using {unit} DBU for CELLROW/HALFROW edges.")));
            }
        }
        self.by_lib.insert(lib.to_string(), unit);
        unit
    }
}

/// `dbTransform(orient).apply(point)`.
pub fn orient_apply(orient: &str, (x, y): (i32, i32)) -> (i32, i32) {
    match orient {
        "R90" => (-y, x),
        "R180" => (-x, -y),
        "R270" => (y, -x),
        "MY" => (-x, y),
        "MYR90" => (-y, -x),
        "MX" => (x, -y),
        "MXR90" => (y, x),
        _ => (x, y),
    }
}

fn orient_rect(orient: &str, r: EdgeBox, off: (i32, i32)) -> EdgeBox {
    let (a, b) = (orient_apply(orient, (r.0, r.1)), orient_apply(orient, (r.2, r.3)));
    (a.0.min(b.0) + off.0, a.1.min(b.1) + off.1, a.0.max(b.0) + off.0, a.1.max(b.1) + off.1)
}

/// `cell_edges::transformEdgeRect` — an edge box from master coordinates to the cell placed with
/// its boundary's lower-left at `(x, y)` in `orient`: the boundary is rotated first to find the
/// offset, then the edge is rotated and moved by it.
pub fn transform_edge_rect(edge: EdgeBox, boundary: EdgeBox, orient: &str, x: i32, y: i32) -> EdgeBox {
    let b = orient_rect(orient, boundary, (0, 0));
    orient_rect(orient, edge, (x - b.0, y - b.1))
}

/// `Rect::getDir() == vertical` — taller than wide.
pub fn is_vertical(r: EdgeBox) -> bool {
    r.2 - r.0 < r.3 - r.1
}

/// `PlacementDRC::checkEdgeSpacing` for one cell at one position.
///
/// `edges` are the cell's own, already placed; `occupant(x, y)` is `pixel->cell` on a square (None
/// off the grid or empty); `placed_edges(o)` another cell's edges where it now sits. The grid
/// functions are core-relative (`gridX`, `gridEndX`, `gridEndY`).
///
/// ⛔ Upstream's pixel scan is INCLUSIVE at both ends and starts one row below
/// `gridEndY(query.yMin)`; each neighbour is checked once however many squares it holds; the
/// neighbour's edges are compared only when PARALLEL and when the query rect OVERLAPS them —
/// `Rect::overlaps`, which is STRICT: touching is not overlapping.
#[allow(clippy::too_many_arguments)]
pub fn check_edge_spacing(
    table: &EdgeSpacingTable,
    me: usize,
    edges: &[(usize, EdgeBox)],
    grid_x: &dyn Fn(i32) -> i32,
    grid_end_x: &dyn Fn(i32) -> i32,
    grid_end_y: &dyn Fn(i32) -> i32,
    occupant: &dyn Fn(i32, i32) -> Option<usize>,
    placed_edges: &dyn Fn(usize) -> Vec<(usize, EdgeBox)>,
) -> bool {
    if table.is_empty() {
        return true;
    }
    for &(t1, e1) in edges {
        let vertical = is_vertical(e1);
        let q = query_rect(e1, table.query_radius(t1), vertical);
        let (x_min, x_max) = (grid_x(q.0), grid_end_x(q.2));
        let (y_min, y_max) = (grid_end_y(q.1) - 1, grid_end_y(q.3));
        let mut checked = std::collections::BTreeSet::new();
        for y1 in y_min..=y_max {
            for x1 in x_min..=x_max {
                let Some(o) = occupant(x1, y1) else { continue };
                if o == me || !checked.insert(o) {
                    continue;
                }
                for (t2, e2) in placed_edges(o) {
                    if vertical != is_vertical(e2) {
                        continue;
                    }
                    // ⛔ `Rect::overlaps` is STRICT (`intersects` is the inclusive one): two edges
                    // meeting only at a corner — one row's side above the next row's — have no
                    // parallel run and are not compared.
                    if !(e2.2 > q.0 && e2.0 < q.2 && e2.3 > q.1 && e2.1 < q.3) {
                        continue;
                    }
                    let entry = table.entry(t1, t2);
                    if edge_spacing_violation(edge_distance(e1, e2, vertical), entry) {
                        return false;
                    }
                }
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── CELLROW unit per library (OpenROAD #12448, port of dpl_test.cc
    //    `CellRowUnitUniformPartialHalfRowAndFallback`, pure-function level) ───────────────────
    //
    // Upstream rule: on a floorplan with several non-ROWPATTERN row-site heights (and no hybrid
    // rows) the CELLROW/HALFROW narrowing counts a master's rows in the library's inferred CELLROW
    // unit, not in the smallest grid row. Before the change every master's rows were the grid's.

    const R: i32 = 2800; // the gtest's kRowHeight

    fn e2_right(cell_row: i32, half_row: i32) -> Vec<(String, i32, i32, i32, i32, i32)> {
        vec![("E2".into(), EDGE_RIGHT, cell_row, half_row, -1, -1)]
    }

    /// The RIGHT edge box of a master of height `dy` whose LEF declares `lef`, narrowed by `rows`.
    fn right_edge(dy: i32, lef: &[(String, i32, i32, i32, i32, i32)], rows: i32) -> EdgeBox {
        let table = EdgeSpacingTable::build(&[("E2".into(), "E2".into(), 1000, false, false)]);
        master_edges((0, 0, 760, dy), lef, rows, &table, false)[0].1
    }

    #[test]
    fn cell_row_unit_needs_two_declared_rows_and_a_matching_row_height() {
        let heights = std::collections::BTreeSet::from([R / 2, R, 2 * R]);
        // Case 1 of the gtest: the only tall master declares CELLROW 1 — ambiguous, no unit, so
        // the grid count stands (2 rows of R) and CELLROW 1 is the bottom row.
        let u = infer_cell_row_unit([(false, max_declared_cell_row(&e2_right(1, -1)), 2 * R),
                                     (false, 0, R)], &std::collections::BTreeSet::from([R, 2 * R]), false);
        assert_eq!(u, 0);
        assert_eq!(edge_num_rows(2, u, 2 * R, Some(2 * R)), (2, false));
        assert_eq!(right_edge(2 * R, &e2_right(1, -1), 2), (760, 0, 760, R));
        // Case 2: HALFROW 3 declares 2 rows → 2R / 2 = R, a row height of the floorplan → unit R.
        assert_eq!(max_declared_cell_row(&e2_right(-1, 3)), 2);
        let mixed = [(false, 1, R / 2), (false, 0, R / 2), (false, 1, 2 * R), (false, 2, 2 * R), (false, 1, 3 * R / 2)];
        assert_eq!(infer_cell_row_unit(mixed, &heights, false), R);
        // The smallest qualifying candidate wins; one not equal to a row height is ignored.
        assert_eq!(infer_cell_row_unit([(false, 2, 4 * R), (false, 2, 2 * R)], &heights, false), R);
        assert_eq!(infer_cell_row_unit([(false, 3, 2 * R)], &heights, false), 0, "2R/3 is no row height");
        // ROWPATTERN-site masters, hybrid rows, and a single row height all disable it.
        assert_eq!(infer_cell_row_unit([(true, 2, 2 * R)], &heights, false), 0);
        assert_eq!(infer_cell_row_unit([(false, 2, 2 * R)], &heights, true), 0);
        assert_eq!(infer_cell_row_unit([(false, 2, 2 * R)], &std::collections::BTreeSet::from([R]), false), 0);
    }

    #[test]
    fn halfrow_and_cellrow_edges_are_cut_in_the_library_unit() {
        // Floorplan rows R/2, R, 2R: the grid row is R/2, the mixed library's unit R.
        let unit = R;
        // HALFROW 3 of a 2R master: 2 rows of R, half-row R/2 → [R, 3R/2]. With the grid's 4 rows
        // (the old count) it was [R/2, 3R/4] — the gtest's violates(m_hr, …, 0/R) flips.
        let (rows, warn) = edge_num_rows(4, unit, 2 * R, Some(2 * R));
        assert_eq!((rows, warn), (2, false));
        assert_eq!(right_edge(2 * R, &e2_right(-1, 3), rows), (760, R, 760, 3 * R / 2));
        assert_ne!(right_edge(2 * R, &e2_right(-1, 3), 4), (760, R, 760, 3 * R / 2), "old count");
        // CELLROW 1 of a 2R master: the bottom R.
        assert_eq!(right_edge(2 * R, &e2_right(1, -1), 2), (760, 0, 760, R));
        // Not divisible by the unit (R/2 and 3R/2 masters): the grid count, as before.
        assert_eq!(edge_num_rows(1, unit, R / 2, Some(R / 2)), (1, false));
        assert_eq!(edge_num_rows(3, unit, 3 * R / 2, Some(R / 2)), (3, false));
        assert_eq!(right_edge(3 * R / 2, &e2_right(1, -1), 3), (760, 0, 760, R / 2));
    }

    #[test]
    fn a_unit_giving_one_row_to_a_multi_row_master_falls_back_with_dpl_1283() {
        // Unit R, an R-tall master on an R/2 site: the grid counts 2, the unit 1 — grid wins, warned.
        assert_eq!(edge_num_rows(2, R, R, Some(R / 2)), (2, true));
        // Its own site as tall as itself: a genuine one-row master, no fallback.
        assert_eq!(edge_num_rows(2, R, R, Some(R)), (1, false));
        // No site at all: no fallback either.
        assert_eq!(edge_num_rows(2, R, R, None), (1, false));
    }

    #[test]
    fn edges_meeting_only_at_a_corner_are_not_compared() {
        // ⛔ `query_rect.overlaps(edge2)` is STRICT. A cell's left side on one row and a
        // neighbour's side at the SAME x on the row below touch only at the corner: measured on
        // upstream's `edge_spacing` — the reference passes it, and reading `overlaps` as inclusive
        // made it a distance-0 violation. Side by side on one row, the same pair does violate.
        let table = EdgeSpacingTable::build(&[("E".into(), "E".into(), 200, false, false)]);
        let mine = [(0usize, (11400, 14000, 11400, 16800))];
        let below = vec![(0usize, (11400, 11200, 11400, 14000))];
        let beside = vec![(0usize, (11400, 14000, 11400, 16800))];
        let run = |theirs: Vec<(usize, EdgeBox)>| check_edge_spacing(
            &table, 0, &mine, &|v| v / 380, &|v| (v + 379) / 380, &|v| v / 2800 + 1,
            &|x, _| (x == 30).then_some(1), &move |_| theirs.clone());
        assert!(run(below), "corner contact: no parallel run, no comparison");
        assert!(!run(beside), "a parallel run at distance 0 < 200 violates");
    }

    #[test]
    fn the_matrix_matches_the_table_in_the_source() {
        use Class::*;
        use PairRule::*;
        //     CR WT BL SP
        // CR   P  P  P  O
        assert_eq!(pair_rule(Cr, Cr), NoPaddedOverlap);
        assert_eq!(pair_rule(Cr, Wt), NoPaddedOverlap);
        assert_eq!(pair_rule(Cr, Bl), NoPaddedOverlap);
        assert_eq!(pair_rule(Cr, Sp), NoOverlap);
        // WT   P  O  P  O   — ⛔ well-tap against well-tap is the exception
        assert_eq!(pair_rule(Wt, Cr), NoPaddedOverlap);
        assert_eq!(pair_rule(Wt, Wt), NoOverlap);
        assert_eq!(pair_rule(Wt, Bl), NoPaddedOverlap);
        assert_eq!(pair_rule(Wt, Sp), NoOverlap);
        // BL   P  P  -  O
        assert_eq!(pair_rule(Bl, Cr), NoPaddedOverlap);
        assert_eq!(pair_rule(Bl, Wt), NoPaddedOverlap);
        assert_eq!(pair_rule(Bl, Bl), OverlapAllowed);
        assert_eq!(pair_rule(Bl, Sp), NoOverlap);
        // SP   O  O  O  O
        for other in [Cr, Wt, Bl, Sp] {
            assert_eq!(pair_rule(Sp, other), NoOverlap, "spacers ignore padding against {other:?}");
        }
    }

    #[test]
    fn classification_follows_the_master_type() {
        assert_eq!(classify("CORE"), Class::Cr);
        assert_eq!(classify("CORE_TIEHIGH"), Class::Cr);
        assert_eq!(classify("CORE_WELLTAP"), Class::Wt, "a well tap is NOT plain core");
        assert_eq!(classify("BLOCK_SOFT"), Class::Bl);
        assert_eq!(classify("CORE_SPACER"), Class::Sp);
        assert!(is_core_spacer("CORE SPACER") && is_core_spacer("CORE_SPACER"), "both spellings");
        assert!(!is_core_spacer("CORE") && !is_core_spacer("CORE WELLTAP"));
        assert_eq!(classify("ENDCAP_LEF58_RIGHTEDGE"), Class::Sp, "every ENDCAP variant");
        assert_eq!(classify("PAD_INPUT"), Class::Ignored);
        assert_eq!(classify("SOMETHING_NEW"), Class::Ignored, "unknown falls through as ignored");
    }

    #[test]
    fn a_cell_never_conflicts_with_itself() {
        // ⚠️ This is what lets the scan walk the cell's own footprint.
        assert!(!has_padding_conflict(Class::Cr, Class::Cr, true));
        assert!(has_padding_conflict(Class::Cr, Class::Cr, false));
    }

    #[test]
    fn padding_widens_the_scan_in_x_only() {
        // A conflicting cell one square LEFT of the footprint is caught only via left_pad;
        // the same cell one row BELOW is never scanned, because padding does not widen Y.
        let left_neighbour = |gx: i32, gy: i32| {
            Some(if (gx, gy) == (-1, 0) { (Some((Class::Cr, false)), None) } else { (None, None) })
        };
        assert!(check_padding(0, 2, 0, 1, 0, 0, Class::Cr, &left_neighbour), "no padding: clear");
        assert!(!check_padding(0, 2, 0, 1, 1, 0, Class::Cr, &left_neighbour), "left_pad sees it");

        let below = |gx: i32, gy: i32| {
            Some(if (gx, gy) == (0, -1) { (Some((Class::Cr, false)), None) } else { (None, None) })
        };
        assert!(check_padding(0, 2, 0, 1, 5, 5, Class::Cr, &below),
                "padding never widens Y, so the row below is out of scope");
    }

    #[test]
    fn a_reserved_square_conflicts_even_with_no_occupant() {
        // ⚠️ padding_reserved_by is how a fixed cell's spacing claim is honoured.
        let reserved = |_: i32, _: i32| Some((None, Some((Class::Cr, false))));
        assert!(!check_padding(0, 1, 0, 1, 0, 0, Class::Cr, &reserved));
    }

    #[test]
    fn off_grid_squares_are_skipped_not_failed() {
        // ℹ️ That is the core edge, not a violation.
        let off = |_: i32, _: i32| None;
        assert!(check_padding(0, 4, 0, 2, 3, 3, Class::Cr, &off));
    }

    #[test]
    fn a_blocked_layer_the_cell_uses_fails_it() {
        let m2 = 1 << 2;
        let m3 = 1 << 3;
        let blocked = |gx: i32, _: i32| Some((if gx == 1 { m2 } else { 0 }, 0));
        assert!(!check_blocked_layers(0, 3, 0, 1, m2, 0, &blocked, &|_| false), "the cell uses M2, M2 is blocked");
        assert!(check_blocked_layers(0, 3, 0, 1, m3, 0, &blocked, &|_| false), "it uses M3 only: clear");
        assert!(check_blocked_layers(0, 1, 0, 1, m2, 0, &blocked, &|_| false), "square 1 is outside the footprint");
    }

    // Rule (checkBlockedLayers, fb9d98e5fe): the via-metal pixel mask only FILTERS. A pin layer met
    // under the footprint sends the cell to the exact shape test, level by level; a pin layer the
    // squares do not carry never reaches it, and a layer the cell has no pin on is ignored.
    #[test]
    fn via_metal_is_a_coarse_filter_then_an_exact_pin_test() {
        let m3 = 1 << 3;
        let squares = |gx: i32, _: i32| Some((0, if gx == 2 { m3 } else { 0 }));
        let asked = std::cell::RefCell::new(Vec::new());
        let hit = |l: usize| { asked.borrow_mut().push(l); true };
        assert!(!check_blocked_layers(0, 3, 0, 1, 0, m3, &squares, &hit), "M3 pin, M3 via metal, shape hits");
        assert_eq!(*asked.borrow(), vec![3]);
        assert!(check_blocked_layers(0, 3, 0, 1, 0, m3, &squares, &|_| false), "same squares, the shapes miss");
        asked.borrow_mut().clear();
        assert!(check_blocked_layers(0, 2, 0, 1, 0, m3, &squares, &hit), "the footprint stops before square 2");
        assert!(check_blocked_layers(0, 3, 0, 1, 0, 1 << 2, &squares, &hit), "an M2 pin is not tested against M3 metal");
        assert!(asked.borrow().is_empty(), "neither reached the exact test");
    }

    // Rules (markBlocked + overlapsPinBlockage): via metal minus stripe metal, grown by spacing − 1,
    // and TOUCHING counts. The reference trace (blocked_via_layers, asap7 M3, spacing 18 → bloat 17):
    // blockage 1130 236 1254 304; m3_cell's pin at x 1080 is 1179 50 1197 260 → hit.
    #[test]
    fn via_metal_outside_the_stripe_is_the_blockage_and_touching_is_a_hit() {
        let left = rects_minus(&[(0, 0, 100, 40)], &[(0, 0, 100, 10), (60, 0, 100, 40)]);
        let area: i64 = left.iter().map(|r| (r.2 - r.0) as i64 * (r.3 - r.1) as i64).sum();
        assert_eq!(area, 60 * 30, "an L of stripe removed from the via landing");
        assert!(rects_minus(&[(0, 0, 10, 10)], &[(0, 0, 10, 10)]).is_empty(), "a via wholly on its stripe leaves nothing");
        assert_eq!(rects_minus(&[(0, 0, 10, 10)], &[(10, 0, 20, 10)]), vec![(0, 0, 10, 10)], "a shared edge removes nothing");
        assert!(rects_touch((1130, 236, 1254, 304), (1179, 50, 1197, 260)));
        assert!(rects_touch((1130, 236, 1254, 304), (1179, 50, 1197, 236)), "touching the grown edge is a hit");
        assert!(!rects_touch((1130, 236, 1254, 304), (1179, 50, 1197, 235)));
    }

    // Rule (createMaster, f4798386d5): pin shapes from every NON-SUPPLY terminal, connected or not,
    // routing levels 1..=3 only; pin_layers = the levels holding one.
    #[test]
    fn pin_shapes_skip_supply_terminals_and_high_levels() {
        let terms: Vec<(String, String)> = [("A", "SIGNAL"), ("VDD", "POWER"), ("VSS", "GROUND"), ("Y", "SIGNAL")]
            .iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        let boxes = |t: &str| match t {
            "A" => vec![(3, (1, 2, 3, 4)), (4, (0, 0, 9, 9))],
            "Y" => vec![(1, (5, 6, 7, 8))],
            _ => vec![(2, (0, 0, 1, 1))],
        };
        let (shapes, mask) = master_pin_shapes(&terms, &boxes);
        assert_eq!(shapes[3], vec![((1, 2, 3, 4), 0)], "A is terminal 0");
        assert_eq!(shapes[1], vec![((5, 6, 7, 8), 3)], "Y is terminal 3");
        assert!(shapes[2].is_empty(), "M2 shapes belong to VDD/VSS only");
        assert_eq!(mask, (1 << 1) | (1 << 3));
    }

    #[test]
    fn one_site_gap_is_off_unless_asked_for() {
        // ⚠️ A design that never enables it is never checked.
        let always_bad = |_: i32, _: i32| Some(true);
        assert!(check_one_site_gap(false, 0, 1, 0, 1, EdgeReading::OffGridIsOccupied,
                                   &always_bad));
    }

    #[test]
    fn exactly_one_empty_site_between_two_cells_is_the_violation() {
        // Cell occupies [0,1). Square 2 is empty, square 3 holds a cell -> a one-site gap.
        let occ = |gx: i32, _: i32| Some(matches!(gx, 3));
        assert!(!check_one_site_gap(true, 0, 2, 0, 1, EdgeReading::OffGridIsEmpty, &occ));
        // Move the neighbour one further out and the gap is two sites: legal.
        let occ2 = |gx: i32, _: i32| Some(matches!(gx, 4));
        assert!(check_one_site_gap(true, 0, 2, 0, 1, EdgeReading::OffGridIsEmpty, &occ2));
    }

    #[test]
    fn the_gap_is_checked_on_the_left_side_too() {
        // ⚠️ Added after a mutation that changed the LEFT neighbour distance survived: the
        // right-side test alone cannot catch it. Cell at [5,7); square 4 empty, square 3 holds a
        // cell -> a one-site gap on the left.
        let occ = |gx: i32, _: i32| Some(matches!(gx, 3));
        assert!(!check_one_site_gap(true, 5, 7, 0, 1, EdgeReading::OffGridIsEmpty, &occ));
        // One further out is a two-site gap: legal.
        let occ2 = |gx: i32, _: i32| Some(matches!(gx, 2));
        assert!(check_one_site_gap(true, 5, 7, 0, 1, EdgeReading::OffGridIsEmpty, &occ2));
    }

    #[test]
    fn the_two_upstream_readings_disagree_at_the_core_edge() {
        // ⛔ The cell sits at [0,2); square 2 is empty and square 3 is OFF THE GRID.
        // PlacementDRC calls off-grid occupied, so this is a violation; Place.cpp does not.
        let occ = |gx: i32, _: i32| if gx >= 3 { None } else { Some(false) };
        assert!(!check_one_site_gap(true, 0, 2, 0, 1, EdgeReading::OffGridIsOccupied, &occ),
                "PlacementDRC's reading flags it");
        assert!(check_one_site_gap(true, 0, 2, 0, 1, EdgeReading::OffGridIsEmpty, &occ),
                "Place.cpp's reading does not");
    }

    fn rules() -> Vec<(String, String, i32, bool, bool)> {
        vec![
            ("A".into(), "B".into(), 100, false, false),
            ("A".into(), "C".into(), 250, false, false),
            ("B".into(), "B".into(), 40, true, false),
        ]
    }

    #[test]
    fn the_table_is_symmetric_and_indexed_in_encounter_order() {
        let t = EdgeSpacingTable::build(&rules());
        // A first (first rule's first edge), then B, then C.
        assert_eq!(t.index_of("A"), Some(0));
        assert_eq!(t.index_of("B"), Some(1));
        assert_eq!(t.index_of("C"), Some(2));
        assert_eq!(t.index_of("Z"), None);
        // Both halves are filled by each rule.
        assert_eq!(t.entry(0, 1).spc, 100);
        assert_eq!(t.entry(1, 0).spc, 100, "the relation is symmetric");
    }

    #[test]
    fn an_empty_technology_table_skips_the_check_entirely() {
        // ⚠️ checkEdgeSpacing returns true before doing anything when there are no rules.
        assert!(EdgeSpacingTable::build(&[]).is_empty());
        assert!(!EdgeSpacingTable::build(&rules()).is_empty());
    }

    #[test]
    fn the_query_radius_is_the_max_spacing_plus_one() {
        // ⛔ The +1 exists so an EXACT rule at distance == spc is still inside the query.
        let t = EdgeSpacingTable::build(&rules());
        assert_eq!(t.max_spacing(0), 250, "A's widest demand is against C");
        assert_eq!(t.query_radius(0), 251);
    }

    #[test]
    fn an_exact_rule_fires_only_at_the_stated_distance() {
        // ⛔ Not "at least" — closer passes, farther passes, only equal is forbidden.
        let exact = EdgeSpacingEntry { spc: 40, is_exact: true, except_abutted: false };
        assert!(!edge_spacing_violation(39, exact), "closer than the exact distance is fine");
        assert!(edge_spacing_violation(40, exact), "exactly the stated distance is the violation");
        assert!(!edge_spacing_violation(41, exact));

        let normal = EdgeSpacingEntry { spc: 40, is_exact: false, except_abutted: false };
        assert!(edge_spacing_violation(39, normal), "an ordinary rule is a minimum");
        assert!(!edge_spacing_violation(40, normal));
    }

    #[test]
    fn a_vertical_edge_bloats_horizontally() {
        // ⚠️ The search widens ACROSS the gap the edge faces, not along the edge.
        assert_eq!(query_rect((10, 0, 10, 100), 5, true), (5, 0, 15, 100));
        assert_eq!(query_rect((0, 10, 100, 10), 5, false), (0, 5, 100, 15));
    }

    #[test]
    fn the_distance_is_the_span_of_the_merged_boxes() {
        // Two zero-width vertical edges at x=10 and x=30: the merged span is 20.
        assert_eq!(edge_distance((10, 0, 10, 50), (30, 0, 30, 50), true), 20);
        // Horizontal edges at y=10 and y=45 -> 35.
        assert_eq!(edge_distance((0, 10, 50, 10), (0, 45, 50, 45), false), 35);
    }

    #[test]
    fn spacers_and_blocks_behave_as_the_table_says() {
        // A spacer beside a core cell is fine even with padding demanded.
        let spacer = |_: i32, _: i32| Some((Some((Class::Sp, false)), None));
        assert!(check_padding(0, 1, 0, 1, 2, 2, Class::Cr, &spacer));
        // Two blocks may overlap outright.
        let block = |_: i32, _: i32| Some((Some((Class::Bl, false)), None));
        assert!(check_padding(0, 1, 0, 1, 0, 0, Class::Bl, &block));
        // But a block against a core cell may not.
        assert!(!check_padding(0, 1, 0, 1, 0, 0, Class::Cr, &block));
    }
}

/// `PlacementDRC::checkDRC` — all four checks, in upstream's fast-path order.
///
/// ⛔ **Cheapest first, bailing on the first failure**: blocked layers → one-site gap → padding →
/// edge spacing. ⚠️ Upstream's *debug* path runs all four in a different order so a report can
/// show each; the two orders are only interchangeable because the checks are independent, and this
/// takes the fast one.
pub struct DrcVerdict {
    pub blocked_layers: bool,
    pub one_site_gap: bool,
    pub padding: bool,
    pub edge_spacing: bool,
}

impl DrcVerdict {
    pub fn ok(&self) -> bool {
        self.blocked_layers && self.one_site_gap && self.padding && self.edge_spacing
    }

    /// `countDRCViolations` — how many of the four fail.
    ///
    /// ⚠️ **A COUNT, not a boolean.** `findBestLocation` multiplies it by the escalating penalty,
    /// so a position failing two rules must cost more than one failing a single rule — collapsing
    /// it to 0/1 would make those positions indistinguishable.
    pub fn count(&self) -> i32 {
        [self.blocked_layers, self.one_site_gap, self.padding, self.edge_spacing]
            .iter()
            .filter(|ok| !**ok)
            .count() as i32
    }
}

#[cfg(test)]
mod verdict_tests {
    use super::*;

    fn v(bl: bool, gap: bool, pad: bool, edge: bool) -> DrcVerdict {
        DrcVerdict { blocked_layers: bl, one_site_gap: gap, padding: pad, edge_spacing: edge }
    }

    #[test]
    fn all_four_must_pass() {
        assert!(v(true, true, true, true).ok());
        for i in 0..4 {
            let mut f = [true; 4];
            f[i] = false;
            assert!(!v(f[0], f[1], f[2], f[3]).ok(), "check {i} alone must fail the verdict");
        }
    }

    #[test]
    fn the_count_distinguishes_one_violation_from_several() {
        // ⚠️ findBestLocation multiplies this by the escalating penalty, so 2 must outrank 1.
        assert_eq!(v(true, true, true, true).count(), 0);
        assert_eq!(v(false, true, true, true).count(), 1);
        assert_eq!(v(false, false, true, true).count(), 2);
        assert_eq!(v(false, false, false, false).count(), 4);
    }
}

// ── binding the rules to a database ──────────────────────────────────────────────────────────

/// Routing level per layer name, as `dbTechLayer::getRoutingLevel()` defines it.
///
/// ⛔ **The 1-based index among ROUTING layers in tech order** — cut layers are skipped but do not
/// consume a number. That is OpenDB's own definition, not an approximation of it.
///
/// ⚠️ Derived rather than read, because the bindings expose no `getRoutingLevel`. It is correct
/// only while `nth_layer_name` yields tech order; [`routing_level_sanity`] states what a caller
/// must check on a real technology before trusting it.
pub fn routing_levels(layers: &[(String, String)]) -> std::collections::HashMap<String, i32> {
    let mut out = std::collections::HashMap::new();
    let mut level = 0;
    for (name, ty) in layers {
        if ty.eq_ignore_ascii_case("ROUTING") {
            level += 1;
            out.insert(name.clone(), level);
        }
    }
    out
}

/// Does a derived routing-level map look like a real technology's?
///
/// 🔑 **A derivation needs a witness.** Levels must start at 1 and be contiguous — a map that
/// skips a number means `nth_layer_name` did not give tech order, and every `blocked_layers` bit
/// computed from it would be off by that much, silently.
pub fn routing_level_sanity(levels: &std::collections::HashMap<String, i32>) -> Result<(), String> {
    if levels.is_empty() {
        return Err("no ROUTING layers in the technology".into());
    }
    let mut seen: Vec<i32> = levels.values().copied().collect();
    seen.sort_unstable();
    for (i, &l) in seen.iter().enumerate() {
        if l != i as i32 + 1 {
            return Err(format!("routing levels are not contiguous from 1: got {seen:?}"));
        }
    }
    Ok(())
}

/// `Node::addUsedLayer` — the layer bitmask a master's pins occupy.
///
/// ⛔ **Transcribed, including both surprises:**
///
/// - ROUTING layers **only**, and only those with `routing_level <= 3`. A pin on M4 contributes
///   nothing, so this is about the low layers a power strap could collide with.
/// - each qualifying layer sets **TWO** bits, `level` and `level + 1` — upstream's comment says
///   "for via access from above". So a master with an M1 pin reads as using M1 AND M2.
///
/// ⚠️ The `<= 3` test is on the layer's own level, applied BEFORE the `+1`, so an M3 pin sets
/// bit 4 even though nothing on level 4 is ever tested against it.
pub fn used_layers(pin_layer_levels: impl Iterator<Item = i32>) -> u32 {
    let mut mask = 0u32;
    for level in pin_layer_levels {
        if level > 3 {
            continue;
        }
        mask |= 1 << level;
        mask |= 1 << (level + 1);
    }
    mask
}

/// Does a special-wire box contribute to `pixel.blocked_layers`?
///
/// `Grid::markBlocked`, transcribed: ROUTING layers with `1 < level <= 3` — so **M2 and M3 only**,
/// M1 explicitly excluded — and ⛔ **only wires that are not HORIZONTAL**, because a horizontal
/// strap runs along a row rather than across it.
///
/// ⛔ `odb::Rect::getDir()` is `DX < DY ? vertical : horizontal` — so a SQUARE box is HORIZONTAL
/// and does NOT block. This comment once said the opposite ("wider than tall is horizontal"), read
/// from the rule's intent rather than from `geom.h`; the constructed witness
/// `dpl-witness.py blocked_square_m2` showed the reference passing a cell under a square M2 box
/// that this reported blocked.
pub fn blocks_layer(routing_level: i32, w: i64, h: i64) -> bool {
    if routing_level <= 1 || routing_level > 3 {
        return false;
    }
    // `getDir() == vertical` ⟺ `dx < dy`; anything else, a square included, is horizontal.
    w < h
}

#[cfg(test)]
mod binding_tests {
    use super::*;

    fn tech() -> Vec<(String, String)> {
        [("li1", "ROUTING"), ("mcon", "CUT"), ("met1", "ROUTING"), ("via", "CUT"),
         ("met2", "ROUTING"), ("via2", "CUT"), ("met3", "ROUTING")]
            .iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn cut_layers_do_not_consume_a_routing_level() {
        let l = routing_levels(&tech());
        assert_eq!(l["li1"], 1);
        assert_eq!(l["met1"], 2);
        assert_eq!(l["met3"], 4);
        assert!(!l.contains_key("mcon"), "a CUT layer has no routing level");
        assert!(routing_level_sanity(&l).is_ok());
    }

    #[test]
    fn a_gap_in_the_levels_is_reported_not_used() {
        // ⛔ The failure this guard exists for: levels that did not come from tech order.
        let mut l = std::collections::HashMap::new();
        l.insert("met1".to_string(), 1);
        l.insert("met3".to_string(), 3);
        assert!(routing_level_sanity(&l).is_err(), "1,3 is not contiguous");
        assert!(routing_level_sanity(&std::collections::HashMap::new()).is_err());
    }

    #[test]
    fn a_pin_sets_its_own_level_and_the_one_above() {
        // ⚠️ "for via access from above" — one pin, two bits.
        assert_eq!(used_layers([1].into_iter()), (1 << 1) | (1 << 2));
        assert_eq!(used_layers([3].into_iter()), (1 << 3) | (1 << 4));
    }

    #[test]
    fn a_pin_above_level_three_contributes_nothing() {
        assert_eq!(used_layers([4].into_iter()), 0);
        assert_eq!(used_layers([4, 9].into_iter()), 0);
        // ⚠️ And it does not suppress the others in the same master.
        assert_eq!(used_layers([4, 2].into_iter()), (1 << 2) | (1 << 3));
    }

    #[test]
    fn only_vertical_m2_and_m3_special_wires_block() {
        assert!(blocks_layer(2, 100, 900), "vertical M2 strap blocks");
        assert!(blocks_layer(3, 100, 900), "vertical M3 strap blocks");
        assert!(!blocks_layer(2, 900, 100), "a HORIZONTAL strap runs along a row: no block");
        assert!(!blocks_layer(1, 100, 900), "M1 is excluded by `level <= 1`");
        assert!(!blocks_layer(4, 100, 900), "M4 is excluded by `level > 3`");
    }

    #[test]
    fn a_square_wire_box_is_horizontal_and_does_not_block() {
        // ⛔ `Rect::getDir`: `DX < DY ? vertical : horizontal` — a square is HORIZONTAL. Witnessed:
        // the reference passes a cell under a square M2 box (`blocked_square_m2`).
        assert!(!blocks_layer(2, 500, 500));
        assert!(blocks_layer(2, 499, 500), "one DBU taller than wide: vertical, blocks");
    }
}

// ── power-rail alignment ─────────────────────────────────────────────────────────────────────

/// `Architecture::Row::Power_*` — which supply a rail carries.
///
/// ⚠️ **`Unknown` is not a third value to compare; it is a WILDCARD.** Every comparison in
/// `powerCompatible` treats an unknown on either side as a match, so a technology whose power
/// intent cannot be read degenerates to "always compatible" rather than "never".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Power {
    Unknown,
    Vdd,
    Vss,
}

/// `getMasterPwrs` — a master's top and bottom supply, from its POWER/GROUND pin geometry.
///
/// Takes the Y CENTRE of every pin box on a **ROUTING** layer (wells, implants and cuts are
/// skipped) and asks which supply reaches highest and which reaches lowest.
///
/// ⛔ **Both a power AND a ground pin must be present**, or both rails are `Unknown`. A master
/// with only a VDD pin says nothing about its bottom rail.
///
/// ⚠️ Returns `(top, bottom)` — upstream's order, and the call site immediately assigns
/// `setTopPowerType(first)`, `setBottomPowerType(second)`. Reversing them silently flips every
/// row's parity.
pub fn master_power(pwr_y_centres: &[i32], gnd_y_centres: &[i32]) -> (Power, Power) {
    if pwr_y_centres.is_empty() || gnd_y_centres.is_empty() {
        return (Power::Unknown, Power::Unknown);
    }
    let (min_p, max_p) = (
        *pwr_y_centres.iter().min().unwrap(), *pwr_y_centres.iter().max().unwrap());
    let (min_g, max_g) = (
        *gnd_y_centres.iter().min().unwrap(), *gnd_y_centres.iter().max().unwrap());
    let top = if max_p > max_g { Power::Vdd } else { Power::Vss };
    let bot = if min_p < min_g { Power::Vdd } else { Power::Vss };
    (top, bot)
}

/// `orientFlipsY` — does this orientation swap a master's top and bottom rails?
///
/// ⚠️ **`None` for the rotations**, and the caller LEAVES THE ROW UNKNOWN rather than guessing.
/// `MY` mirrors about Y, which does not touch the rails, so it groups with `R0`.
pub fn orient_flips_y(orient: &str) -> Option<bool> {
    match orient {
        "MX" | "FS" | "R180" | "S" => Some(true),
        "R0" | "N" | "MY" | "FN" => Some(false),
        // R90 / R270 / MXR90 / MYR90 — a rotation, so the rails are not top-and-bottom any more.
        _ => None,
    }
}

/// `inferR0RowPower` — the whole design's R0 rail convention, from the first master that shows it.
///
/// ⛔ **The FIRST single-height CORE master whose top and bottom differ wins**, in the block's own
/// instance order. Not a vote, not the commonest — the first. So the answer depends on instance
/// order, which is why it must be iterated in the same order the reference does.
///
/// Returns `(top, bottom)` for a row at `R0`, or both `Unknown` if no master settles it — in
/// which case upstream leaves EVERY row unknown and `powerCompatible` becomes a no-op.
pub fn infer_r0_row_power(candidates: impl Iterator<Item = (Power, Power)>) -> (Power, Power) {
    for (top, bot) in candidates {
        if bot != Power::Unknown && top != Power::Unknown && bot != top {
            return (top, bot);
        }
    }
    (Power::Unknown, Power::Unknown)
}

/// The `(bottom, top)` a row carries, given the design's R0 convention and the row's orientation.
///
/// ⚠️ **A row whose orientation is a rotation keeps `Unknown`** — `orientFlipsY` returns nullopt
/// and upstream `continue`s past the row without assigning.
pub fn row_power(r0_top: Power, r0_bot: Power, orient: &str) -> (Power, Power) {
    match orient_flips_y(orient) {
        Some(true) => (r0_top, r0_bot),
        Some(false) => (r0_bot, r0_top),
        None => (Power::Unknown, Power::Unknown),
    }
}

/// `Architecture::powerCompatible` — may this cell start in this row?
///
/// Returns `(compatible, flip)`.
///
/// ⛔ **A single-height cell is ALWAYS compatible.** The single-height branch computes `flip` and
/// then `return true` unconditionally — it never refuses. Only a multi-row cell can be rejected.
/// ⚠️ That is upstream's behaviour and the comment there says as much ("beyond the current
/// goal"); transcribed rather than tightened.
///
/// For a multi-row cell: the cell's rails must match the bottom of its first row and the top of
/// its last, with `Unknown` matching anything. If not, the rails are SWAPPED and re-tested — a
/// match then means the cell is legal **flipped**.
///
/// ⛔ **A cell running off the top of the row array is refused**, before any rail is compared.
pub fn power_compatible(
    cell_bot: Power, cell_top: Power,
    row_lo: usize, rows_spanned: usize, num_rows: usize,
    row_bottom_power: &dyn Fn(usize) -> Power,
    row_top_power: &dyn Fn(usize) -> Power,
) -> (bool, bool) {
    if rows_spanned == 0 {
        return (false, false);
    }
    let hi = row_lo + rows_spanned - 1;
    if hi >= num_rows {
        return (false, false); // off the top of the chip
    }
    let (row_bot, row_top) = (row_bottom_power(row_lo), row_top_power(hi));

    if hi == row_lo {
        // Single height: `flip` is computed, and the answer is `true` regardless.
        let flip = (cell_bot != row_bot && cell_bot != Power::Unknown
                    && row_bot != Power::Unknown)
            || (cell_top != row_top && cell_top != Power::Unknown && row_top != Power::Unknown);
        return (true, flip);
    }

    let matches = |c: Power, r: Power| c == r || c == Power::Unknown || r == Power::Unknown;
    if matches(cell_bot, row_bot) && matches(cell_top, row_top) {
        return (true, false);
    }
    if matches(cell_top, row_bot) && matches(cell_bot, row_top) {
        return (true, true); // legal, but only flipped
    }
    (false, false)
}

#[cfg(test)]
mod power_tests {
    use super::*;
    use Power::{Unknown, Vdd, Vss};

    #[test]
    fn a_master_needs_both_a_power_and_a_ground_pin() {
        // ⛔ One supply alone says nothing about the other rail.
        assert_eq!(master_power(&[100], &[]), (Unknown, Unknown));
        assert_eq!(master_power(&[], &[0]), (Unknown, Unknown));
        assert_eq!(master_power(&[], &[]), (Unknown, Unknown));
    }

    #[test]
    fn the_supply_reaching_highest_is_the_top_rail() {
        // VDD at the top of the cell, VSS at the bottom — the ordinary R0 standard cell.
        assert_eq!(master_power(&[2800], &[0]), (Vdd, Vss));
        // Flipped: VSS on top.
        assert_eq!(master_power(&[0], &[2800]), (Vss, Vdd));
    }

    #[test]
    fn the_extremes_decide_not_the_pin_count() {
        // ⚠️ min/max, so a cell with many mid-height VDD boxes and one high VSS reads VSS on top.
        assert_eq!(master_power(&[1000, 1200, 1400], &[0, 2800]), (Vss, Vss));
    }

    #[test]
    fn a_rotation_leaves_the_row_unknown() {
        // ⛔ Not "assume R0" — upstream skips the row entirely.
        assert_eq!(orient_flips_y("R90"), None);
        assert_eq!(row_power(Vdd, Vss, "R90"), (Unknown, Unknown));
        // MY mirrors about Y and does NOT swap the rails.
        assert_eq!(orient_flips_y("MY"), Some(false));
        assert_eq!(row_power(Vdd, Vss, "MY"), (Vss, Vdd));
        assert_eq!(row_power(Vdd, Vss, "FS"), (Vdd, Vss), "MX/FS swaps them");
    }

    #[test]
    fn the_first_master_that_settles_it_wins() {
        // ⛔ First, not commonest — masters that say nothing are skipped, not counted.
        let c = [(Unknown, Unknown), (Vdd, Vdd), (Vss, Vdd), (Vdd, Vss)];
        assert_eq!(infer_r0_row_power(c.into_iter()), (Vss, Vdd),
                   "the third entry is the first with two known, different rails");
        assert_eq!(infer_r0_row_power([(Vdd, Vdd)].into_iter()), (Unknown, Unknown),
                   "equal rails settle nothing");
    }

    #[test]
    fn a_single_height_cell_is_never_refused() {
        // ⛔ The single-height branch returns true unconditionally, mismatch or not.
        let bot = |_: usize| Vss;
        let top = |_: usize| Vdd;
        assert_eq!(power_compatible(Vss, Vdd, 0, 1, 4, &bot, &top), (true, false));
        let (ok, flip) = power_compatible(Vdd, Vss, 0, 1, 4, &bot, &top);
        assert!(ok, "still compatible");
        assert!(flip, "but it wants flipping");
    }

    #[test]
    fn a_multi_row_cell_on_the_wrong_parity_is_refused_unless_flipping_fixes_it() {
        // Rows alternate: even rows VSS at the bottom, VDD on top; odd rows the reverse.
        let bot = |r: usize| if r.is_multiple_of(2) { Vss } else { Vdd };
        let top = |r: usize| if r.is_multiple_of(2) { Vdd } else { Vss };
        // A double-height cell VSS-bottom / VSS-top spanning rows 0..1: row 0 bottom is VSS ✓,
        // row 1 top is VSS ✓.
        assert_eq!(power_compatible(Vss, Vss, 0, 2, 4, &bot, &top), (true, false));
        // Starting at row 1 instead: bottom VDD, top VDD — the cell's VSS/VSS matches neither
        // way round.
        assert_eq!(power_compatible(Vss, Vss, 1, 2, 4, &bot, &top), (false, false));
        // ⚠️ A TWO-row span in an alternating stack has the same supply at both ends
        // (`bot(0)` and `top(1)` are both VSS), so flipping can never rescue a mismatch there.
        assert_eq!(power_compatible(Vdd, Vss, 0, 2, 4, &bot, &top), (false, false));
        // A THREE-row span is what exercises the flip: `bot(0)` is VSS and `top(2)` is VDD, so a
        // VDD-bottom / VSS-top cell matches only the other way round.
        assert_eq!(power_compatible(Vdd, Vss, 0, 3, 4, &bot, &top), (true, true));
        assert_eq!(power_compatible(Vss, Vdd, 0, 3, 4, &bot, &top), (true, false),
                   "the same span the right way round needs no flip");
    }

    #[test]
    fn unknown_matches_anything() {
        // ⚠️ The wildcard, and why an unreadable technology degenerates to always-compatible.
        let bot = |_: usize| Vss;
        let top = |_: usize| Vdd;
        assert_eq!(power_compatible(Unknown, Unknown, 0, 2, 4, &bot, &top), (true, false));
        let u = |_: usize| Unknown;
        assert_eq!(power_compatible(Vdd, Vdd, 0, 2, 4, &u, &u), (true, false));
    }

    #[test]
    fn a_cell_running_off_the_top_is_refused_before_any_rail_is_read() {
        // ⛔ The bounds test comes FIRST, so it fires even where the rails would have matched.
        let bot = |_: usize| Unknown;
        let top = |_: usize| Unknown;
        assert_eq!(power_compatible(Unknown, Unknown, 3, 2, 4, &bot, &top), (false, false));
    }
}
