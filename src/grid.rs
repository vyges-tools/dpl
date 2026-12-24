// SPDX-License-Identifier: Apache-2.0
//! The placement grid — `dpl::Grid`.
//!
//! Transcribed from OpenROAD `src/dpl/src/infrastructure/Grid.cpp`.
//!
//! 🔑 **This is the engine, not a helper.** `checkInRows` walks pixel validity and site
//! orientation; `checkOneSiteGaps` walks boundary pixels; `PlacementDRC` paints padding into them;
//! and `diamondDPL`'s search *is* a search over these pixels. Building it once unblocks the
//! checker's remaining families and the legalizer.
//!
//! ## The three facts that are easy to get wrong
//!
//! ⛔ **Everything is CORE-RELATIVE.** Row origins, cell positions and `getRowCoordinates()` are
//! all measured from `core.xMin()`/`core.yMin()`. Reading any of them absolutely produces answers
//! that look catastrophic rather than subtly wrong — measured elsewhere in this crate, an absolute
//! site-alignment test called all 21,340 cells of a clean design misaligned.
//!
//! ⛔ **PAD-class rows are SKIPPED.** `visitDbRows` filters them with the comment *"dpl doesn't
//! deal with pads"*. An IO ring's rows are not placement rows, and including them would invent
//! grid area that no standard cell may occupy.
//!
//! ⛔ **Grid rows are the distinct Y BOUNDARIES, not the rows.** Each `dbRow` contributes TWO
//! entries to the Y index — its origin, and its origin plus the site height — and `row_count` is
//! the number of distinct boundaries MINUS ONE. That is what supports hybrid rows of differing
//! heights; assuming one grid row per `dbRow` gives the right answer only on a uniform design.
//! ## Correlated 2026-09-02
//!
//! | design | reference | this grid |
//! | --- | --- | --- |
//! | `aes.defok` | clean | 21,340 cells, **0** `in_rows` failures |
//! | `fragmented_row04.def` | *"Placed in rows check failed (1)"* | **1**, naming `_277_` |
//!
//! 🔑 Zero false positives across 21,340 cells is the load-bearing half: a grid whose dimensions,
//! core offset or row-boundary model were wrong would light up immediately rather than subtly.
use std::collections::{BTreeMap, BTreeSet};
use vyges_opendb::Db;

/// One grid square.
#[derive(Debug, Clone, Default)]
pub struct Pixel {
    /// A row covers this square, and no hard blockage has taken it away.
    pub is_valid: bool,
    /// A cell sits here — upstream's `pixel->cell`, as the one bit most callers read.
    pub occupied: bool,
    /// WHICH cell sits here, as an index into the caller's cell table.
    ///
    /// ⛔ **Identity, not just occupancy.** Every `PlacementDRC` rule needs it: `checkPadding`
    /// asks whether the occupant's CLASS conflicts with this cell's, `checkEdgeSpacing` skips
    /// `pixel->cell == cell` and de-duplicates neighbours it has already compared, and
    /// `checkOneSiteGap` distinguishes "occupied" from "occupied by me". A boolean cannot answer
    /// any of the three.
    pub cell: Option<u32>,
    /// `pixel->padding_reserved_by` — the cell whose PADDING claims this square without its
    /// body covering it. ⚠️ A separate field upstream, and separately consulted by
    /// `checkPadding`: a square can be reserved by one cell's padding and occupied by no one.
    pub padding_reserved_by: Option<u32>,
    /// Bitmask of routing levels blocked here, `1 << level`.
    pub blocked_layers: u32,
    /// `pixel->blocked_pin_layers` — routing levels (`1 << level`) holding power VIA or patch
    /// metal outside the stripes somewhere in this square. Only a coarse filter: a cell with a pin
    /// on such a level is then tested shape by shape against [`Grid::pin_blockages`].
    pub blocked_pin_layers: u32,
    /// `pixel->group` — the placement group whose region owns this square, set by
    /// [`crate::regions::group_init_pixels`]. An index into [`crate::regions::placement_groups`].
    pub group: Option<usize>,
    /// `pixel->util` — scratch for `groupInitPixels`, which it alone reads and writes.
    pub util: f64,
}

/// The placement grid.
pub struct Grid {
    pub core: (i32, i32, i32, i32),
    pub site_width: i32,
    pub row_count: usize,
    pub row_site_count: usize,
    pixels: Vec<Vec<Pixel>>,
    /// Grid row -> the sites valid there, as `(lo, hi, site, orientation)` over x interval
    /// `[lo, hi)`.
    ///
    /// ⛔ **The orientation belongs to the (interval, SITE) entry, not to the row.** Upstream's
    /// `row_sites_` is an interval map to a `site -> orientation` table for exactly this reason:
    /// several `dbRow`s with DIFFERENT sites and DIFFERENT orientations can start at the same Y,
    /// and a multi-row master's site may be registered there with the opposite orientation to
    /// the single-height one beside it.
    ///
    /// ⚠️ Collapsing this to one orientation per row is silent on a uniform design — every row
    /// there has a single site — and wrong on a hybrid one, where the last row parsed decides
    /// the orientation of every cell in that row regardless of its master.
    row_sites: Vec<Vec<(usize, usize, String, String)>>,
    /// Core-relative Y of each grid row boundary.
    pub row_y: Vec<i32>,
    /// The orientation of the LAST row parsed at each grid row.
    ///
    /// ⚠️ **Only meaningful where a grid row has one site.** Ask
    /// [`Grid::site_orient_at`] for the orientation a particular master would take — that is
    /// keyed by site, as upstream's is.
    pub row_orient: Vec<String>,
    /// Whether `mark_blocked_layers` found any special wire to record.
    blocked_layers_populated: bool,
    /// `Grid::pin_blockages_` — per routing level (index = level, 0 unused), the power via / patch
    /// metal outside the stripes, grown by the layer's min spacing less one, core-relative. A pin
    /// shape TOUCHING one (closed test, as `bgi::intersects`) is a short the router cannot fix.
    ///
    /// 🔑 Each carries the SPECIAL NET whose metal it is (upstream `102fa081cbd`, at `4155ac3`):
    /// a pin connected to that same net may touch it — it is the pin's own power, not a short.
    pub pin_blockages: Vec<PinBlockages>,
    /// The SITE height of every row in the block, in the order the rows were read.
    ///
    /// ⛔ Kept because `uniform_row_height_` is derived from SITE heights, not from the spacing
    /// between grid-row boundaries. The two are different questions and give different answers.
    site_heights: Vec<i32>,
    /// `Grid::row_site_heights_` (OpenROAD #12448): the distinct SITE heights of the rows whose site
    /// has no ROWPATTERN. Read only by the CELLROW unit inference ([`crate::drc::CellRowUnits`]).
    row_site_heights: BTreeSet<i32>,
    /// `Grid::has_hybrid_rows_` — some row's site is hybrid.
    has_hybrid_rows: bool,
}

/// One level's pin blockages, found by place. The reference holds them in an R-tree
/// (`Grid::NetRectTree`) and asks only whether ANY blockage passes, so no order of the answers is
/// visible and buckets of [`PinBlockages::PITCH`] serve as well. A list scan cost every via of the
/// level per pin shape per candidate place: a legalization of 70k cells took most of an hour.
#[derive(Debug, Clone, Default)]
pub struct PinBlockages {
    rects: Vec<(crate::drc::EdgeBox, String)>,
    /// Bucket -> the rectangles (by index) that reach into it.
    buckets: std::collections::HashMap<(i32, i32), Vec<u32>>,
    /// The rectangles over more than [`PinBlockages::WIDE`] buckets: asked every time.
    wide: Vec<u32>,
}

impl PinBlockages {
    const PITCH: i32 = 1024;
    const WIDE: i64 = 256;

    /// The buckets a CLOSED rectangle reaches into, as inclusive `(x0, y0, x1, y1)`.
    fn span(r: crate::drc::EdgeBox) -> (i32, i32, i32, i32) {
        let b = |v: i32| v.div_euclid(Self::PITCH);
        (b(r.0), b(r.1), b(r.2), b(r.3))
    }

    pub fn push(&mut self, rect: (crate::drc::EdgeBox, String)) {
        let i = u32::try_from(self.rects.len()).expect("fewer than 2^32 blockages");
        let (x0, y0, x1, y1) = Self::span(rect.0);
        if (i64::from(x1) - i64::from(x0) + 1) * (i64::from(y1) - i64::from(y0) + 1) > Self::WIDE {
            self.wide.push(i);
        } else {
            for x in x0..=x1 {
                for y in y0..=y1 {
                    self.buckets.entry((x, y)).or_default().push(i);
                }
            }
        }
        self.rects.push(rect);
    }

    pub fn len(&self) -> usize {
        self.rects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    /// Whether `rect` touches (closed test) a blockage of another net than `pin_net`.
    pub fn touches_other_net(&self, rect: crate::drc::EdgeBox, pin_net: &str) -> bool {
        let hit = |&i: &u32| {
            let (b, net) = &self.rects[i as usize];
            crate::drc::rects_touch(*b, rect) && net != pin_net
        };
        if self.rects.is_empty() {
            return false;
        }
        let (x0, y0, x1, y1) = Self::span(rect);
        self.wide.iter().any(hit) || (x0..=x1).any(|x| (y0..=y1).any(|y| self.buckets.get(&(x, y)).is_some_and(|v| v.iter().any(hit))))
    }
}

/// One fixed network node, as `pointOffMacro` reads it: `Node::isBlock`, and its core-relative
/// bounding box `(x0, y0, x1, y1)` (`getLeft`/`getBottom` plus `getWidth`/`getHeight`).
#[derive(Debug, Clone)]
pub struct FixedCell {
    pub name: String,
    pub is_block: bool,
    pub bbox: (i32, i32, i32, i32),
}

/// `setFixedGridCells` after `initMacrosAndGrid` — which FIXED node owns each square
/// (`pixel->cell`, LAST writer in network order), for [`Grid::point_off_macro`]. Movable cells are
/// not painted: rsz's grid holds only what `importDb` fixed.
#[derive(Debug, Clone, Default)]
pub struct FixedCells {
    owner: Vec<Vec<Option<u32>>>,
    pub cells: Vec<FixedCell>,
}

impl FixedCells {
    /// `importDb` then `setFixedGridCells`: the network's nodes (`createNetwork`'s order) that are
    /// fixed — `dbInst::isFixed`, or a placed BLOCK, which `importDb` forces fixed (DPL-0404) —
    /// each painted over its `visitCellPixels(cell, true, …)` body (padding squares only reserve).
    pub fn build(db: &Db, grid: &Grid) -> Result<FixedCells, String> {
        let mut f = FixedCells { owner: vec![vec![None; grid.row_site_count]; grid.row_count], cells: Vec::new() };
        let (cx, cy) = (grid.core.0, grid.core.1);
        for inst in crate::network::network_insts(db) {
            let master = db.inst_get_master(&inst);
            // `Node::isBlock`: the master type IS `BLOCK` — not `dbMaster::isBlock`, which also
            // takes BLOCK BLACKBOX and BLOCK SOFT.
            let is_block = db.master_get_type(&master).is_ok_and(|t| t == "BLOCK");
            let status = db.inst_get_placement_status(&inst);
            if is_block && matches!(status.as_str(), "NONE" | "UNPLACED" | "") {
                return Err(format!("[ERROR DPL-0405] Macro {inst} is neither placed nor fixed. Place and fix macros before detailed placement."));
            }
            if !(crate::negotiate::status_is_fixed(&status) || is_block) {
                continue;
            }
            let b = db.inst_bbox(&inst).map_err(|e| e.to_string())?;
            if b.len() < 4 {
                continue;
            }
            let id = f.cells.len() as u32;
            f.cells.push(FixedCell { name: inst.clone(), is_block, bbox: (b[0] - cx, b[1] - cy, b[2] - cx, b[3] - cy) });
            for (xlo, ylo, xhi, yhi) in crate::fillers::cell_pixel_rects(db, grid, &inst)? {
                for gy in ylo.max(0)..yhi.min(grid.row_count as i64) {
                    for gx in xlo.max(0)..xhi.min(grid.row_site_count as i64) {
                        f.owner[gy as usize][gx as usize] = Some(id);
                    }
                }
            }
        }
        Ok(f)
    }

    /// `grid_->gridPixel(x, y)->cell` — `None` off the grid (`gridPixel` → null) or unowned.
    pub fn owner(&self, grid: &Grid, x: i64, y: i64) -> Option<&FixedCell> {
        if x < 0 || y < 0 || x as usize >= grid.row_site_count || y as usize >= grid.row_count {
            return None;
        }
        let id = (*self.owner.get(y as usize)?.get(x as usize)?)?;
        self.cells.get(id as usize)
    }

    /// A one-block map for tests: `bbox` core-relative, painted over its grid covering.
    pub fn one_block_for_test(grid: &Grid, bbox: (i32, i32, i32, i32)) -> FixedCells {
        let mut f = FixedCells { owner: vec![vec![None; grid.row_site_count]; grid.row_count], cells: Vec::new() };
        f.cells.push(FixedCell { name: "block".into(), is_block: true, bbox });
        let (xlo, ylo, xhi, yhi) = grid.covering(bbox.0, bbox.1, bbox.2 - bbox.0, bbox.3 - bbox.1);
        for gy in ylo.max(0)..yhi.min(grid.row_count as i64) {
            for gx in xlo.max(0)..xhi.min(grid.row_site_count as i64) {
                f.owner[gy as usize][gx as usize] = Some(0);
            }
        }
        f
    }
}

/// `Grid::gridX(DbuX x)` — `x / site_width`, C++ integer division, which TRUNCATES toward zero.
/// `dbuToGridFloor` is `divFloor`, the same `dividend / divisor`.
///
/// ⛔ **Not `div_euclid`.** That floors, and the two differ for a negative core-relative `x` off
/// a site boundary (`-190 / 380` is 0, its floor is -1): a cell left of the core, which an
/// unlegalized placement can hand `optimize_mirroring`. Every `gridX` / `dbuToGridFloor` site
/// goes through here.
pub fn grid_x(x: i32, site_width: i32) -> i32 {
    x / site_width
}

impl Grid {
    /// `Grid::initGrid` — allocate, mark valid from the rows, then subtract hard blockages.
    ///
    /// ⚠️ **`markHopeless`'s "hopeless" marking is deliberately NOT here.** It exists to prune the
    /// legalizer's diamond search and has no bearing on whether a placement is legal, so building
    /// it now would be untested weight. It is needed when `diamondDPL` lands, not before.
    pub fn build(db: &Db) -> Result<Grid, String> {
        let core = (
            db.block_get_core_area_x_min(),
            db.block_get_core_area_y_min(),
            db.block_get_core_area_x_max(),
            db.block_get_core_area_y_max(),
        );

        // Rows, PAD class excluded, in core-relative coordinates.
        let mut rows = Vec::new();
        let mut site_width = 0i32;
        let mut row_site_heights = BTreeSet::new();
        let mut has_hybrid_rows = false;
        for i in 0..db.num_rows().unwrap_or(0) {
            let Ok(Some((bbox, site, orient))) = db.nth_row(i) else { continue };
            // ⛔ "dpl doesn't deal with pads" — Grid::visitDbRows.
            if db.site_get_class(&site).unwrap_or_default() == "PAD" {
                continue;
            }
            let w = db.site_get_width(&site);
            if site_width == 0 {
                site_width = w;
            } else if w != site_width {
                // Upstream errors DPL-51 rather than guessing which width the grid uses.
                return Err(format!("site widths are not equal: {site_width} != {w} ({site})"));
            }
            // ⚠️ `row_get_site_count` is keyed by row NAME, not by the index `nth_row` uses.
            let name = db.nth_row_name(i).unwrap_or_default();
            let count = db.row_get_site_count(&name).max(0) as usize;
            let h = db.site_get_height(&site);
            has_hybrid_rows |= db.site_is_hybrid(&site);
            if !db.site_has_row_pattern(&site) {
                row_site_heights.insert(h);
            }
            rows.push((bbox[0] - core.0, bbox[1] - core.1, count, site, orient, h));
        }
        if rows.is_empty() {
            return Err("no rows found".into());
        }
        if site_width <= 0 {
            return Err("site width is zero".into());
        }

        // 🔑 Every row contributes its origin AND its top edge, so a design with two row heights
        // gets a boundary at each. `row_count` is boundaries minus one.
        let mut ys: BTreeSet<i32> = BTreeSet::new();
        for (_, y, _, _, _, h) in &rows {
            ys.insert(*y);
            ys.insert(*y + *h);
        }
        let row_y: Vec<i32> = ys.into_iter().collect();
        let index_of: BTreeMap<i32, usize> =
            row_y.iter().enumerate().map(|(i, y)| (*y, i)).collect();
        let row_count = row_y.len().saturating_sub(1);
        // `divFloor(core.dx, site_width)`.
        let row_site_count = ((core.2 - core.0) / site_width).max(0) as usize;

        let mut pixels = vec![vec![Pixel::default(); row_site_count]; row_count];
        let mut row_sites: Vec<Vec<(usize, usize, String, String)>> = vec![Vec::new(); row_count];
        let mut row_orient: Vec<String> = vec!["R0".into(); row_count];

        for (x, y, count, site, _orient, _h) in &rows {
            let Some(&gy) = index_of.get(y) else { continue };
            if gy >= row_count {
                continue;
            }
            let x_start = (*x / site_width).max(0) as usize;
            let x_end = (x_start + *count).min(row_site_count);
            for gx in x_start..x_end {
                pixels[gy][gx].is_valid = true;
            }
            row_sites[gy].push((x_start, x_end, site.clone(), _orient.clone()));
            row_orient[gy] = _orient.clone();
        }

        let mut g = Grid { core, site_width, row_count, row_site_count, pixels, row_sites, row_y,
                           row_orient, blocked_layers_populated: false, pin_blockages: vec![crate::grid::PinBlockages::default(); crate::drc::MAX_PIN_LEVEL as usize + 1],
                           site_heights: rows.iter().map(|r| r.5).collect(), row_site_heights, has_hybrid_rows };
        g.mark_blocked(db);
        g.mark_blocked_layers(db);
        Ok(g)
    }

    /// `Grid::markBlocked` — HARD blockages invalidate the squares they cover.
    ///
    /// ⚠️ **Soft blockages are skipped**: they discourage placement, they do not forbid it, so a
    /// cell over one is legal. Treating them as hard would fail designs the reference passes.
    fn mark_blocked(&mut self, db: &Db) {
        let boxes = db.blockage_boxes().unwrap_or_default();
        for (i, b) in boxes.iter().enumerate() {
            if db.blockage_is_soft(i) {
                continue;
            }
            let (xlo, ylo, xhi, yhi) = (b.0 - self.core.0, b.1 - self.core.1,
                                        b.2 - self.core.0, b.3 - self.core.1);
            let gx0 = (xlo / self.site_width).max(0) as usize;
            let gx1 = (((xhi + self.site_width - 1) / self.site_width).max(0) as usize)
                .min(self.row_site_count);
            for gy in self.grid_rows_covering(ylo, yhi) {
                for gx in gx0..gx1 {
                    self.pixels[gy][gx].is_valid = false;
                }
            }
        }
    }

    /// `Grid::markBlocked`'s second half — the `blocked_layers` bitmask, from SPECIAL nets.
    ///
    /// ⛔ **A different thing from `mark_blocked` above, despite sharing upstream's function.**
    /// That one invalidates squares under hard blockages; this one records WHICH low routing
    /// levels a power strap crosses, so `checkBlockedLayers` can refuse a cell whose pins need
    /// one of them. A square with `blocked_layers` set is still perfectly valid for a cell that
    /// does not use those levels.
    ///
    /// ⚠️ Silently does nothing if the routing levels cannot be derived — and that is why
    /// [`Grid::blocked_layer_status`] exists: a checker that reports "clean" from a mask that was
    /// never populated is worse than one that says it could not check.
    fn mark_blocked_layers(&mut self, db: &Db) {
        let Ok(layers) = db.layers_with_direction() else { return };
        let types: Vec<(String, String)> = layers
            .iter()
            .map(|(n, _)| (n.clone(), db.layer_get_type(n).unwrap_or_default()))
            .collect();
        let levels = crate::drc::routing_levels(&types);
        if crate::drc::routing_level_sanity(&levels).is_err() {
            return;
        }
        // ⛔ `special_wire_boxes`, not `swire_boxes`: upstream walks `net->isSpecial()` nets only,
        // skips `sbox->isVia()`, and skips `DRCFILL` ("TODO: handle patches"). The fill-oriented
        // list keeps all three, so a DRCFILL strap blocked here and not upstream — witnessed by
        // `dpl-witness.py blocked_vertical_m2_drcfill`.
        let Ok(boxes) = db.special_wire_boxes() else { return };
        for (layer_no, x0, y0, x1, y1, shape) in boxes {
            if shape == "DRCFILL" {
                continue;
            }
            let name = db.layer_name_by_number(layer_no);
            let Some(&level) = levels.get(&name) else { continue };
            if !crate::drc::blocks_layer(level, (x1 - x0) as i64, (y1 - y0) as i64) {
                continue;
            }
            let (xlo, ylo, xhi, yhi) =
                (x0 - self.core.0, y0 - self.core.1, x1 - self.core.0, y1 - self.core.1);
            let gx0 = (xlo / self.site_width).max(0) as usize;
            let gx1 = (((xhi + self.site_width - 1) / self.site_width).max(0) as usize)
                .min(self.row_site_count);
            for gy in self.grid_rows_covering(ylo, yhi) {
                for gx in gx0..gx1 {
                    self.pixels[gy][gx].blocked_layers |= 1 << level;
                }
            }
            self.blocked_layers_populated = true;
        }
        self.mark_pin_blockages(db, &levels);
    }

    /// `Grid::markBlocked`, the via-metal half (`761784900`, made geometric by `fb9d98e5fe`).
    ///
    /// Per routing level up to [`crate::drc::MAX_PIN_LEVEL`]: STRIPE metal is every special-net wire
    /// that is not a via and not `DRCFILL`; VIA metal is every special-net via's boxes on that
    /// level plus every `DRCFILL` patch. `via_metal -= wire_metal`, cut into rectangles, each grown
    /// by `max(spacing − 1, 0)` of the level's layer: it marks `blocked_pin_layers` on the squares
    /// it covers and is kept, core-relative, for the exact test.
    ///
    /// 🔑 The rectangles the difference is cut into need not match the reference's
    /// (`get_rectangles`): both uses — the squares covered and "does a pin shape touch one" — are
    /// questions about the UNION, and growing by a square distributes over a union.
    fn mark_pin_blockages(&mut self, db: &Db, levels: &std::collections::HashMap<String, i32>) {
        let max = crate::drc::MAX_PIN_LEVEL as usize;
        let level_of = |layer_no: i64| -> Option<usize> {
            let l = *levels.get(&db.layer_name_by_number(layer_no))?;
            (1..=max as i32).contains(&l).then_some(l as usize)
        };
        // Stripe metal is every special net's together: a via of one net is not exposed where
        // ANOTHER net's stripe covers it either.
        let mut wire: Vec<Vec<crate::drc::EdgeBox>> = vec![Vec::new(); max + 1];
        for (layer_no, x0, y0, x1, y1, shape) in db.special_wire_boxes().unwrap_or_default() {
            let Some(l) = level_of(layer_no) else { continue };
            if shape != "DRCFILL" {
                wire[l].push((x0, y0, x1, y1));
            }
        }
        // ⛔ Via metal is kept PER NET, in `getNets()` order (`via_metal` is a vector of
        // `(net, per-level metal)`): the blockage a pin may touch is decided by whose it is.
        let mut via: Vec<(String, Vec<Vec<crate::drc::EdgeBox>>)> = Vec::new();
        for net in db.net_names() {
            if !db.net_is_special(&net) {
                continue;
            }
            let mut per = vec![Vec::new(); max + 1];
            for (layer_no, from_via, x0, y0, x1, y1) in db.net_swire_expanded_boxes(&net).unwrap_or_default() {
                if let (true, Some(l)) = (from_via, level_of(layer_no)) {
                    per[l].push((x0, y0, x1, y1));
                }
            }
            // DRCFILL patches count as via metal (type 11). A via box carrying that type is via
            // metal already, so taking it twice changes nothing: both are unions.
            for (layer_no, x0, y0, x1, y1, kind, _) in db.net_swire_shapes(&net).unwrap_or_default() {
                if let (11, Some(l)) = (kind, level_of(layer_no)) {
                    per[l].push((x0, y0, x1, y1));
                }
            }
            via.push((net, per));
        }
        let names: std::collections::HashMap<i32, &String> = levels.iter().map(|(n, &l)| (l, n)).collect();
        for l in 1..=max {
            let bloat = names.get(&(l as i32)).map_or(0, |n| (db.layer_get_spacing(n) - 1).max(0));
            for (net, per) in &via {
                for r in crate::drc::rects_minus(&per[l], &wire[l]) {
                    let b = (r.0 - bloat - self.core.0, r.1 - bloat - self.core.1, r.2 + bloat - self.core.0, r.3 + bloat - self.core.1);
                    let gx0 = (b.0 / self.site_width).max(0) as usize;
                    let gx1 = (((b.2 + self.site_width - 1) / self.site_width).max(0) as usize).min(self.row_site_count);
                    for gy in self.grid_rows_covering(b.1, b.3) {
                        for gx in gx0..gx1 {
                            self.pixels[gy][gx].blocked_pin_layers |= 1 << l;
                        }
                    }
                    self.pin_blockages[l].push((b, net.clone()));
                }
            }
        }
    }

    /// `Grid::overlapsPinBlockage(level, rect, pin_net)` — does `rect` (core-relative) touch any
    /// blockage on `level` that is NOT `pin_net`'s own metal? `pin_net` is the pin's net, `""` for
    /// none (a pin on no net is exempt from nothing).
    pub fn overlaps_pin_blockage(&self, level: usize, rect: crate::drc::EdgeBox, pin_net: &str) -> bool {
        self.pin_blockages.get(level).is_some_and(|v| v.touches_other_net(rect, pin_net))
    }

    /// Whether `blocked_layers` was actually populated, and from how many squares.
    ///
    /// 🔑 **A `checkBlockedLayers` pass over an empty mask is VACUOUS.** The caller reports the
    /// count so a clean verdict can be told apart from a check that had nothing to look at.
    pub fn blocked_layer_status(&self) -> (bool, usize) {
        let n = self.pixels.iter().flatten().filter(|p| p.blocked_layers != 0).count();
        (self.blocked_layers_populated, n)
    }

    /// Grid rows whose Y band intersects `[ylo, yhi)`, in core-relative DBU.
    fn grid_rows_covering(&self, ylo: i32, yhi: i32) -> Vec<usize> {
        (0..self.row_count)
            .filter(|&i| self.row_y[i] < yhi && self.row_y[i + 1] > ylo)
            .collect()
    }

    /// `Grid::gridPixel` — `None` outside the grid, as upstream returns `nullptr`.
    pub fn pixel(&self, x: i64, y: i64) -> Option<&Pixel> {
        if x < 0 || y < 0 || y as usize >= self.row_count || x as usize >= self.row_site_count {
            return None;
        }
        Some(&self.pixels[y as usize][x as usize])
    }

    /// A grid of `sites` columns over the rows `row_y` bounds, every square valid — for tests of
    /// what is built ON a grid, where the grid itself is not the subject.
    #[cfg(test)]
    pub fn uniform_for_test(core: (i32, i32, i32, i32), site_width: i32, row_y: Vec<i32>) -> Grid {
        let sites = ((core.2 - core.0) / site_width) as usize;
        let rows = row_y.len() - 1;
        Grid {
            core, site_width, row_count: rows, row_site_count: sites,
            pixels: vec![vec![Pixel { is_valid: true, ..Default::default() }; sites]; rows],
            row_sites: vec![vec![(0, sites, "S".to_string(), "R0".to_string())]; rows],
            row_orient: vec!["R0".to_string(); rows],
            blocked_layers_populated: false, pin_blockages: vec![crate::grid::PinBlockages::default(); crate::drc::MAX_PIN_LEVEL as usize + 1],
            site_heights: vec![row_y[1] - row_y[0]],
            row_site_heights: BTreeSet::from([row_y[1] - row_y[0]]),
            has_hybrid_rows: false,
            row_y,
        }
    }

    /// `Grid::gridPixel`, for writing. `None` outside the grid.
    pub fn pixel_mut(&mut self, x: i64, y: i64) -> Option<&mut Pixel> {
        if x < 0 || y < 0 || y as usize >= self.row_count || x as usize >= self.row_site_count {
            return None;
        }
        Some(&mut self.pixels[y as usize][x as usize])
    }

    /// `Grid::gridEndY(DbuY)` — `lower_bound` over EVERY row boundary: the first at or above `y`,
    /// and ⚠️ one past the LAST boundary (`row_y.len()`, not `row_count`) when `y` is above them all.
    pub fn grid_end_y_dbu(&self, y: i32) -> usize {
        self.row_y.iter().position(|&ry| ry >= y).unwrap_or(self.row_y.len())
    }

    /// `Grid::getSiteOrientation` — is `site` one of the sites valid at this square?
    pub fn site_valid_at(&self, x: i64, y: i64, site: &str) -> bool {
        if y < 0 || y as usize >= self.row_count {
            return false;
        }
        self.row_sites[y as usize]
            .iter()
            .any(|(lo, hi, s, _)| (x as usize) >= *lo && (x as usize) < *hi && s == site)
    }

    /// `Opendp::legalPt(cell, pt)` — clamp a wanted position into the core, then ROUND it to the
    /// nearest site and row.
    ///
    /// ⛔ **Not an optional refinement — without it an UNPLACED cell never enters the grid.** A
    /// cell the DEF leaves at `(0,0)` is at core-relative `(-core.x, -core.y)`, so the diamond
    /// search starts outside its own bounds, every neighbour is rejected by the bounds test, and
    /// the cell reports as unplaceable on a design with an empty row waiting for it. Measured on
    /// `simple01`.
    ///
    /// ⚠️ **ROUND, not floor** (`divRound`, `gridRoundY`). Flooring biases every clamped cell one
    /// site to the left, which is invisible on a design where the site happens to be free and a
    /// wrong answer where it is not.
    pub fn legal_start(&self, x: i32, y: i32, w: i32, h: i32) -> (i64, i64) {
        let max_x = self.row_site_count as i32 * self.site_width - w;
        let cx = x.clamp(0, max_x.max(0));
        let gx = ((cx as f64) / self.site_width as f64).round() as i64;
        let core_dy = self.core.3 - self.core.1;
        let cy = y.clamp(0, (core_dy - h).max(0));
        (gx.clamp(0, self.row_site_count as i64 - 1), self.grid_round_y(cy) as i64)
    }

    /// `Opendp::legalCellPos(db_inst)` — what the resizer runs on each instance it makes or resizes
    /// under global-route parasitics, "for accurate parasitic estimation". `(x, y)` the instance's
    /// location (absolute dbu), `(w, h)` its bounding box (`getBbox`: the master's, swapped for a
    /// quarter-turn orientation); `fixed` what `initMacrosAndGrid` painted. The new location when it
    /// moved, `None` when it was already legal. (The fixed-instance early return is the caller's.)
    ///
    /// Upstream, in order: `initialLocation` (core-relative); [`Grid::point_off_macro`];
    /// [`Grid::legal_pt`]; when that is the initial location, nothing; else snapped again (`gridX`,
    /// `gridSnapDownY`), `setGridLoc`, and written back as the core's corner plus the cell's left
    /// and bottom.
    pub fn legal_cell_pos(&self, fixed: &FixedCells, x: i32, y: i32, w: i32, h: i32) -> Option<(i32, i32)> {
        let init = (x - self.core.0, y - self.core.1);
        let legal_pt = self.point_off_macro(fixed, init, w, h)?;
        let new_pos = self.legal_pt(legal_pt, w, h)?;
        if new_pos == init {
            return None;
        }
        // To grid, then back: `gridX` (C++ division) and `gridSnapDownY`.
        let gx = new_pos.0 / self.site_width;
        let gy = self.grid_snap_down_y(new_pos.1)?;
        Some((self.core.0 + gx * self.site_width, self.core.1 + *self.row_y.get(gy)?))
    }

    /// `Opendp::pointOffMacro(cell)` — the cell's core-relative `init` moved to the nearest edge of
    /// a BLOCK it sits on, else `init` unchanged.
    ///
    /// ⛔ **Only the four CORNER pixels of `gridCovering(bbox)` are read, and the "high" corners are
    /// END indices** (`gridEndX` = `divCeil`, `gridEndY` = `lower_bound`): one past the cell, off the
    /// grid entirely (`gridPixel` → null) at the core's top or right. The first corner, in the order
    /// (lo, lo), (hi, lo), (lo, hi), (hi, hi), whose owner is a block decides.
    pub fn point_off_macro(&self, fixed: &FixedCells, init: (i32, i32), w: i32, h: i32) -> Option<(i32, i32)> {
        let sw = f64::from(self.site_width);
        let xlo = i64::from(init.0 / self.site_width);
        let ylo = self.grid_snap_down_y(init.1).unwrap_or(0) as i64;
        let xhi = (f64::from(init.0 + w) / sw).ceil() as i64;
        let yhi = self.grid_end_y_dbu(init.1 + h) as i64;
        let block = [(xlo, ylo), (xhi, ylo), (xlo, yhi), (xhi, yhi)]
            .into_iter()
            .filter_map(|(gx, gy)| fixed.owner(self, gx, gy))
            .find(|c| c.is_block);
        match block {
            Some(b) => self.nearest_block_edge(init, w, h, b.bbox),
            None => Some(init),
        }
    }

    /// `Opendp::nearestBlockEdge(cell, legal_pt, block_bbox)` — the smallest of the four distances
    /// from the cell's edges to the block's, ties in the order left, right, below, above; the point
    /// just outside that edge, through [`Grid::legal_pt`]. `block` is `(x0, y0, x1, y1)`.
    pub fn nearest_block_edge(&self, pt: (i32, i32), w: i32, h: i32, block: (i32, i32, i32, i32)) -> Option<(i32, i32)> {
        let x_min_dist = (pt.0 - block.0).abs();
        let x_max_dist = (block.2 - (pt.0 + w)).abs();
        let y_min_dist = (pt.1 - block.1).abs();
        let y_max_dist = (block.3 - (pt.1 + h)).abs();
        let min_dist = x_min_dist.min(x_max_dist).min(y_min_dist).min(y_max_dist);
        if min_dist == x_min_dist {
            return self.legal_pt((block.0 - w, pt.1), w, h);
        }
        if min_dist == x_max_dist {
            return self.legal_pt((block.2, pt.1), w, h);
        }
        if min_dist == y_min_dist {
            return self.legal_pt((pt.0, block.1 - h), w, h);
        }
        self.legal_pt((pt.0, block.3), w, h)
    }

    /// `Opendp::legalPt(cell, pt)` — x clamped into the core then ROUNDED to a site (`divRound`), y
    /// clamped then `gridRoundY`. Core-relative.
    ///
    /// ⚠️ Unlike [`Grid::legal_start`], `legalPt` does not clamp the column to the last site.
    pub fn legal_pt(&self, pt: (i32, i32), w: i32, h: i32) -> Option<(i32, i32)> {
        let max_x = (self.row_site_count as i32 * self.site_width - w).max(0);
        let core_x = pt.0.clamp(0, max_x);
        let grid_x = (f64::from(core_x) / f64::from(self.site_width)).round() as i32;
        let core_dy = self.core.3 - self.core.1;
        let core_y = pt.1.clamp(0, (core_dy - h).max(0));
        Some((grid_x * self.site_width, *self.row_y.get(self.grid_round_y(core_y))?))
    }

    /// `Grid::gridRoundY` — snap DOWN to a row boundary, then take the NEXT one when it is at least
    /// as close: `|row_y[gy] - y| >= |row_y[gy + 1] - y|`.
    ///
    /// ⛔ **A tie rounds UP.** A nearest-boundary search that keeps the first minimum rounds it down.
    /// Witnessed by `dpl-witness.py round_y_tie_diamond`: a cell exactly midway between two rows,
    /// diamond-legalized on an empty design — the reference lands it on the UPPER row, and ours
    /// took the lower until this was transcribed. ⚠️ The next boundary may be the TOP one, which has
    /// no row: upstream allows it (`grid_y < size - 1`), and so does this.
    pub fn grid_round_y(&self, y: i32) -> usize {
        let gy = self.grid_snap_down_y(y).unwrap_or(0);
        if gy + 1 < self.row_y.len()
            && (self.row_y[gy] - y).abs() >= (self.row_y[gy + 1] - y).abs()
        {
            return gy + 1;
        }
        gy
    }

    /// The grid row index a core-relative Y sits in, if any.
    pub fn grid_y(&self, y: i32) -> Option<usize> {
        (0..self.row_count).find(|&i| self.row_y[i] <= y && y < self.row_y[i + 1])
    }

    /// The grid squares a cell occupies — upstream's `gridX(cell)` / `gridWidth(cell)` pair.
    ///
    /// ⛔ **`x_end` is `floor(x / site_width) + ceil(w / site_width)`, NOT `ceil((x + w) /
    /// site_width)`.** The two agree when `x` is site-aligned and differ by one column when it is
    /// not — and FIXED cells frequently are not.
    ///
    /// ⚠️ **Measured on `gcd`:** the wider form over-paints every unaligned fixed cell by a
    /// column, making sites unavailable that upstream leaves free, so movable cells get pushed one
    /// site right. `+380` — exactly one site — was the single most common disagreement, 62 cells.
    ///
    /// 🔑 `y_end` is likewise measured from the SNAPPED row's Y (`gridEndY(gridYToDbu(grid_y) +
    /// height)`), not from the cell's raw `y`.
    pub fn covering(&self, x: i32, y: i32, w: i32, h: i32) -> (i64, i64, i64, i64) {
        // ⛔ **`x / site_width`, NOT `div_euclid`.** `Grid::gridX` is plain C++ integer division,
        // which TRUNCATES TOWARD ZERO; `div_euclid` FLOORS. They agree for non-negative `x` and
        // differ for every negative one not exactly on a site boundary — measured, `-190 / 380` is
        // `0` in C++ and `-1` under `div_euclid`.
        //
        // ⚠️ Negative core-relative x is reachable: a cell hanging left of the core, or an
        // unplaced instance the DEF left at (0,0) in a design whose core does not start there.
        // ⛔ Upstream's helper is *named* `divFloor` and does NOT floor — its body is
        // `return dividend / divisor;`. A reader who trusts the name writes `div_euclid` and is
        // wrong for exactly the negative coordinates above. Its siblings `divRound` and `divCeil`
        // DO go through `double` and so match Rust's `f64::round`/`ceil` directly.
        let xlo = (x / self.site_width) as i64;
        let xhi = xlo + ((w + self.site_width - 1) / self.site_width).max(1) as i64;
        let ylo = match self.grid_snap_down_y(y) {
            Some(v) => v as i64,
            None => return (xlo, -1, xhi, -1),
        };
        // From the snapped row's own Y, as `gridEndY` does.
        let top = self.row_y[ylo as usize] + h;
        let yhi = (0..=self.row_count)
            .find(|&i| self.row_y.get(i).copied().unwrap_or(i32::MAX) >= top)
            .map(|v| v as i64)
            .unwrap_or(self.row_count as i64)
            .max(ylo + 1);
        (xlo, ylo, xhi, yhi)
    }

    /// `Grid::gridCovering(const odb::Rect&)` — the squares a core-relative BOX covers:
    /// `gridX(xMin)`, `gridSnapDownY(yMin)`, `gridEndX(xMax)`, `gridEndY(yMax)`.
    ///
    /// ⚠️ **Not [`Grid::covering`] with the box's width.** That is the CELL form
    /// (`gridX(left) + divCeil(width)`); this one is `divCeil(xMax)` on the box's own right edge,
    /// and the two differ by a column for a box that does not start on a site. `gridEndY` is a
    /// `lower_bound` over the row boundaries — the vector's LENGTH when every boundary is below.
    pub fn covering_rect(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> (i64, i64, i64, i64) {
        let xlo = (x0 / self.site_width) as i64;
        // `divCeil` goes through `double`.
        let xhi = (f64::from(x1) / f64::from(self.site_width)).ceil() as i64;
        let ylo = self.grid_snap_down_y(y0).map_or(0, |v| v as i64);
        let yhi = self.row_y.iter().position(|&ry| ry >= y1).unwrap_or(self.row_y.len()) as i64;
        (xlo, ylo, xhi, yhi)
    }

    /// `Grid::getShortestSite` — of the `(site, orient)` entries covering column `x` on grid row
    /// `y`, the one whose SITE is shortest; the first on a tie. `None` where no row covers it.
    ///
    /// ⚠️ Upstream's entries are a set keyed by site POINTER, so on two DIFFERENT sites of equal
    /// height its tie goes by allocation order; here it goes by row order. Golden-blind: no
    /// filler case has two equal-height sites over one square.
    pub fn shortest_site(&self, x: usize, y: usize, height: &dyn Fn(&str) -> i32) -> Option<(String, String)> {
        let mut best: Option<(i32, &str, &str)> = None;
        for (lo, hi, site, orient) in self.row_sites.get(y)? {
            if x >= *lo && x < *hi {
                let h = height(site);
                if best.is_none_or(|b| h < b.0) {
                    best = Some((h, site, orient));
                }
            }
        }
        best.map(|(_, s, o)| (s.to_string(), o.to_string()))
    }

    /// `Grid::gridSnapDownY` — the row a core-relative Y falls in, snapping DOWN.
    ///
    /// ⚠️ Below the first row it clamps to 0 rather than answering `None`: upstream's
    /// `gridSnapDownY` returns an index, and a fixed cell hanging below the core still paints.
    ///
    /// ⛔ **At or above the TOP boundary it answers `row_count` — one past the last row — not the
    /// last row.** Upstream is `upper_bound` over EVERY boundary, the top one included, minus one,
    /// so a shape above the core lands on the top boundary's index, which has no pixels: nothing is
    /// painted. Clamping to the last row painted it: `obstruction1`'s two top corner macros sit
    /// above the core, and their OVERLAP shapes blanked row 285 for `filler_placement`.
    pub fn grid_snap_down_y(&self, y: i32) -> Option<usize> {
        if self.row_count == 0 {
            return None;
        }
        // `std::upper_bound(row_y, y)`: the first boundary strictly above `y`.
        let ub = self.row_y.iter().position(|&ry| ry > y).unwrap_or(self.row_y.len());
        Some(ub.saturating_sub(1))
    }

    /// `Grid::paintPixel` — mark the squares a cell occupies.
    ///
    /// ⚠️ Padding is painted separately, by [`Grid::paint_cell_padding`], because upstream calls
    /// it separately — `checkPlacement` runs `checkPadding`, THEN paints the padding, THEN
    /// checks edge spacing. Folding the two together would let a cell see its own reservation.
    pub fn paint(&mut self, x: i32, y: i32, w: i32, h: i32, _movable: bool) {
        self.paint_cell(x, y, w, h, None)
    }

    /// `Grid::paintPixel` with the occupant recorded.
    pub fn paint_cell(&mut self, x: i32, y: i32, w: i32, h: i32, occupant: Option<u32>) {
        let (xlo, ylo, xhi, yhi) = self.covering(x, y, w, h);
        if ylo < 0 {
            return;
        }
        for gy in ylo.max(0)..yhi.min(self.row_count as i64) {
            for gx in xlo.max(0)..xhi.min(self.row_site_count as i64) {
                let p = &mut self.pixels[gy as usize][gx as usize];
                p.occupied = true;
                // ⚠️ FIRST writer wins, matching `paintPixel`'s assignment order under the
                // overlap check: a square already claimed keeps its claimant, so the second cell
                // is the one reported as overlapping.
                if p.cell.is_none() {
                    p.cell = occupant;
                }
            }
        }
    }

    /// `Grid::paintPixel(cell, grid_x, grid_y)` — the body `[x, x + cells_wide) × [y,
    /// gridEndY(gridYToDbu(y) + h))` takes `occupant`, OVERWRITING whoever was there, then the
    /// padding spans are reserved. ⚠️ Not [`Grid::paint_cell`], whose FIRST writer wins: that is the
    /// checker's pixel walk; this is the placer's paint.
    pub fn paint_pixel(&mut self, x: i64, y: i64, cells_wide: i64, h: i32, left_pad: i64,
                       right_pad: i64, occupant: u32) {
        let y_end = self.grid_end_y(y, h);
        for gx in x..x + cells_wide {
            for gy in y..y_end {
                if let Some(p) = self.pixel_mut(gx, gy) {
                    p.cell = Some(occupant);
                    p.occupied = true;
                }
            }
        }
        self.paint_cell_padding(x, y, cells_wide, h, left_pad, right_pad, occupant);
    }

    /// `Grid::erasePixel(cell)` — over the cell's PADDED covering, clear the squares it occupies
    /// and the reservations it made; another cell's claims are left alone.
    pub fn erase_pixel(&mut self, x0: i64, y0: i64, x1: i64, y1: i64, occupant: u32) {
        for gx in x0..x1 {
            for gy in y0..y1 {
                if let Some(p) = self.pixel_mut(gx, gy) {
                    if p.cell == Some(occupant) {
                        p.cell = None;
                        p.occupied = false;
                    }
                    if p.padding_reserved_by == Some(occupant) {
                        p.padding_reserved_by = None;
                    }
                }
            }
        }
    }

    /// `Grid::paintCellPadding` — reserve the sites a cell's padding claims either side of it.
    ///
    /// ⛔ **The TWO PAD SPANS ONLY — `[x - left_pad, x)` and `[x_end, x_end + right_pad)`. The
    /// cell's own body is NOT painted here**; that is [`Grid::paint_cell`]'s `cell` field.
    /// Upstream keeps them apart because `checkPadding` consults both and a cell must not be
    /// blocked by its own reservation.
    ///
    /// ⚠️ Painting the body too is invisible while padding is zero — the body square already
    /// carries the same cell in `pixel.cell`, so the class-pair verdict is unchanged — and wrong
    /// the moment a design sets padding. Transcribed from `Grid.cpp`'s two separate loops.
    ///
    /// ⚠️ **LAST writer wins**, unlike `paint_cell`: upstream assigns unconditionally here, so a
    /// square claimed by two cells' padding names the later one.
    pub fn paint_cell_padding(&mut self, x: i64, y: i64, cells_wide: i64, h: i32,
                              left_pad: i64, right_pad: i64, occupant: u32) {
        let y_end = self.grid_end_y(y, h).min(self.row_count as i64);
        let x_end = x + cells_wide;
        let spans = [((x - left_pad).max(0), x.min(self.row_site_count as i64)),
                     (x_end.max(0), (x_end + right_pad).min(self.row_site_count as i64))];
        for (lo, hi) in spans {
            for gy in y.max(0)..y_end {
                for gx in lo..hi {
                    self.pixels[gy as usize][gx as usize].padding_reserved_by = Some(occupant);
                }
            }
        }
    }

    /// `Grid::gridEndY(gridYToDbu(y) + height)` — the row PAST the last one a cell of `h` DBU
    /// starting at grid row `y` covers.
    pub fn grid_end_y(&self, y: i64, h: i32) -> i64 {
        let y0 = *self.row_y.get(y.max(0) as usize).unwrap_or(&0);
        let top = y0 + h;
        match self.row_y.iter().position(|&ry| ry >= top) {
            Some(r) => r as i64,
            None => self.row_count as i64,
        }
    }

    /// `Opendp::checkPixels` — may a cell of `cells_wide` sites and `h` DBU sit at this square?
    ///
    /// Every square it would cover must exist, be **valid** and be **unoccupied**, and the FIRST
    /// ROW must offer the cell's site.
    ///
    /// ⬜ Not checked here, and declared by the caller: group/region membership, one-site gaps,
    /// padding reservations, and master symmetry.
    pub fn can_place(&self, x: i64, y: i64, cells_wide: i64, h: i32, site: &str) -> bool {
        if y < 0 || y as usize >= self.row_count || x < 0 {
            return false;
        }
        let y_end = self.rows_spanned(self.row_y[y as usize], h) as i64 + y;
        if x + cells_wide > self.row_site_count as i64 || y_end > self.row_count as i64 {
            return false;
        }
        for gy in y..y_end {
            for gx in x..x + cells_wide {
                match self.pixel(gx, gy) {
                    None => return false,
                    Some(p) if !p.is_valid || p.occupied => return false,
                    _ => {}
                }
            }
            if gy == y && !self.site_valid_at(x, gy, site) {
                return false;
            }
        }
        true
    }

    /// `Grid::gridHeight(master)` — a cell's height in ROWS, from the MASTER alone.
    ///
    /// ⛔ **Not a function of where the cell currently sits**, and that distinction is the whole
    /// point. `rows_spanned` measures the band a cell actually covers, so a cell resting 10 DBU
    /// above its row straddles two of them; this asks how tall the master IS.
    ///
    /// ⚠️ Measured on `simple02`, whose single cell is deliberately placed at y = 2810 in a
    /// design with a 2800 row pitch: `rows_spanned` called it a 2-row cell, and every rule that
    /// treats multi-row cells specially — power-rail alignment first — then refused it.
    ///
    /// Upstream's three cases, transcribed:
    ///
    /// | | |
    /// | --- | --- |
    /// | uniform row height | `max(1, ceil(master_height / row_height))` |
    /// | non-uniform, site has no ROWPATTERN | **1** |
    /// | non-uniform, site has a ROWPATTERN | the pattern's LENGTH — not a division |
    pub fn grid_height(&self, master_height: i32, row_pattern_len: usize) -> i32 {
        match self.uniform_row_height() {
            Some(rh) if rh > 0 => 1.max((master_height + rh - 1) / rh),
            // ⚠️ Hybrid rows: the pattern length IS the answer. Dividing by some row height would
            // give a different number whenever the pattern mixes row heights, which is the only
            // situation a pattern exists for.
            _ if row_pattern_len > 0 => row_pattern_len as i32,
            _ => 1,
        }
    }

    /// `Grid::isMultiHeight(master)` — `Master::isMultiRow`, which gates every power-rail test.
    ///
    /// ⚠️ **Not `grid_height > 1`.** The two agree everywhere but one corner: rows NOT uniform and a
    /// site whose ROWPATTERN has ONE entry — `gridHeight` is the pattern's length, 1, while
    /// `isMultiHeight` is `hasRowPattern()`, true. Measured 2026-09-22: no corpus design reaches
    /// it (the only non-uniform ones, `hybrid_cells*`, use patterns of length 2), so this is a
    /// transcription pinned by unit test, not a witnessed fix.
    pub fn is_multi_height(&self, master_height: i32, row_pattern_len: usize) -> bool {
        match self.uniform_row_height() {
            Some(rh) => master_height > rh,
            None => row_pattern_len > 0,
        }
    }

    /// `Grid::getRowSiteHeights` — see the field.
    pub fn row_site_heights(&self) -> &BTreeSet<i32> {
        &self.row_site_heights
    }

    /// `Grid::hasHybridRows`.
    pub fn has_hybrid_rows(&self) -> bool {
        self.has_hybrid_rows
    }

    /// `Grid::uniform_row_height_` — the row height the design reduces to, if it has one.
    ///
    /// ⛔ **NOT "every row is the same height".** Upstream folds the row SITE heights pairwise:
    /// keep the SMALLER when the larger is an exact multiple of it, and give up otherwise. So a
    /// design mixing 2800-tall and 5600-tall rows IS uniform, at **2800** — the double-height
    /// rows are a whole number of single rows.
    ///
    /// ⚠️ **And it is computed from SITE heights, not from the spacing between grid-row
    /// boundaries.** Those are different questions: boundaries come from every row's origin AND
    /// top, so two overlapping row stacks can produce even spacing from sites that do not divide
    /// each other, and uneven spacing from sites that do.
    ///
    /// 🔑 `None` is what selects the ROWPATTERN branch in [`Grid::grid_height`] and upstream's
    /// `isMultiHeight`, so getting this wrong silently changes how tall every master is thought
    /// to be.
    pub fn uniform_row_height(&self) -> Option<i32> {
        let mut acc: Option<i32> = None;
        for &h in &self.site_heights {
            if h <= 0 {
                continue;
            }
            acc = match acc {
                None => Some(h),
                Some(prev) => {
                    let (smaller, larger) = (prev.min(h), prev.max(h));
                    if larger % smaller != 0 {
                        return None; // not uniform, and upstream stops looking
                    }
                    Some(smaller)
                }
            };
        }
        acc
    }

    /// How many grid rows a cell of height `h` starting at core-relative `y` spans.
    ///
    /// 🔑 Not `h / row_height`: grid rows are the distinct Y boundaries, so a hybrid design has
    /// rows of differing heights and the answer depends on WHERE the cell starts.
    pub fn rows_spanned(&self, y: i32, h: i32) -> usize {
        let Some(lo) = self.grid_y(y) else { return 1 };
        let hi = self.grid_y(y + h - 1).unwrap_or(lo);
        hi - lo + 1
    }

    /// The orientation the row at this square imposes — `placeCell` writes it onto the cell.
    pub fn site_orient_at(&self, x: i64, y: i64, site: &str) -> Option<String> {
        if y < 0 || y as usize >= self.row_count {
            return None;
        }
        // ⛔ The orientation of the matching (interval, SITE) entry — NOT the row's. See
        // `row_sites`: on a hybrid design the two differ, and the row's value is whichever row
        // happened to be parsed last.
        self.row_sites[y as usize]
            .iter()
            .find(|(lo, hi, s, _)| (x as usize) >= *lo && (x as usize) < *hi && s == site)
            .map(|(_, _, _, orient)| orient.clone())
    }

    /// How many squares are usable — the number a legal placement has to fit into.
    pub fn valid_sites(&self) -> usize {
        self.pixels.iter().flatten().filter(|p| p.is_valid).count()
    }
}

#[cfg(kani)]
#[path = "proofs/grid.rs"]
mod proofs;

#[cfg(test)]
mod round_y_tests {
    /// Upstream `gridRoundY`: a tie between two row boundaries rounds UP; off the tie, the nearer.
    #[test]
    fn a_tie_rounds_up() {
        let g = super::Grid::uniform_for_test((0, 0, 3800, 11200), 380, vec![0, 2800, 5600, 8400, 11200]);
        assert_eq!(g.grid_round_y(1400), 1, "midway: the UPPER row, as the reference places it");
        assert_eq!(g.grid_round_y(1399), 0);
        assert_eq!(g.grid_round_y(1401), 1);
        assert_eq!(g.grid_round_y(0), 0);
        assert_eq!(g.grid_round_y(9800), 4, "past the last row's middle: the TOP boundary, as upstream");
    }
}

#[cfg(test)]
mod multi_height_tests {
    /// Upstream `isMultiHeight`: uniform rows → taller than the row; otherwise → the site HAS a
    /// row pattern, whatever its length — where `gridHeight` would say 1 for a one-entry pattern.
    #[test]
    fn a_one_entry_row_pattern_is_multi_height_on_non_uniform_rows() {
        let mut g = super::Grid::uniform_for_test((0, 0, 3800, 6400), 380, vec![0, 2800, 6400]);
        g.site_heights = vec![2800];
        assert!(g.is_multi_height(5600, 0) && !g.is_multi_height(2800, 0), "uniform at 2800");
        g.site_heights = vec![2800, 3600]; // 3600 % 2800 != 0: not uniform
        assert!(!g.is_multi_height(6400, 0), "no pattern: single, however tall");
        assert!(g.is_multi_height(3600, 1), "a ONE-entry pattern is multi-height");
        assert_eq!(g.grid_height(3600, 1), 1, "…while gridHeight calls it one row");
    }
}

#[cfg(test)]
mod padding_paint_tests {
    /// A bare grid with `w` sites in one row, every square valid.
    fn grid(w: usize) -> super::Grid {
        super::Grid {
            core: (0, 0, w as i32 * 10, 10),
            site_width: 10,
            row_count: 1,
            row_site_count: w,
            pixels: vec![vec![super::Pixel { is_valid: true, ..Default::default() }; w]],
            row_sites: vec![vec![(0, w, "S".to_string(), "R0".to_string())]],
            row_y: vec![0, 10],
            row_orient: vec!["R0".to_string()],
            blocked_layers_populated: false, pin_blockages: vec![crate::grid::PinBlockages::default(); crate::drc::MAX_PIN_LEVEL as usize + 1],
            site_heights: vec![10],
            row_site_heights: Default::default(),
            has_hybrid_rows: false,
        }
    }

    #[test]
    fn the_body_is_not_reserved_by_its_own_padding() {
        // ⛔ `paintCellPadding` paints the two PAD spans, never the body. A cell blocked by its
        // own reservation is the failure this separation exists to prevent.
        let mut g = grid(10);
        g.paint_cell_padding(4, 0, 2, 10, 1, 1, 7);
        assert_eq!(g.pixel(3, 0).unwrap().padding_reserved_by, Some(7), "left pad");
        assert_eq!(g.pixel(4, 0).unwrap().padding_reserved_by, None, "the body is NOT reserved");
        assert_eq!(g.pixel(5, 0).unwrap().padding_reserved_by, None, "the body is NOT reserved");
        assert_eq!(g.pixel(6, 0).unwrap().padding_reserved_by, Some(7), "right pad");
        assert_eq!(g.pixel(7, 0).unwrap().padding_reserved_by, None, "past the pad");
    }

    #[test]
    fn zero_padding_reserves_nothing_at_all() {
        // ⚠️ The case that hid the bug: at zero padding the body square already carries the cell
        // in `pixel.cell`, so painting it here changed no verdict and no test noticed.
        let mut g = grid(6);
        g.paint_cell_padding(2, 0, 2, 10, 0, 0, 1);
        assert!((0..6).all(|x| g.pixel(x, 0).unwrap().padding_reserved_by.is_none()),
                "zero padding claims no square");
    }

    #[test]
    fn the_later_cells_padding_wins_the_square() {
        // ⚠️ Upstream assigns unconditionally — LAST writer, unlike `paint_cell`'s first.
        let mut g = grid(8);
        g.paint_cell_padding(4, 0, 1, 10, 1, 0, 1);
        g.paint_cell_padding(2, 0, 1, 10, 0, 1, 2);
        assert_eq!(g.pixel(3, 0).unwrap().padding_reserved_by, Some(2));
    }

    #[test]
    fn the_first_cell_keeps_the_square_it_occupies() {
        // ⛔ The opposite rule for the BODY, and the contrast is the point.
        let mut g = grid(8);
        g.paint_cell(20, 0, 20, 10, Some(1));
        g.paint_cell(20, 0, 20, 10, Some(2));
        assert_eq!(g.pixel(2, 0).unwrap().cell, Some(1), "first writer keeps `cell`");
    }

    #[test]
    fn a_pad_reaching_past_the_core_edge_is_clipped_not_wrapped() {
        let mut g = grid(4);
        g.paint_cell_padding(0, 0, 1, 10, 3, 5, 9);
        assert_eq!(g.pixel(0, 0).unwrap().padding_reserved_by, None, "the body");
        assert!((1..4).all(|x| g.pixel(x, 0).unwrap().padding_reserved_by == Some(9)));
    }
}

#[cfg(test)]
mod grid_height_tests {
    fn uniform(pitch: i32, rows: usize) -> super::Grid {
        super::Grid {
            core: (0, 0, 100, pitch * rows as i32),
            site_width: 10, row_count: rows, row_site_count: 10,
            pixels: vec![vec![super::Pixel::default(); 10]; rows],
            row_sites: vec![vec![(0, 10, "S".to_string(), "R0".to_string())]; rows],
            row_y: (0..=rows).map(|i| i as i32 * pitch).collect(),
            row_orient: vec!["R0".to_string(); rows],
            blocked_layers_populated: false, pin_blockages: vec![crate::grid::PinBlockages::default(); crate::drc::MAX_PIN_LEVEL as usize + 1],
            site_heights: vec![pitch; rows],
            row_site_heights: Default::default(),
            has_hybrid_rows: false,
        }
    }

    #[test]
    fn covering_returns_half_open_bounds() {
        // ⛔ **`xhi`/`yhi` are ONE PAST the last square**, which is why every caller iterates
        // `ylo..yhi`. Reading them as inclusive and adding 1 over-paints a row and a column.
        //
        // ⚠️ Measured: the negotiation driver did exactly that, so every FIXED cell blockaded one
        // row too many. On `simple07` the row above the one fixed cell went to capacity 0, the
        // first swept cell found upstream's answer at INF and walked five sites sideways instead.
        // 🔑 The symptom read as "the legalizer will not move cells vertically", not as an
        // off-by-one — a whole-row artefact does not look like arithmetic.
        let g = uniform(2800, 4);
        // One row tall (2800) and three sites wide (30 dbu at a 10-dbu site), at row 0, site 2.
        assert_eq!(g.covering(20, 0, 30, 2800), (2, 0, 5, 1),
                   "sites 2..5 and row 0..1 — three squares on ONE row");
        assert_eq!(g.covering(20, 2800, 30, 5600), (2, 1, 5, 3), "a two-row cell spans rows 1..3");
    }

    #[test]
    fn snapping_above_the_core_lands_past_the_last_row() {
        // ⛔ `gridSnapDownY` is `upper_bound` over every boundary, the TOP one included: at or
        // above it the answer is `row_count`, which has no pixels, so nothing is painted there.
        let g = uniform(2800, 4); // boundaries 0, 2800, 5600, 8400, 11200
        assert_eq!(g.grid_snap_down_y(-5), Some(0), "below the core: clamped to row 0");
        assert_eq!(g.grid_snap_down_y(2799), Some(0));
        assert_eq!(g.grid_snap_down_y(2800), Some(1));
        assert_eq!(g.grid_snap_down_y(11199), Some(3), "inside the last row");
        assert_eq!(g.grid_snap_down_y(11200), Some(4), "the top boundary: past the last row");
        assert_eq!(g.grid_snap_down_y(20000), Some(4));
    }

    #[test]
    fn a_box_covers_to_the_ceiling_of_its_own_right_edge() {
        // `gridCovering(Rect)`: `gridX(xMin)`, `divCeil(xMax)` — NOT `gridX + divCeil(width)`,
        // which is the cell form. A box from 15 to 35 at a 10-dbu site: squares 1..4 here, 1..3
        // by the cell form.
        let g = uniform(2800, 4);
        assert_eq!(g.covering_rect(15, 0, 35, 2800), (1, 0, 4, 1));
        assert_eq!(g.covering(15, 0, 20, 2800).2, 3);
        // `gridEndY`: `lower_bound`, the vector's LENGTH when every boundary is below.
        assert_eq!(g.covering_rect(0, 0, 10, 99_999).3, 5);
    }

    #[test]
    fn a_single_height_master_is_one_row_however_the_cell_sits() {
        // ⛔ The `simple02` regression: the cell is at y = 10 in a 2800-pitch design, so
        // `rows_spanned` says 2 and `grid_height` says 1. The master is what decides.
        let g = uniform(2800, 4);
        assert_eq!(g.grid_height(2800, 0), 1);
        assert_eq!(g.rows_spanned(10, 2800), 2, "the OTHER question, and its answer differs");
    }

    #[test]
    fn a_taller_master_rounds_up() {
        let g = uniform(2800, 6);
        assert_eq!(g.grid_height(5600, 0), 2);
        assert_eq!(g.grid_height(8400, 0), 3);
        // ⚠️ CEIL, not round: a master a hair over two rows needs three.
        assert_eq!(g.grid_height(5601, 0), 3);
        assert_eq!(g.grid_height(1, 0), 1, "and never zero");
    }

    #[test]
    fn hybrid_rows_use_the_pattern_length_not_a_division() {
        // ⛔ Sites of 2800 and 1800: 2800 % 1800 != 0, so the reduction gives up. Heights that
        // DIVIDE — 2800 and 5600 — would still be uniform, at 2800.
        let mut g = uniform(2800, 4);
        g.site_heights = vec![2800, 1800];
        assert_eq!(g.uniform_row_height(), None);
        // ⛔ The pattern's length IS the answer; the master height is not consulted at all.
        assert_eq!(g.grid_height(999999, 3), 3);
        assert_eq!(g.grid_height(2800, 0), 1, "no pattern on a hybrid design means one row");
    }

    #[test]
    fn a_uniform_design_ignores_the_row_pattern() {
        // ⚠️ Order matters: uniform is tested FIRST, so a pattern on a uniform design is unused.
        let g = uniform(2800, 4);
        assert_eq!(g.grid_height(2800, 3), 1);
    }
}

#[cfg(test)]
mod site_orientation_tests {
    /// One grid row carrying TWO sites with OPPOSITE orientations — the hybrid case.
    fn two_sites_one_row() -> super::Grid {
        super::Grid {
            core: (0, 0, 100, 10),
            site_width: 10, row_count: 1, row_site_count: 10,
            pixels: vec![vec![super::Pixel { is_valid: true, ..Default::default() }; 10]],
            row_sites: vec![vec![
                (0, 10, "SINGLE".to_string(), "FS".to_string()),
                (0, 10, "DOUBLE".to_string(), "N".to_string()),
            ]],
            row_y: vec![0, 10],
            // ⚠️ The row-level value is the LAST one parsed — which is what the old lookup
            // returned for every master in the row.
            row_orient: vec!["N".to_string()],
            blocked_layers_populated: false, pin_blockages: vec![crate::grid::PinBlockages::default(); crate::drc::MAX_PIN_LEVEL as usize + 1],
            site_heights: vec![10],
            row_site_heights: Default::default(),
            has_hybrid_rows: false,
        }
    }

    #[test]
    fn orientation_follows_the_site_not_the_row() {
        // ⛔ The bug this pins: both masters used to get the row's single orientation, so a
        // multi-row master in a row shared with single-height ones came out flipped.
        let g = two_sites_one_row();
        assert_eq!(g.site_orient_at(0, 0, "SINGLE").as_deref(), Some("FS"));
        assert_eq!(g.site_orient_at(0, 0, "DOUBLE").as_deref(), Some("N"));
    }

    #[test]
    fn a_site_the_row_does_not_offer_has_no_orientation() {
        let g = two_sites_one_row();
        assert_eq!(g.site_orient_at(0, 0, "ABSENT"), None);
        assert_eq!(g.site_orient_at(0, 1, "SINGLE"), None, "off the grid vertically");
    }

    /// The buckets answer as a scan of the whole list does: closed touching at a corner and across a
    /// bucket border, coordinates below zero, a rectangle too wide for buckets, the pin's own net.
    #[test]
    fn the_bucketed_blockages_answer_as_the_whole_list_does() {
        let mut v = 12345u64;
        let mut next = |n: i32| {
            v = v.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((v >> 33) % n as u64) as i32
        };
        let (mut b, mut list) = (crate::grid::PinBlockages::default(), Vec::new());
        for i in 0..400 {
            let (x, y) = (next(20_000) - 4_000, next(20_000) - 4_000);
            let (w, h) = if i % 50 == 0 { (20_000, 20_000 + next(20_000)) } else { (next(300), next(1_500)) };
            let r = ((x, y, x + w, y + h), ["VDD", "VSS"][i % 2].to_string());
            b.push(r.clone());
            list.push(r);
        }
        assert!(b.wide.len() == 8 && b.len() == 400);
        // Small probes among the small rectangles only, then among all of them.
        let small: Vec<_> = list.iter().filter(|(r, _)| r.2 - r.0 < 400).cloned().collect();
        let mut s = crate::grid::PinBlockages::default();
        small.iter().for_each(|r| s.push(r.clone()));
        assert!(s.wide.is_empty());
        for (b, list) in [(&b, &list), (&s, &small)] {
            let (mut yes, mut no) = (0, 0);
            for _ in 0..4_000 {
                let (x, y) = (next(26_000) - 6_000, next(26_000) - 6_000);
                let r = (x, y, x + next(60), y + next(60));
                for net in ["", "VDD", "VSS"] {
                    let want = list.iter().any(|(q, n)| n != net && crate::drc::rects_touch(*q, r));
                    assert_eq!(b.touches_other_net(r, net), want, "{r:?} {net}");
                    if want { yes += 1 } else { no += 1 }
                }
            }
            assert!(yes > 500 && no > 500, "{yes} {no}");
        }
        let mut one = crate::grid::PinBlockages::default();
        one.push(((1024, 1024, 2048, 2048), "VDD".to_string()));
        assert!(one.touches_other_net((2048, 2048, 2100, 2100), "VSS"), "corner to corner");
        assert!(one.touches_other_net((1000, 1000, 1024, 1024), ""), "from the bucket before");
        assert!(!one.touches_other_net((2049, 2048, 2100, 2100), "VSS"));
    }

    // Rule (Grid::overlapsPinBlockage, upstream 102fa081cbd at 4155ac3): a pin may touch the
    // power metal of the net it is connected to; any other net's metal, or a pin on no net, is
    // blocked as before.
    #[test]
    fn a_pin_may_touch_its_own_nets_power_metal() {
        let mut g = two_sites_one_row();
        g.pin_blockages[1].push(((0, 0, 10, 10), "VDD".to_string()));
        let pin = (5, 5, 6, 6);
        assert!(!g.overlaps_pin_blockage(1, pin, "VDD"), "its own net: no short");
        assert!(g.overlaps_pin_blockage(1, pin, "VSS"), "another net: blocked");
        assert!(g.overlaps_pin_blockage(1, pin, ""), "no net: blocked");
        assert!(!g.overlaps_pin_blockage(1, (11, 11, 12, 12), "VSS"), "not touching");
        g.pin_blockages[1].push(((4, 4, 7, 7), "VSS".to_string()));
        assert!(g.overlaps_pin_blockage(1, pin, "VDD"), "a second net's metal still blocks");
    }

    #[test]
    fn the_interval_bounds_the_lookup() {
        let mut g = two_sites_one_row();
        g.row_sites[0] = vec![(2, 5, "S".to_string(), "FS".to_string())];
        assert_eq!(g.site_orient_at(1, 0, "S"), None, "below the interval");
        assert_eq!(g.site_orient_at(2, 0, "S").as_deref(), Some("FS"), "lo is inclusive");
        assert_eq!(g.site_orient_at(5, 0, "S"), None, "hi is EXCLUSIVE");
    }
}

#[cfg(test)]
mod uniform_row_height_tests {
    fn with_site_heights(hs: Vec<i32>) -> super::Grid {
        super::Grid {
            core: (0, 0, 100, 100), site_width: 10, row_count: 1, row_site_count: 10,
            pixels: vec![vec![super::Pixel::default(); 10]],
            row_sites: vec![vec![]], row_y: vec![0, 10],
            row_orient: vec!["R0".to_string()], blocked_layers_populated: false, pin_blockages: vec![crate::grid::PinBlockages::default(); crate::drc::MAX_PIN_LEVEL as usize + 1],
            site_heights: hs,
            row_site_heights: Default::default(),
            has_hybrid_rows: false,
        }
    }

    #[test]
    fn heights_that_divide_are_uniform_at_the_smaller_one() {
        // ⛔ NOT "all rows equal". A design mixing single- and double-height rows is uniform.
        assert_eq!(with_site_heights(vec![2800, 5600]).uniform_row_height(), Some(2800));
        assert_eq!(with_site_heights(vec![5600, 2800]).uniform_row_height(), Some(2800),
                   "and the order it meets them in does not matter");
        assert_eq!(with_site_heights(vec![2800, 5600, 8400]).uniform_row_height(), Some(2800));
    }

    #[test]
    fn heights_that_do_not_divide_are_not_uniform() {
        assert_eq!(with_site_heights(vec![2800, 1800]).uniform_row_height(), None);
        // ⚠️ And once it gives up it stays given up — a later divisible pair does not rescue it.
        assert_eq!(with_site_heights(vec![2800, 1800, 2800]).uniform_row_height(), None);
    }

    #[test]
    fn a_single_row_height_is_itself() {
        assert_eq!(with_site_heights(vec![2800]).uniform_row_height(), Some(2800));
        assert_eq!(with_site_heights(vec![]).uniform_row_height(), None, "no rows, no height");
    }

    #[test]
    fn it_reads_site_heights_not_boundary_spacing() {
        // 🔑 The distinction that makes this its own function: grid-row BOUNDARIES come from
        // every row's origin and top, so evenly spaced boundaries can arise from sites that do
        // not divide each other. Boundary spacing here is uniform; the sites are not.
        let mut g = with_site_heights(vec![2800, 1800]);
        g.row_y = vec![0, 100, 200, 300];
        assert_eq!(g.uniform_row_height(), None);
    }
}

#[cfg(test)]
mod legal_cell_pos_tests {
    /// Rule (`Opendp::legalCellPos`, what rsz runs on a hold buffer under global-route parasitics):
    /// x ROUNDED to a site, y to the nearer row, written back only when it moved. Witness:
    /// `repair_hold10` (sky130hd rows from (9660, 8160), 460 x 2720): the reference legalized
    /// `hold1` from (41193, 38868) to (41400, 38080) and `hold2` from (90731, 41510) to
    /// (90620, 40800).
    #[test]
    fn legal_cell_pos_rounds_to_the_nearest_site_and_row() {
        let row_y: Vec<i32> = (0..=177).map(|k| k * 2720).collect();
        let g = super::Grid::uniform_for_test((9660, 8160, 9660 + 1044 * 460, 8160 + 177 * 2720), 460, row_y);
        let (w, h) = (3680, 2720);
        let none = super::FixedCells::default();
        assert_eq!(g.legal_cell_pos(&none, 41193, 38868, w, h), Some((41400, 38080)));
        assert_eq!(g.legal_cell_pos(&none, 90731, 41510, w, h), Some((90620, 40800)));
        // Already on a site and a row: untouched.
        assert_eq!(g.legal_cell_pos(&none, 41400, 38080, w, h), None);
        // Left of the core: clamped to its first site.
        assert_eq!(g.legal_cell_pos(&none, 100, 38080, w, h), Some((9660, 38080)));
    }
    /// Rule (`Opendp::pointOffMacro` → `nearestBlockEdge`): a cell whose `gridCovering` corner pixel
    /// is owned by a BLOCK moves just outside the block edge nearest to it, ties in the order left,
    /// right, below, above, then `legalPt`. Block (4600, 5440)-(9200, 10880) on 460 x 2720 sites.
    #[test]
    fn a_cell_on_a_block_moves_to_its_nearest_edge() {
        let row_y: Vec<i32> = (0..=10).map(|k| k * 2720).collect();
        let g = super::Grid::uniform_for_test((0, 0, 40 * 460, 10 * 2720), 460, row_y);
        let f = super::FixedCells::one_block_for_test(&g, (4600, 5440, 9200, 10880));
        let (w, h) = (920, 2720);
        // On the block's bottom edge, 100 in: below (distance 0) beats left (100).
        assert_eq!(g.legal_cell_pos(&f, 4700, 5440, w, h), Some((4600, 2720)));
        // In its bottom-left corner: left and below both 0 — left first.
        assert_eq!(g.legal_cell_pos(&f, 4600, 5440, w, h), Some((3680, 5440)));
        // Off the block entirely: only legalPt.
        assert_eq!(g.legal_cell_pos(&f, 13800, 0, w, h), None);
    }

    /// Rule (`pointOffMacro` reads the "high" corners at END indices — `gridEndX` = `divCeil`): a cell
    /// that only ABUTS a block's left edge reads the block's first column through its (hi, lo)
    /// corner and is moved off it; here below, the nearest edge (y_min 0).
    #[test]
    fn a_cell_abutting_a_block_reads_it_through_its_end_corner() {
        let row_y: Vec<i32> = (0..=10).map(|k| k * 2720).collect();
        let g = super::Grid::uniform_for_test((0, 0, 40 * 460, 10 * 2720), 460, row_y);
        let f = super::FixedCells::one_block_for_test(&g, (4600, 5440, 9200, 10880));
        assert_eq!(g.legal_cell_pos(&f, 3680, 5440, 920, 2720), Some((3680, 2720)));
        // One site further left, the end corner is clear: untouched.
        assert_eq!(g.legal_cell_pos(&f, 3220, 5440, 920, 2720), None);
    }
}

#[cfg(test)]
mod grid_x_tests {
    use super::grid_x;

    /// Upstream `Grid::gridX(DbuX x)` is `x.v / getSiteWidth().v` and `dbuToGridFloor` is
    /// `divFloor` = `dividend / divisor`: C++ integer division, truncating toward zero. A cell
    /// 190 left of the core on 380 sites is in column 0, not -1; on a multiple of the site width
    /// and to the right of the core, truncation and floor agree.
    #[test]
    fn grid_x_truncates_toward_zero_as_the_reference_divides() {
        assert_eq!(grid_x(-190, 380), 0);
        assert_eq!(grid_x(-570, 380), -1);
        assert_eq!(grid_x(-54, 11), -4, "the alive2 witness: reference -4, a floor gives -5");
        assert_eq!(grid_x(-380, 380), -1);
        assert_eq!(grid_x(0, 380), 0);
        assert_eq!(grid_x(379, 380), 0);
        assert_eq!(grid_x(760, 380), 2);
    }
}
