// SPDX-License-Identifier: Apache-2.0
//! `Opendp::checkWindowSupply` (OpenROAD #12122): before any search, can the movable cells be
//! legalized at all within the displacement window? The core is tiled into windows of
//! `max_displacement_x` sites by `max_displacement_y` rows; each window's cell area (counted at the
//! window the search starts each cell from) is compared with the free area of the window grown by
//! one window on every side, and on the high sides by as many windows again as the widest and
//! tallest cell can reach past it. A window asking for more than that is a shortfall: DPL-1106
//! and DPL-1109 list the worst ten, then DPL-1108 warns (negotiation, which can move a cell
//! further than its window) or DPL-1107 stops (diamond search, which cannot).
//!
//! Areas are site widths times DBU of height, as upstream keeps them.

use crate::place::LogLine;

/// One window whose cells need more than the free area within reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shortfall {
    pub bx: i32,
    pub by: i32,
    pub demand: i64,
    pub supply: i64,
}

/// One movable cell as the check counts it: the grid point its search starts from, its width in
/// sites (`gridWidth`) and its height in DBU.
#[derive(Debug, Clone, Copy)]
pub struct Demand {
    pub gx: i32,
    pub gy: i32,
    pub width: i32,
    pub height: i32,
}

/// The shortfalls and the window count, or `None` where upstream returns before counting (a
/// non-positive window or grid, or no cell to place). `row_y[y]` is row `y`'s core-relative
/// bottom, with one more entry for the top of the last; `free(x, y)` says whether the site at
/// `(x, y)` is one a movable cell outside any group can end up on.
pub fn shortfalls(site_count: i32, row_count: i32, box_w: i32, box_h: i32, row_y: &[i32],
                  free: &dyn Fn(i32, i32) -> bool, cells: &[Demand]) -> Option<(Vec<Shortfall>, i64)> {
    if box_w <= 0 || box_h <= 0 || site_count <= 0 || row_count <= 0 {
        return None;
    }
    let boxes_x = (site_count + box_w - 1) / box_w;
    let boxes_y = (row_count + box_h - 1) / box_h;
    let total_boxes = boxes_x as i64 * boxes_y as i64;
    let box_index = |bx: i32, by: i32| by as usize * boxes_x as usize + bx as usize;
    let stride = boxes_x as usize + 1;
    let sum_index = |bx: i32, by: i32| by as usize * stride + bx as usize;
    // Free area as a summed-area table, entry (bx + 1, by + 1) holding every box at or below
    // and left of (bx, by).
    let mut supply_sum = vec![0i64; stride * (boxes_y as usize + 1)];
    let mut min_row_height = i32::MAX;
    for y in 0..row_count {
        let row_height = row_y[y as usize + 1] - row_y[y as usize];
        min_row_height = min_row_height.min(row_height);
        for x in 0..site_count {
            if free(x, y) {
                supply_sum[sum_index(x / box_w + 1, y / box_h + 1)] += row_height as i64;
            }
        }
    }
    for by in 1..=boxes_y {
        for bx in 1..=boxes_x {
            supply_sum[sum_index(bx, by)] += supply_sum[sum_index(bx - 1, by)] + supply_sum[sum_index(bx, by - 1)]
                - supply_sum[sum_index(bx - 1, by - 1)];
        }
    }
    let supply_in = |x0: i32, y0: i32, x1: i32, y1: i32| {
        supply_sum[sum_index(x1 + 1, y1 + 1)] - supply_sum[sum_index(x0, y1 + 1)]
            - supply_sum[sum_index(x1 + 1, y0)] + supply_sum[sum_index(x0, y0)]
    };
    let mut demand = vec![0i64; total_boxes as usize];
    let (mut max_width, mut max_height) = (1, 1);
    for c in cells {
        let bx = c.gx.clamp(0, site_count - 1) / box_w;
        let by = c.gy.clamp(0, row_count - 1) / box_h;
        demand[box_index(bx, by)] += c.width as i64 * c.height as i64;
        max_width = max_width.max(c.width);
        max_height = max_height.max(c.height);
    }
    if cells.is_empty() {
        return None;
    }
    // How far past its window a cell whose origin is at the window's far edge can reach; the
    // tallest cell covers at most `max_rows` rows, were they all as low as the lowest.
    let reach_x = 1 + (max_width - 1 + box_w - 1) / box_w;
    let max_rows = (max_height + min_row_height - 1) / min_row_height;
    let reach_y = 1 + (max_rows - 1 + box_h - 1) / box_h;
    let mut out = Vec::new();
    for by in 0..boxes_y {
        for bx in 0..boxes_x {
            let need = demand[box_index(bx, by)];
            if need == 0 {
                continue;
            }
            let have = supply_in((bx - 1).max(0), (by - 1).max(0), (bx + reach_x).min(boxes_x - 1),
                                 (by + reach_y).min(boxes_y - 1));
            if need > have {
                out.push(Shortfall { bx, by, demand: need, supply: have });
            }
        }
    }
    Some((out, total_boxes))
}

/// What a non-empty shortfall list prints, and whether it stops the run (`fatal`, DPL-1107).
/// Worst first by demand less supply — upstream's `std::ranges::sort`, which is not stable; for
/// the short lists insertion sort decides and keeps window order on a tie, as this does.
/// `core` the core's lower-left (DBU), `dbu` DBU per micron.
#[allow(clippy::too_many_arguments)]
pub fn report(shortfalls: &mut [Shortfall], total_boxes: i64, box_w: i32, box_h: i32, site_count: i32,
              row_count: i32, site_width: i32, row_y: &[i32], core: (i32, i32), dbu: f64, fatal: bool,
              quiet: bool) -> Vec<LogLine> {
    shortfalls.sort_by_key(|s| std::cmp::Reverse(s.demand - s.supply));
    let um = |v: i64| v as f64 / dbu;
    let box_x_um = |bx: i32| um(core.0 as i64 + bx as i64 * box_w as i64 * site_width as i64);
    let box_y_um = |by: i32| um(core.1 as i64 + row_y[(by * box_h) as usize] as i64);
    let area_um2 = |a: i64| (a * site_width as i64) as f64 / (dbu * dbu);
    let mut v = Vec::new();
    if !quiet {
        let w_um = um(box_w.min(site_count) as i64 * site_width as i64);
        let h_um = um(row_y[box_h.min(row_count) as usize] as i64);
        v.push(LogLine { level: "INFO", code: 1106, text: format!(
            "{} of {} windows of {:.1} x {:.1} um hold more cells than the free sites within +/- {} sites and +/- {} rows of them can take (area of cells / free area reachable, um^2):",
            shortfalls.len(), total_boxes, w_um, h_um, box_w, box_h), quiet: false });
        for s in shortfalls.iter().take(10) {
            v.push(LogLine { level: "INFO", code: 1109, text: format!("  window at ({:.1}, {:.1}) um: {:.2} / {:.2}",
                box_x_um(s.bx), box_y_um(s.by), area_um2(s.demand), area_um2(s.supply)), quiet: false });
        }
    }
    let nowhere = shortfalls.iter().all(|s| s.supply == 0);
    let (wx, wy) = (box_x_um(shortfalls[0].bx), box_y_um(shortfalls[0].by));
    let why = if nowhere {
        "No free site is within reach of them at all: the rows around them are full or absent."
    } else {
        "The cells there outnumber the sites they can reach: density, or a channel too narrow for what was put in it."
    };
    if fatal {
        v.push(LogLine { level: "ERROR", code: 1107, text: format!(
            "The placement cannot be legalized within the displacement window: {} window(s) need more sites than any search order can reach (worst at ({wx:.1}, {wy:.1}) um). {why} -max_displacement widens the window; the fix belongs to the placement before this stage.",
            shortfalls.len()), quiet: false });
    } else {
        v.push(LogLine { level: "WARNING", code: 1108, text: format!(
            "{} window(s) need more sites than are within the displacement window (worst at ({wx:.1}, {wy:.1}) um). {why} The negotiation legalizer may still legalize them by moving cells further.",
            shortfalls.len()), quiet: false });
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(n: i32, h: i32) -> Vec<i32> {
        (0..=n).map(|i| i * h).collect()
    }

    /// Upstream rule (`checkWindowSupply`, OpenROAD #12122; the `WindowSupplyTest` gtests): a
    /// window of 4 sites by 1 row reaches 3 x 2 windows from the core's corner, 24 sites. Thirty
    /// 3-site cells stacked there are a shortfall; three are not.
    #[test]
    fn windows_that_cannot_hold_their_cells_are_shortfalls() {
        let r = rows(10, 100);
        let stack = |n: usize| vec![Demand { gx: 0, gy: 0, width: 3, height: 100 }; n];
        let (s, total) = shortfalls(40, 10, 4, 1, &r, &|_, _| true, &stack(30)).unwrap();
        assert_eq!(total, 100);
        assert_eq!(s, vec![Shortfall { bx: 0, by: 0, demand: 9000, supply: 2400 }]);
        let (s, _) = shortfalls(40, 10, 4, 1, &r, &|_, _| true, &stack(3)).unwrap();
        assert!(s.is_empty(), "9 sites against 24");
        assert!(shortfalls(40, 10, 4, 1, &r, &|_, _| true, &[]).is_none(), "no cell, no check");
        assert!(shortfalls(40, 10, 0, 1, &r, &|_, _| true, &stack(3)).is_none());
    }

    /// Upstream rule: the reach grows on the high sides by the widest cell (and the tallest, in
    /// rows of the lowest row height), and the low sides by one window only; a site that is not
    /// free counts nothing.
    #[test]
    fn the_reach_follows_the_largest_cell_and_only_free_sites_count() {
        let r = rows(4, 100);
        // Window 2 sites x 1 row; a cell 5 sites wide reaches 1 + ceil(4/2) = 3 windows right.
        let c = [Demand { gx: 0, gy: 0, width: 5, height: 100 }; 2];
        let (s, _) = shortfalls(20, 4, 2, 1, &r, &|x, _| x < 8, &c).unwrap();
        assert!(s.is_empty(), "8 free sites in reach x 2 rows = 1600 >= 1000; one window right would be 800");
        let (s, _) = shortfalls(20, 4, 2, 1, &r, &|x, y| x < 2 && y == 0, &c).unwrap();
        assert_eq!(s, vec![Shortfall { bx: 0, by: 0, demand: 1000, supply: 200 }]);
    }

    /// Upstream rule (`reportWindowShortfalls`): worst first; DPL-1106 and up to ten DPL-1109
    /// lines (not under quiet), then DPL-1108 (negotiation) or DPL-1107 (diamond), whose reason
    /// says "no free site" only when every shortfall had none.
    #[test]
    fn the_report_lists_the_worst_first_and_warns_or_stops() {
        let r = rows(10, 1400);
        // Worst by demand less supply, not by demand: window 1 asks less but has nothing.
        let mut s = vec![Shortfall { bx: 0, by: 0, demand: 30000, supply: 24000 }, Shortfall { bx: 1, by: 0, demand: 10000, supply: 0 }];
        let v = report(&mut s, 4, 9, 1, 18, 10, 380, &r, (28000, 28000), 2000.0, false, false);
        assert_eq!(v[0].code, 1106);
        assert!(v[0].text.starts_with("2 of 4 windows of 1.7 x 0.7 um hold more cells"), "{}", v[0].text);
        assert_eq!(v[1].text, "  window at (15.7, 14.0) um: 0.95 / 0.00");
        assert_eq!(v[2].text, "  window at (14.0, 14.0) um: 2.85 / 2.28");
        assert_eq!((v[3].level, v[3].code), ("WARNING", 1108));
        assert!(v[3].text.contains("(worst at (15.7, 14.0) um). The cells there outnumber"));
        let mut s = vec![Shortfall { bx: 0, by: 0, demand: 10, supply: 0 }];
        let v = report(&mut s, 1, 9, 1, 18, 10, 380, &r, (28000, 28000), 2000.0, true, true);
        assert_eq!(v.len(), 1, "quiet keeps only the verdict");
        assert_eq!((v[0].level, v[0].code), ("ERROR", 1107));
        assert!(v[0].text.contains("No free site is within reach of them at all"));
    }
}
