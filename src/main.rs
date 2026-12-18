// SPDX-License-Identifier: Apache-2.0
//! `vyges-dpl` — detailed placement.
use std::process::ExitCode;
use vyges_opendb::Db;

/// One reference line (`[SEVERITY DPL-nnnn] text`): an event under its code, and the plain line
/// still on stderr — the correlation scorers read it there.
fn ref_line_out(sev: &str, code: &str, text: String) {
    use vyges_events::{emit, Event, Severity};
    let severity = match sev {
        "WARNING" => Severity::Warn,
        "ERROR" => Severity::Error,
        _ => Severity::Info,
    };
    // In text the plain line IS the event's terminal form; emitting it too would print it twice.
    if !vyges_events::text_mode() {
        emit(&Event::new("vyges-dpl", severity, text.clone()).with_code(code));
    }
    eprintln!("[{sev} {code}] {text}");
}

macro_rules! ref_line {
    ($sev:expr, $code:expr, $($t:tt)*) => { ref_line_out($sev, $code, format!($($t)*)) };
}

/// A line of the optimizer's log as the reference prints it: a reference line when it is one,
/// else plain text (an event either way).
fn log_line(l: &str) {
    let parsed = l.strip_prefix('[').and_then(|r| r.split_once("] ")).and_then(|(tag, text)| tag.split_once(' ').map(|(sev, code)| (sev, code, text)));
    match parsed {
        Some((sev, code, text)) => ref_line_out(sev, code, text.to_string()),
        None => {
            if !vyges_events::text_mode() {
                vyges_events::emit(&vyges_events::Event::new("vyges-dpl", vyges_events::Severity::Info, l.to_string()));
            }
            eprintln!("{l}");
        }
    }
}

/// Our diagnostic: an event (`DPL-ERROR`); text after a blank line (the usage) stays plain help.
fn diag_out(msg: String) {
    let (head, help) = match msg.split_once("\n\n") {
        Some((h, rest)) => (h.to_string(), Some(rest.to_string())),
        None => (msg, None),
    };
    let text = head.strip_prefix("vyges-dpl: ").unwrap_or(&head).to_string();
    vyges_events::emit(&vyges_events::Event::new("vyges-dpl", vyges_events::Severity::Error, text).with_code("DPL-ERROR"));
    if let Some(h) = help {
        eprintln!("{h}");
    }
}

macro_rules! diag {
    ($($t:tt)*) => { diag_out(format!($($t)*)) };
}

/// A run's summary line: an event (`DPL-DONE`, the run-outcome code every engine uses) and the
/// plain line (scripts read it) — in text the plain line alone, which is the same message.
fn summary_out(text: String) {
    if !vyges_events::text_mode() {
        vyges_events::emit(&vyges_events::Event::new("vyges-dpl", vyges_events::Severity::Info, text.clone()).with_code("DPL-DONE"));
    }
    eprintln!("{text}");
}

macro_rules! summary {
    ($($t:tt)*) => { summary_out(format!($($t)*)) };
}


/// The machine-readable contract `vyges mcp` and the docs generator read.
///
/// ⛔ **`maturity` has exactly THREE legal values** — `discovered`, `structured`,
/// `workflow-validated` — and `partial`, which this said until 2026-09-02, is not one of them.
/// `Maturity::parse` returns `None` for an unknown word and the JSON schema's `enum` rejects it,
/// so an invalid maturity does not read as a modest claim: it degrades to `discovered`, where
/// `can_assert()` is false and **the verdict is suppressed to `unknown` however well-formed the
/// assertion is**. A word chosen to be humble silently threw the result away.
///
/// 🔑 **The rung describes the shape of the EVIDENCE, not feature completeness.** `structured` is
/// "publishes a versioned operation and a normalized result"; `workflow-validated` additionally
/// requires a pinned design in-repo that the test suite runs end to end and asserts against. This
/// engine's correlation harness lives outside the repository, so `structured` is the honest rung.
/// What is unbuilt goes in `provenance_limitations`, which is required and can carry nuance.
///
/// ⚠️ A descriptor that outlives the truth is this suite's recurring defect — `pad` called five
/// shipped commands "not implemented", `tap` said "NOTHING IS PLACED" after scoring 9 of 9, and
/// this one said legalization was unimplemented while it matched the reference on every case.
///
/// ⚠️ **And it hit this engine too, in the OTHER direction**: this descriptor said
/// *"`detailed_placement` (legalization) is NOT implemented ... never makes one legal"* while
/// legalization was matching the reference on every comparable case. ⟹ **A descriptor rots
/// toward whatever was true when it was written**, understating as readily as overstating, and
/// nothing fails when it does. It is read by `vyges mcp` and rendered verbatim into the docs.
/// The pin, inherited from the crate every engine already depends on.
const CRATE_PIN: &str = vyges_opendb::OPENROAD_PIN;

/// The pin this binary was built against, injected into the descriptor at print time.
///
/// 🔑 **One definition for the whole programme, inherited rather than typed** — the SHA lives in
/// `openroad-pin.yaml` in `vyges-opendb-lib` and reaches here through `vyges-opendb`.
///
/// ⛔ **`dpl` was the ONE engine of eight still spelling the pin out as a literal**, and the
/// 2026-09-03 re-pin is how that surfaced: rebuilt against `7d490b8`, this binary went on
/// reporting `945a9f4` because the string is what it prints, not what it links. The other seven
/// had used this token since 2026-08-29. ⟹ **A self-reported pin that cannot disagree with the
/// build reports nothing** — `--pins` compares this against the oracle a harness is about to
/// launch, and a hand-typed constant makes that comparison vacuous.
const PIN_TOKEN: &str = "@OPENROAD_PIN@";

fn describe() -> String {
    DESCRIBE.replace(PIN_TOKEN, CRATE_PIN)
}

const DESCRIBE: &str = r#"{
  "schema": "vyges-tool-descriptor/1.1",
  "openroad_pin": "@OPENROAD_PIN@",
  "name": "dpl",
  "summary": "detailed placement: legality checking and legalization over the design database",
  "maturity": "structured",
  "provenance_limitations": [
    "input_hash covers the argument vector, not the content of the .odb it names.",
    "LEGALIZATION is implemented and is the default path: the NEGOTIATION legalizer, which is what the reference's `detailed_placement` runs when `-use_diamond_legalizer` is absent. `--use-diamond-legalizer` selects the other one. The two produce DIFFERENT placements, so the report names which ran.",
    "At pin 4155ac31, `detailed_placement` matches the reference on 83 of 83 comparable cases (log 71 of 71), including the six pdn_via cases run with -pdn_aware (fixed supply vias: a pin or obstruction of the cell may not come within the via layer's spacing of a supply via, unless the pin is on the via's own net). Earlier, at pin 27288f5c90265ae5296b2f5a9fa6e8714fa191ad, `detailed_placement` matched the reference on 78 of 78 comparable cases, including the 2 cases the reference added in that window for pins under power-via-stack metal (blocked_via_layers; blocked_via_pins, decided by `optimize_mirroring`): a pin shape that would touch power via or patch metal outside the stripes, grown by the layer's min spacing less one, is a blocked-layers violation in the legalizer, the checker and mirroring alike. Earlier, at pin da9f29f18b6487825aa880597176e0fa97110b31, with placement padding modelled, `detailed_placement` matched the reference on 67 of 67 comparable cases -- a case with no archived golden is scored against a fresh reference run of its own flow -- including aes (21340 components), cases followed by `filler_placement` or `remove_fillers` and scored with them, eight region (fence) designs on both legalizers, and every `optimize_mirroring` case (mirror1-3 on gcd, 138-140 cells flipped; mirror_edge_spacing, where the edge-spacing rule vetoes a flip). Skipped, and named: the 9 cases that run only `improve_placement` (NOT implemented), and 3 whose input file is not in the reference checkout. Earlier, at pin 7d490b8ecd357199c0c0e9f3e32becd5eb507c34, it matched 28 of 28 comparable cases from its own regression suite, including aes (21340 components), ibex (34184) and gcd (549). The agreement is SWEEP-LEVEL, not final-placement only -- the reference's per-iteration debug trace and this engine's match line for line, every cell, every iteration, on simple05, simple07, gcd (574 lines) and hybrid_cells.",
    "It read 18 of 28 when the pin first moved from 945a9f48dc6e5cc91d865daa92c45a1094cb682c, because the reference reworked the negotiation legalizer's INITIAL SNAPPING across 7 commits and refreshed 24 of its own goldens. Four mechanisms were transcribed to recover it: `Grid::gridRoundX` (initial x ROUNDS to the nearest site rather than truncating), `displacementInSites`/`rowDispInSites` replacing the deleted `NegCell::displacement()` so displacement is site widths on BOTH axes, `initialSnap()`'s diamond search in place of a four-direction scan, and -- the one that mattered most -- running that snap as its OWN pass after every fixed cell is blockaded, testing grid CAPACITY rather than merely whether a site exists.",
    "BUT 35 of the reference's 63 `detailed_placement` cases are OUTSIDE that number and are not scored at all: 12 ship no golden, 8 need filler placement, 7 declare REGIONS/GROUPS, 7 need placement padding values, 1 needs both. `18 of 28` is a claim about what the corpus asks, not about every design.",
    "AND THE DENOMINATOR IS SHORT: the reference ships 69 .tcl cases calling `detailed_placement`, not 63. Five of them -- report_failures, fragmented_row03, pad02, fillers8, obstruction2 -- wrap the call as `catch { detailed_placement }`, so the harness's command filter does not see them and they are scored by nothing. All five are error-path cases.",
    "All four of `countDRCViolations` terms are evaluated by the legalizer: edge spacing, padding, one-site gaps and `checkBlockedLayers` -- both its stages, the vertical M2/M3 stripe mask against the layers a cell's pins use (and the one above, for via access), and the power via / patch metal against each pin shape placed at the candidate position and orientation. `checkEdgeSpacing` reads each master's LEF58 cell edges and the technology's cell-edge spacing table from the database; the reference's edge_spacing case matches component for component, its sweep trace identical.",
    "Every instance the model filter excluded is named and counted in `filtered_out` on every run. A filter that drops instances silently is indistinguishable from a design that has none of them.",
    "`-disallow_one_site_gaps` is NOT accepted: the reference deprecated it (DPL-3/DPL-4) and derives the setting from `hasOneSiteMaster()`, so the flag cannot change the result. `-incremental` is not implemented and is named in `not_done`.",
    "All NINE of the reference's check families are evaluated: site alignment, placed, overlap, in_rows, region_placement, padding, edge_spacing, blocked_layers and one_site_gap. A family that cannot run on a design is named in the report's `not_checked` field, because a clean verdict from a partial checker must not read as a complete one. Families that ran under a restriction are named in `limitations` rather than left to be inferred.",
    "Site alignment is CORE-RELATIVE: the reference compares `cell->getLeft() % siteWidth` where getLeft() is relative to core_.xMin(). Measured on aes.defok, reading it as an absolute coordinate reports every one of 21340 cells misaligned on a design the reference calls clean.",
    "A site-alignment failure removes the cell from the overlap comparison entirely. That is a side effect of the reference's `continue`, not a separate rule: checkOverlap is what paints a cell into its pixels, so a cell that was skipped is never there for a later cell to collide with.",
    "OVERLAP is the reference's pixel walk, in the reference's visit order (instances sorted by NAME): a cell fails only when a square it covers already holds an EARLIER cell it genuinely overlaps, so only the later cell of a pair is reported. An earlier rectangle sweep reported both, and its claim that the failing set matched was wrong -- the checker gate measured it on check2.",
    "status is one of clean, violations, vacuous or error. VACUOUS IS NOT CLEAN: it means the run examined no cell, and a design with no instances is an absent placement rather than a legal one.",
    "check-placement is scored by a gate over every reference case that calls check_placement: the reference places the design, our checker reads that database, and its failing cells per family are compared with a fresh reference run's own warnings. At pin 4155ac31, 85 of 85 comparable cases agree, and 85 of 85 with --raw; --pdn-aware adds the fixed supply vias family. At pin 27288f5c90265ae5296b2f5a9fa6e8714fa191ad, 77 of 78 comparable cases agree; in the one that differs, blocked_via_layers (added to the reference in that window), the reference reports 2 blocked-layer cells and this checker none, because the reference now also blocks pins under power-via-stack metal. At pin da9f29f18b6487825aa880597176e0fa97110b31, 76 of 76 comparable cases agreed, set_placement_padding passed as --padding-* flags. Skipped, and named: 3 whose input file is not in the reference checkout. Every case is legalized before it is checked, so a second run (--raw) checks the INPUT placement instead, where the families actually fail: 76 of 76 agree there too, region_placement failing on all 8 region designs. One-site gaps are checked in a second pass after every cell is painted, with the checker's own checkOneSiteGaps; no comparable case reports one, so that rule is pinned by constructed cases only. Earlier, at pin 945a9f48dc6e5cc91d865daa92c45a1094cb682c, it was correlated by hand on three designs."
  ],
  "invocation": {
    "args_template": ["check-placement", "{odb}"],
    "optional": [{ "arg": "out", "flag": "-o" }, { "arg": "pdn_aware", "flag": "--pdn-aware" }, { "arg": "fixed", "flag": "--fixed" }, { "arg": "placeable", "flag": "--placeable" }],
    "emits_json": true,
    "findings_exit_codes": [1]
  },
  "inputs": {
    "type": "object",
    "required": ["odb"],
    "properties": {
      "odb": { "type": "string", "description": "the design database to check" },
      "out": { "type": "string", "description": "write the report to FILE instead of stdout" },
      "pdn_aware": { "type": "boolean", "description": "also check every cell against the fixed supply (PDN) vias, as after detailed_placement -pdn_aware" },
      "fixed": { "type": "boolean", "description": "check only the fixed instances and macros (a floorplan check, as check_placement -fixed)" },
      "placeable": { "type": "boolean", "description": "check only the movable cells, against the fixed ones (as check_placement -placeable)" }
    }
  },
  "consumes": ["odb"],
  "produces": ["placement_check", "odb"],
  "artifacts": [
    { "role": "placement_check", "field": "report_path" },
    { "role": "odb", "field": "out_odb" }
  ],
  "assertion": { "id": "placement-legal", "field": "status", "pass_when": { "eq": "clean" } },
  "tools": [
    {
      "name": "dpl.detailed_placement",
      "summary": "legalize the placement -- negotiated congestion by default",
      "invocation": {
        "args_template": ["detailed-placement", "{odb}"],
        "optional": [
          { "arg": "out_odb", "flag": "--out-odb" },
          { "arg": "dry_run", "flag": "--dry-run" },
          { "arg": "use_diamond_legalizer", "flag": "--use-diamond-legalizer" },
          { "arg": "max_displacement", "flag": "--max-displacement" },
          { "arg": "site_search_window", "flag": "--site-search-window" },
          { "arg": "row_search_window", "flag": "--row-search-window" },
          { "arg": "drc_penalty", "flag": "--drc-penalty" },
          { "arg": "disable_window_extension", "flag": "--disable-window-extension" },
          { "arg": "pdn_aware", "flag": "--pdn-aware" }
        ],
        "emits_json": true,
        "findings_exit_codes": [1]
      },
      "inputs": {
        "type": "object",
        "required": ["odb"],
        "properties": {
          "odb": { "type": "string", "description": "the design database (.odb)" },
          "out_odb": { "type": "string", "description": "write the legalized database here" },
          "dry_run": { "type": "boolean", "description": "legalize and report, write nothing" },
          "use_diamond_legalizer": { "type": "boolean", "description": "use the diamond search instead of negotiation" },
          "max_displacement": { "type": "string", "description": "cap the move at N sites and M rows, 'N' or 'N,M' (default 500,100)" },
          "site_search_window": { "type": "integer", "description": "base search width along the row, in sites (default 20)" },
          "row_search_window": { "type": "integer", "description": "base search height, in rows (default 5)" },
          "drc_penalty": { "type": "number", "description": "cost added per DRC violation at a candidate site (default 5)" },
          "disable_window_extension": { "type": "boolean", "description": "do not widen the search past a macro or a wall" },
          "pdn_aware": { "type": "boolean", "description": "keep cells clear of fixed supply (PDN) vias" }
        }
      },
      "assertion": { "id": "placement-legalized", "field": "status", "pass_when": { "eq": "legalized" } }
    },
    {
      "name": "dpl.filler_placement",
      "summary": "fill every empty site run with filler masters",
      "invocation": {
        "args_template": ["filler-placement", "{odb}", "{patterns}"],
        "optional": [{ "arg": "out_odb", "flag": "--out-odb" }, { "arg": "prefix", "flag": "--prefix" }],
        "emits_json": true
      },
      "inputs": {
        "type": "object",
        "required": ["odb", "patterns"],
        "properties": {
          "odb": { "type": "string", "description": "the design database (.odb)" },
          "patterns": {
            "type": ["string", "array"],
            "items": { "type": "string" },
            "description": "filler master name patterns, one per entry (glob, e.g. sky130_fd_sc_hd__fill_*)"
          },
          "out_odb": { "type": "string", "description": "write the filled database here" },
          "prefix": { "type": "string", "description": "filler instance name prefix (default FILLER_)" }
        }
      },
      "assertion": { "id": "placement-filled", "field": "status", "pass_when": { "eq": "filled" } }
    },
    {
      "name": "dpl.remove_fillers",
      "summary": "destroy every filler instance (an unlocked CORE_SPACER)",
      "invocation": { "args_template": ["remove-fillers", "{odb}"], "optional": [{ "arg": "out_odb", "flag": "--out-odb" }], "emits_json": true },
      "inputs": {
        "type": "object",
        "required": ["odb"],
        "properties": {
          "odb": { "type": "string", "description": "the design database (.odb)" },
          "out_odb": { "type": "string", "description": "write the database here" }
        }
      },
      "assertion": { "id": "fillers-removed", "field": "status", "pass_when": { "eq": "removed" } }
    },
    {
      "name": "dpl.optimize_mirroring",
      "summary": "flip placed cells about Y where that does not lengthen their nets",
      "invocation": { "args_template": ["optimize-mirroring", "{odb}"], "optional": [{ "arg": "out_odb", "flag": "--out-odb" }, { "arg": "pdn_aware", "flag": "--pdn-aware" }], "emits_json": true },
      "inputs": {
        "type": "object",
        "required": ["odb"],
        "properties": {
          "odb": { "type": "string", "description": "the design database (.odb)" },
          "out_odb": { "type": "string", "description": "write the database here" },
          "pdn_aware": { "type": "boolean", "description": "also reject a flip that comes too close to a fixed supply (PDN) via" }
        }
      },
      "assertion": { "id": "mirroring-optimized", "field": "status", "pass_when": { "eq": "optimized" } }
    },
    {
      "name": "dpl.improve_placement",
      "summary": "detailed placement improvement (mis, global/vertical swap, reorder, random moves, orient)",
      "invocation": {
        "args_template": ["improve-placement", "{odb}"],
        "optional": [
          { "arg": "dump_setup", "flag": "--dump-setup" },
          { "arg": "out_odb", "flag": "--out-odb" },
          { "arg": "random_seed", "flag": "--random-seed" },
          { "arg": "max_displacement", "flag": "--max-displacement" },
          { "arg": "trace_stages", "flag": "--trace-stages" },
          { "arg": "report_one_site_gaps", "flag": "--report-one-site-gaps" },
          { "arg": "inject_stage", "flag": "--inject-stage" },
          { "arg": "start_stage", "flag": "--start-stage" },
          { "arg": "stop_stage", "flag": "--stop-stage" },
          { "arg": "rng_skip", "flag": "--rng-skip" }
        ],
        "emits_json": true
      },
      "inputs": {
        "type": "object",
        "required": ["odb"],
        "properties": {
          "odb": { "type": "string", "description": "the design database (.odb)" },
          "dump_setup": { "type": "boolean", "description": "print the manager state after the shift legalizer" },
          "out_odb": { "type": "string", "description": "write the improved database here" },
          "random_seed": { "type": "integer", "description": "the optimizers' random seed (default 1)" },
          "max_displacement": { "type": "string", "description": "move cap in ROW HEIGHTS, 'X' or 'X,Y' (the reference's -max_displacement)" },
          "trace_stages": { "type": "boolean", "description": "print each stage's generator state and cell positions" },
          "report_one_site_gaps": { "type": "boolean", "description": "print the cells the one-site-gap check would record, on any design" },
          "inject_stage": { "type": "string", "description": "correlation aid: place the cells as FILE's VYGS begin record for the start stage says" },
          "start_stage": { "type": "string", "description": "correlation aid: skip the stages before this one" },
          "stop_stage": { "type": "string", "description": "correlation aid: stop after this stage" },
          "rng_skip": { "type": "integer", "description": "correlation aid: discard N draws before the start stage" }
        }
      },
      "assertion": { "id": "placement-improved", "field": "status", "pass_when": { "eq": "improved" } }
    }
  ]
}"#;

const USAGE: &str = "\
vyges physical dpl — detailed placement: legality checking and legalization over the design database

USAGE:
  vyges physical dpl check-placement    <design.odb> [--json] [-o FILE] [--padding-* ...] [--pdn-aware] [--fixed] [--placeable]
  vyges physical dpl detailed-placement <design.odb> [--out-odb FILE] [--dry-run] [OPTIONS]
  vyges physical dpl filler-placement   <design.odb> PATTERN... [--prefix P] [--out-odb FILE]
  vyges physical dpl remove-fillers     <design.odb> [--out-odb FILE]
  vyges physical dpl optimize-mirroring <design.odb> [--out-odb FILE] [--pdn-aware]
  vyges physical dpl improve-placement  <design.odb> [--out-odb FILE] [--random-seed N] [--max-displacement X[,Y]] [--padding-* ...]
                                        (in progress: mis/gs/vs/ro not built; --rng-skip N stands in)
  vyges physical dpl --describe | --help | --version

OPTIONS:
  --out-odb FILE            write the legalized database here (default: nothing is written)
  --dry-run                 legalize and report, write no database
  --use-diamond-legalizer   use the diamond search instead of negotiation (the reference's flag)
  --max-displacement N[,M]  cap the move at N sites and M rows (default: 500,100)
  --site-search-window N    base search width along the row, in sites (default: 20)
  --row-search-window N     base search height, in rows (default: 5)
  --drc-penalty F           cost added per DRC violation at a candidate site (default: 5)
  --disable-window-extension  do not widen the search window past a macro or a wall
  --pdn-aware               keep cells clear of fixed supply (PDN) vias; also accepted by
                            check-placement and optimize-mirroring, which then check them too
                            (the reference's -pdn_aware, which later commands inherit)
  --fixed                   check-placement: check only the fixed instances and macros (a
                            floorplan check; the movable cells are not read)
  --placeable               check-placement: check only the movable cells, against the fixed
                            ones (neither flag, or both: check everything)
  -o FILE                   write the report to FILE instead of stdout
  --json                    emit JSON (the default)
  --describe                print a machine-readable JSON description of the command

EXIT STATUS:
  0  legalized   every cell was seated; the database was written unless --dry-run
  0  clean       check-placement found no violation
  0  vacuous     the run placed nothing -- NOT a completed legalization; read the count
  1  failed      a cell could not be seated, or a check family found violations
  2  error       usage error, an unreadable database, or a failed write

⛔ SCOPE: legalization runs the NEGOTIATION legalizer, which is the reference's default path;
   `--use-diamond-legalizer` selects the diamond one, as the reference's own flag does. Whichever
   runs, what it does NOT implement is named in `not_done` on every run rather than omitted,
   and every instance the model filter excluded is named in `filtered_out`.

⚠️ All nine of the reference's check families are evaluated. A family that cannot run on a design
   is reported in `not_checked` rather than passed over in silence, and a family that ran under
   a restriction says so in `limitations`.

ℹ️ `-disallow_one_site_gaps` has no equivalent here ON PURPOSE: the reference deprecated it and
   derives the setting from `hasOneSiteMaster()`, so the flag cannot change the result.
   `-incremental` is not implemented and is named in `not_done`.
";

// On Linux the whole binary (Rust, C and C++) allocates through TCMalloc, as the reference does: naming
// the crate links it in place of `malloc` and `operator new`. See Cargo.toml for the pin.
// Not when this file is built into the library as `cli_main` (feature `suite`): the suite's binaries link
// it themselves.
#[cfg(all(feature = "tcmalloc", not(feature = "suite")))]
extern crate vyges_tcmalloc_lib;

pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // ⛔ Before any database exists: libodb then logs to the events trail (stderr) only, and
    // stdout carries nothing but the report a caller parses.
    vyges_opendb::init_events_logging();
    match args.first().map(String::as_str) {
        None | Some("--help") | Some("-h") => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        Some("--describe") => {
            println!("{}", describe());
            ExitCode::SUCCESS
        }
        Some("--version") => {
            println!("vyges-dpl {} ({})", vyges_dpl::VERSION, env!("VYGES_GIT_SHA"));
            println!("{}", vyges_dpl::COPYRIGHT);
            ExitCode::SUCCESS
        }
        Some("check-placement") => check(&args[1..]),
        Some("detailed-placement") => legalize(&args[1..]),
        Some("filler-placement") => fill(&args[1..]),
        Some("remove-fillers") => remove_fillers(&args[1..]),
        Some("optimize-mirroring") => optimize_mirroring(&args[1..]),
        Some("improve-placement") => improve_placement(&args[1..]),
        // A diagnostic, not a command anyone should need in a flow.
        Some("grid-facts") => {
            let Some(p) = args.get(1) else { diag!("vyges-dpl: need <design.odb>"); return ExitCode::from(2) };
            match Db::open(p) {
                Ok(db) => {
                    println!("{}", serde_json::to_string_pretty(&vyges_dpl::check::grid_facts(&db)).unwrap());
                    ExitCode::SUCCESS
                }
                Err(e) => { diag!("vyges-dpl: cannot open {p}: {e}"); ExitCode::from(2) }
            }
        }
        Some(other) => {
            diag!("vyges-dpl: unknown command `{other}`\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// `filler_placement [-prefix P] [-verbose] masters` — fill every empty site run.
///
/// `filler-placement <design.odb> PATTERN… [--prefix P] [--out-odb OUT]`. Each PATTERN is a Tcl
/// `string match` glob over master names (`FILL*`), as `get_masters_arg` reads its list.
fn fill(args: &[String]) -> ExitCode {
    let (mut odb, mut out_odb, mut prefix, mut patterns) = (None, None, "FILLER_".to_string(), Vec::new());
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out-odb" => { i += 1; out_odb = args.get(i).cloned(); }
            "--prefix" => { i += 1; prefix = args.get(i).cloned().unwrap_or_default(); }
            // `-verbose` prints the per-master usage table; the fill is the same either way.
            "--verbose" => {}
            a if odb.is_none() => odb = Some(a.to_string()),
            a => patterns.push(a.to_string()),
        }
        i += 1;
    }
    let Some(path) = odb else {
        diag!("vyges-dpl: filler-placement needs <design.odb> PATTERN…\n\n{USAGE}");
        return ExitCode::from(2);
    };
    // `sta::check_argc_eq1`: exactly one master list — here one or more patterns.
    if patterns.is_empty() {
        diag!("vyges-dpl: filler-placement needs at least one master PATTERN");
        return ExitCode::from(2);
    }
    let mut db = match Db::open(&path) {
        Ok(d) => d,
        Err(e) => { diag!("vyges-dpl: cannot open {path}: {e}"); return ExitCode::from(2); }
    };
    let res = match vyges_dpl::fillers::filler_placement(&mut db, &patterns, &prefix) {
        Ok(r) => r,
        Err(e) => {
            println!("{}", serde_json::json!({ "tool": "vyges-dpl", "command": "filler-placement",
                                               "status": "error", "error": e.to_string() }));
            diag!("vyges-dpl: {e}");
            return ExitCode::from(1);
        }
    };
    for p in &res.unmatched_patterns {
        ref_line!("WARNING", "DPL-0028", "{p} did not match any masters.");
    }
    ref_line!("INFO", "DPL-0001", "Placed {} filler instances.", res.fillers.len());
    if let Some(o) = out_odb.as_deref() {
        if let Err(e) = db.write(o) {
            diag!("vyges-dpl: cannot write {o}: {e}");
            return ExitCode::from(2);
        }
    }
    println!("{}", serde_json::to_string_pretty(&serde_json::json!({
        "tool": "vyges-dpl", "command": "filler-placement", "status": "filled",
        "fillers": res.fillers.len(), "unmatched_patterns": res.unmatched_patterns,
        "placed": res.fillers,
    })).expect("valid JSON"));
    ExitCode::SUCCESS
}

/// `remove_fillers` — destroy every filler instance (`isFiller`: an unlocked CORE_SPACER).
fn remove_fillers(args: &[String]) -> ExitCode {
    let (mut odb, mut out_odb) = (None, None);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out-odb" => { i += 1; out_odb = args.get(i).cloned(); }
            a if odb.is_none() => odb = Some(a.to_string()),
            a => {
                diag!("vyges-dpl: remove-fillers: unexpected argument {a}\n\n{USAGE}");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }
    let Some(path) = odb else {
        diag!("vyges-dpl: remove-fillers needs <design.odb>\n\n{USAGE}");
        return ExitCode::from(2);
    };
    let mut db = match Db::open(&path) {
        Ok(d) => d,
        Err(e) => { diag!("vyges-dpl: cannot open {path}: {e}"); return ExitCode::from(2); }
    };
    let removed = match vyges_dpl::fillers::remove_fillers(&mut db) {
        Ok(r) => r,
        Err(e) => { diag!("vyges-dpl: {e}"); return ExitCode::from(1); }
    };
    if let Some(o) = out_odb.as_deref() {
        if let Err(e) = db.write(o) {
            diag!("vyges-dpl: cannot write {o}: {e}");
            return ExitCode::from(2);
        }
    }
    println!("{}", serde_json::to_string_pretty(&serde_json::json!({
        "tool": "vyges-dpl", "command": "remove-fillers", "status": "removed",
        "removed": removed.len(), "instances": removed,
    })).expect("valid JSON"));
    ExitCode::SUCCESS
}

/// `optimize_mirroring` — flip cells about Y where that does not lengthen their nets.
fn optimize_mirroring(args: &[String]) -> ExitCode {
    let (mut odb, mut out_odb, mut pdn_aware) = (None, None, false);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out-odb" => { i += 1; out_odb = args.get(i).cloned(); }
            "--pdn-aware" => pdn_aware = true,
            a if odb.is_none() => odb = Some(a.to_string()),
            a => {
                diag!("vyges-dpl: optimize-mirroring: unexpected argument {a}\n\n{USAGE}");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }
    let Some(path) = odb else {
        diag!("vyges-dpl: optimize-mirroring needs <design.odb>\n\n{USAGE}");
        return ExitCode::from(2);
    };
    let mut db = match Db::open(&path) {
        Ok(d) => d,
        Err(e) => { diag!("vyges-dpl: cannot open {path}: {e}"); return ExitCode::from(2); }
    };
    let rep = match vyges_dpl::mirror::optimize_mirroring_with(&mut db, pdn_aware) {
        Ok(r) => r,
        Err(e) => { diag!("vyges-dpl: {e}"); return ExitCode::from(1); }
    };
    for (code, text) in &rep.warnings {
        ref_line!("WARNING", &format!("DPL-{code:04}"), "{text}");
    }
    if !rep.mirrored.is_empty() {
        ref_line!("INFO", "DPL-0020", "Mirrored {} instances", rep.mirrored.len());
    }
    if !rep.edge_spacing_rejected.is_empty() {
        ref_line!("INFO", "DPL-0024", "Skipped {} instances that would violate cell edge spacing rules when mirrored",
                  rep.edge_spacing_rejected.len());
    }
    if !rep.blocked_layers_rejected.is_empty() {
        ref_line!("INFO", "DPL-0040", "Skipped {} instances that would short pins to power via metal when mirrored",
                  rep.blocked_layers_rejected.len());
    }
    if let Some(o) = out_odb.as_deref() {
        if let Err(e) = db.write(o) {
            diag!("vyges-dpl: cannot write {o}: {e}");
            return ExitCode::from(2);
        }
    }
    println!("{}", serde_json::to_string_pretty(&serde_json::json!({
        "tool": "vyges-dpl", "command": "optimize-mirroring", "status": "optimized",
        "candidates": rep.candidates, "mirrored": rep.mirrored,
        "edge_spacing_rejected": rep.edge_spacing_rejected,
        "blocked_layers_rejected": rep.blocked_layers_rejected,
    })).expect("valid JSON"));
    ExitCode::SUCCESS
}

/// `improve_placement` — the whole script (`mis`, `gs`, `vs`, `ro`, the random improver, `orient`).
/// ⬜ The one-site-gap REPAIR is not built; a design that needs it is reported in `not_done`.
fn improve_placement(args: &[String]) -> ExitCode {
    let (mut odb, mut out_odb, mut dump, mut opts) = (None, None, false, vyges_dpl::improve_opt::Options::default());
    let (mut seed, mut max_disp) = (1u32, (0i32, 0i32));
    let mut padding = vyges_dpl::negotiate::Padding::default();
    let mut master_pads: Vec<(String, (i32, i32))> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dump-setup" => dump = true,
            "--trace-stages" => opts.trace_stages = true,
            "--report-one-site-gaps" => opts.report_gaps = true,
            "--random-seed" => {
                i += 1;
                seed = args.get(i).and_then(|v| v.parse().ok()).unwrap_or(1);
            }
            // `-max_displacement disp|{disp_x disp_y}`, as `X` or `X,Y`.
            "--max-displacement" => {
                i += 1;
                let v: Vec<i32> = args.get(i).map(|v| v.split(',').filter_map(|p| p.trim().parse().ok()).collect()).unwrap_or_default();
                max_disp = match v.as_slice() { [x] => (*x, *x), [x, y] => (*x, *y), _ => (0, 0) };
            }
            "--out-odb" => { i += 1; out_odb = args.get(i).cloned(); }
            // `set_placement_padding`: the reference's DPO reads the same in-memory padding as
            // the legalizer (`importDb` -> `Architecture::setPadding`, `setUsePadding(true)`).
            "--padding-global" | "--padding-master" | "--padding-inst" => {
                if let Err(e) = padding_flag(args, &mut i, &mut padding, &mut master_pads) {
                    diag!("vyges-dpl: improve-placement: {e}");
                    return ExitCode::from(2);
                }
            }
            "--inject-stage" => { i += 1; opts.inject_file = args.get(i).cloned(); }
            "--start-stage" => { i += 1; opts.start_stage = args.get(i).cloned(); }
            "--stop-stage" => { i += 1; opts.stop_stage = args.get(i).cloned(); }
            "--rng-skip" => {
                i += 1;
                opts.rng_skip = args.get(i).and_then(|v| v.parse().ok());
            }
            a if odb.is_none() => odb = Some(a.to_string()),
            a => {
                diag!("vyges-dpl: improve-placement: unexpected argument {a}\n\n{USAGE}");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }
    let Some(path) = odb else {
        diag!("vyges-dpl: improve-placement needs <design.odb>\n\n{USAGE}");
        return ExitCode::from(2);
    };
    let mut db = match Db::open(&path) {
        Ok(d) => d,
        Err(e) => { diag!("vyges-dpl: cannot open {path}: {e}"); return ExitCode::from(2); }
    };
    resolve_master_pads(&db, &mut padding, &master_pads);
    let (opening, go_on) = vyges_dpl::improve::opening(vyges_dpl::report::odb_hpwl(&db));
    for l in opening {
        log_line(l);
    }
    if !go_on {
        // ⚠️ Not "improved": the reference ran nothing, and the status says so.
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({
            "tool": "vyges-dpl", "command": "improve-placement", "status": "skipped",
            "reason": "hpwl is zero", "hpwl_before": 0, "hpwl_after": 0, "moved": 0,
        })).expect("valid JSON"));
        if let Some(o) = out_odb.as_deref() {
            if let Err(e) = db.write(o) {
                diag!("vyges-dpl: cannot write {o}: {e}");
                return ExitCode::from(2);
            }
        }
        return ExitCode::SUCCESS;
    }
    let mut setup = match vyges_dpl::improve::setup_with(&db, &padding, seed, max_disp) {
        Ok(s) => s,
        Err(e) => { diag!("vyges-dpl: {e}"); return ExitCode::from(1); }
    };
    if dump {
        for l in setup.log.lines() {
            log_line(l);
        }
        for l in setup.dump() {
            println!("{l}");
        }
        return ExitCode::SUCCESS;
    }
    let rep = vyges_dpl::improve_opt::improve(&mut setup, &opts);
    for l in setup.log.lines() {
        log_line(l);
    }
    let rep = match rep {
        Ok(r) => r,
        Err(e) => {
            println!("{}", serde_json::json!({ "tool": "vyges-dpl", "command": "improve-placement",
                                               "status": "not_implemented", "error": e }));
            return ExitCode::from(1);
        }
    };
    for l in &rep.stage_lines {
        println!("{l}");
    }
    // ⚠️ `set_inst_location` also stamps PLACED; only movable (already placed) cells are written.
    let moved = match vyges_dpl::improve_opt::write_back(&setup, &mut db) {
        Ok(m) => m,
        Err(e) => { diag!("vyges-dpl: {e}"); return ExitCode::from(2); }
    };
    if let Some(o) = out_odb.as_deref() {
        if let Err(e) = db.write(o) {
            diag!("vyges-dpl: cannot write {o}: {e}");
            return ExitCode::from(2);
        }
    }
    let status = if rep.not_done.is_empty() { "improved" } else { "partial" };
    println!("{}", serde_json::to_string_pretty(&serde_json::json!({
        "tool": "vyges-dpl", "command": "improve-placement", "status": status,
        "hpwl_before": rep.hpwl_before, "hpwl_after": rep.hpwl_after, "moved": moved,
        "not_done": rep.not_done, "checks": setup.checks,
    })).expect("valid JSON"));
    if rep.not_done.is_empty() { ExitCode::SUCCESS } else { ExitCode::from(1) }
}

fn legalize(args: &[String]) -> ExitCode {
    // ⚠️ `use_diamond_legalizer_` DEFAULTS TO FALSE upstream and
    // `isUseNegotiationLegalizer()` is `!use_diamond_legalizer_` — so NEGOTIATION is the default
    // path and the diamond one is opt-in (4 of 67 upstream cases pass `-use_diamond_legalizer`).
    let (mut odb, mut out_odb, mut dry, mut diamond) = (None, None, false, false);
    // ⛔ Defaults are upstream's, in `negotiate::Options` — not repeated here, so there is one
    // place to be wrong about them.
    let mut opts = vyges_dpl::negotiate::Options::default();
    let mut padding = vyges_dpl::negotiate::Padding::default();
    // `-masters` patterns, in call order, resolved once the database is open.
    let mut master_pads: Vec<(String, (i32, i32))> = Vec::new();
    // `-max_displacement disp|{disp_x disp_y}`: ONE value sets both axes, two set them
    // separately. Upstream accepts a Tcl list; the shell equivalent is `X` or `X,Y`.
    let num = |i: &mut usize, what: &str| -> Option<String> {
        *i += 1;
        match args.get(*i) {
            Some(v) => Some(v.clone()),
            None => { diag!("vyges-dpl: {what} needs a value"); None }
        }
    };
    let mut bad = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out-odb" => { i += 1; out_odb = args.get(i).cloned(); }
            "--dry-run" => dry = true,
            "--use-diamond-legalizer" => diamond = true,
            "--disable-window-extension" => opts.disable_window_extension = true,
            "--pdn-aware" => opts.pdn_aware = true,
            // set_placement_padding, which lives in opendp's memory and not in the database:
            // --padding-global L R, --padding-master M L R, --padding-inst I L R (sites).
            "--padding-global" | "--padding-master" | "--padding-inst" => {
                if let Err(e) = padding_flag(args, &mut i, &mut padding, &mut master_pads) {
                    diag!("vyges-dpl: {e}");
                    bad = true;
                }
            }
            "--max-displacement" => match num(&mut i, "--max-displacement") {
                None => bad = true,
                Some(v) => {
                    let (a, b) = v.split_once(',').unwrap_or((v.as_str(), v.as_str()));
                    match (a.trim().parse::<i32>(), b.trim().parse::<i32>()) {
                        (Ok(x), Ok(y)) if x >= 0 && y >= 0 => {
                            opts.max_displacement_x = x;
                            opts.max_displacement_y = y;
                        }
                        _ => {
                            diag!("vyges-dpl: --max-displacement wants SITES or SITES,ROWS \
                                       (non-negative), got `{v}`");
                            bad = true;
                        }
                    }
                }
            },
            o @ ("--site-search-window" | "--row-search-window") => {
                match num(&mut i, o).map(|v| (v.trim().parse::<i32>(), v)) {
                    Some((Ok(n), _)) if n >= 0 => {
                        if o == "--site-search-window" { opts.site_search_window = n }
                        else { opts.row_search_window = n }
                    }
                    Some((_, v)) => {
                        diag!("vyges-dpl: {o} wants a non-negative integer, got `{v}`");
                        bad = true;
                    }
                    None => bad = true,
                }
            }
            "--drc-penalty" => match num(&mut i, "--drc-penalty").map(|v| (v.trim().parse::<f64>(), v)) {
                Some((Ok(n), _)) if n >= 0.0 => opts.drc_penalty = n,
                Some((_, v)) => {
                    diag!("vyges-dpl: --drc-penalty wants a non-negative number, got `{v}`");
                    bad = true;
                }
                None => bad = true,
            },
            // ⚠️ Accepted and REFUSED rather than silently ignored. Upstream deprecated it
            // (DPL-3) because the value is derived from `hasOneSiteMaster`; a flag that cannot
            // change the answer must not look as though it did.
            "--disallow-one-site-gaps" => {
                diag!("vyges-dpl: --disallow-one-site-gaps is not accepted: the reference \
                           deprecated it and derives the setting from hasOneSiteMaster(), so \
                           the flag cannot change the result");
                bad = true;
            }
            // the report is always JSON; accepted because `vyges mcp` appends it (emits_json)
            "--json" => {}
            a if a.starts_with('-') => {
                diag!("vyges-dpl: unknown option `{a}`");
                return ExitCode::from(2);
            }
            a => odb = Some(a.to_string()),
        }
        i += 1;
    }
    if bad {
        return ExitCode::from(2);
    }
    let Some(path) = odb else {
        diag!("vyges-dpl: detailed-placement needs <design.odb>\n\n{USAGE}");
        return ExitCode::from(2);
    };
    let mut db = match Db::open(&path) {
        Ok(d) => d,
        Err(e) => { diag!("vyges-dpl: cannot open {path}: {e}"); return ExitCode::from(2); }
    };
    resolve_master_pads(&db, &mut padding, &master_pads);
    // ⚠️ The tunables belong to the NEGOTIATION legalizer — upstream's setters are on
    // `NegotiationLegalizer`, and `diamondDPL` reads only the displacement caps.
    let padded = padding.global != (0, 0) || !padding.masters.is_empty() || !padding.insts.is_empty();
    if diamond && padded {
        diag!("vyges-dpl: placement padding with the diamond legalizer is not modelled");
        return ExitCode::from(2);
    }
    let started = std::time::Instant::now();
    // `importDb` reads the network's instances once; DPL-37 is the first line `detailedPlacement`
    // prints, before the areas.
    let network = vyges_dpl::network::network_insts(&db);
    if vyges_dpl::report::has_fillers(&db, &network) {
        ref_line_out("WARNING", "DPL-0037", "Use remove_fillers before detailed placement.".into());
    }
    // `detailedPlacement`'s opening lines, before the legalizer runs.
    {
        let insts: Vec<vyges_dpl::report::Inst> = db.inst_names().iter().map(|n| {
            let m = db.inst_master(n);
            let b = db.inst_bbox(n).unwrap_or_default();
            vyges_dpl::report::Inst {
                master_type: db.master_get_type(&m).unwrap_or_default(),
                status: db.inst_get_placement_status(n),
                size: (db.master_get_width(&m) as i64, db.master_get_height(&m) as i64),
                bbox: match b[..] { [a, b, c, d] => (a as i64, b as i64, c as i64, d as i64), _ => (0, 0, 0, 0) },
            }
        }).collect();
        let core = (db.block_get_core_area_x_min() as i64, db.block_get_core_area_y_min() as i64, db.block_get_core_area_x_max() as i64, db.block_get_core_area_y_max() as i64);
        for (id, text) in vyges_dpl::report::header(core, &insts, db.dbu_per_micron() as i64, (opts.max_displacement_x, opts.max_displacement_y), diamond) {
            // `checkWindowSupply(false)` runs just before the negotiation's DPL-1102.
            if id == 1102 {
                match vyges_dpl::place::window_supply_warning(&db, (opts.max_displacement_x, opts.max_displacement_y)) {
                    Ok(lines) => for l in lines { ref_line_out(l.level, &format!("DPL-{:04}", l.code), l.text) },
                    Err(e) => { diag!("vyges-dpl: {e}"); return ExitCode::from(2); }
                }
            }
            ref_line_out("INFO", &format!("DPL-{id:04}"), text);
        }
    }
    let hpwl_before = vyges_dpl::report::odb_hpwl(&db);
    let res = match if diamond { vyges_dpl::place::legalize_with(&db, opts.pdn_aware) }
                    else { vyges_dpl::negotiate::legalize_padded(&db, opts, &padding) } {
        Ok(r) => r,
        Err(e) => { diag!("vyges-dpl: {e}"); return ExitCode::from(2); }
    };
    // The legalizer's own lines (DPL-1103 on), where `NegotiationLegalizer::legalize` prints them.
    for l in &res.log {
        if l.code == 0 { log_line(&l.text) } else { ref_line_out(l.level, &format!("DPL-{:04}", l.code), l.text.clone()) }
    }
    if res.stopped {
        return ExitCode::from(1);
    }
    let moved = res.placed.iter().filter(|p| p.moved).count();
    // `findDisplacementStats`: each cell's |x − x0| + |y − y0|, x0/y0 read from the database
    // between the orientation write and the location write (below).
    let mut disps = Vec::with_capacity(res.placed.len());
    // ⚠️ The in-memory database takes the placement even under --dry-run: the legalized HPWL is
    // measured on it. Only the FILE write is skipped.
    {
        for p in &res.placed {
            // ⛔ The negotiation legalizer's displacement is NOT the physical move. Its `legalize`
            // ends by setting every cell's database orientation to its row's — `setOrient`, which
            // keeps the ORIGIN, so a flipped cell's box shifts by its height — and only THEN does
            // `findDisplacementStats` read the "initial" location. Upstream `simple02`: a cell
            // moved 0.01 um and flipped N → FS reports 1.4 um, one Nangate45 row. The diamond
            // legalizer sets no orientation first and measures the real move.
            if diamond {
                let (x0, y0) = db.inst_location(&p.name);
                disps.push((p.x as i64 - x0 as i64).abs() + (p.y as i64 - y0 as i64).abs());
            }
            // ⛔ **ORIENTATION FIRST, THEN LOCATION**, and the order is not a preference.
            // `dbInst::setOrient` re-derives the origin so the cell's bbox stays put, so setting
            // it AFTER a move undoes the move. Measured: the planner chose y=2800 and the written
            // database read back y=0, while a location-only write round-tripped exactly.
            //
            // 🔑 Upstream's `updateDbInstLocations` does orient, then location, and guards each
            // with an "only if it differs" test — the comment there says it is to avoid
            // triggering callbacks. This engine copies the ORDER for correctness and the GUARD
            // because it is free.
            //
            // ⚠️ The `tap` engine hit this exact bug: its applier was right about where cells go
            // and wrong about the order it wrote them in.
            if let Some(orient) = &p.orient {
                if db.inst_get_orient(&p.name) != *orient {
                    let _ = db.set_inst_orient(&p.name, orient);
                }
            }
            if !diamond {
                let (x0, y0) = db.inst_location(&p.name);
                disps.push((p.x as i64 - x0 as i64).abs() + (p.y as i64 - y0 as i64).abs());
            }
            if db.inst_location(&p.name) != (p.x, p.y) {
                if let Err(e) = db.set_inst_location(&p.name, p.x, p.y) {
                    diag!("vyges-dpl: cannot move {}: {e}", p.name);
                    return ExitCode::from(2);
                }
            }
            let _ = db.inst_set_placement_status(&p.name, "PLACED");
        }
        // A swept macro the write-back discards still counts: its node holds the negotiated spot.
        for (name, x, y) in &res.discarded {
            let (x0, y0) = db.inst_location(name);
            disps.push((*x as i64 - x0 as i64).abs() + (*y as i64 - y0 as i64).abs());
        }
        if let Some(o) = out_odb.as_deref().filter(|_| !dry) {
            if let Err(e) = db.write(o) {
                diag!("vyges-dpl: cannot write {o}: {e}");
                return ExitCode::from(2);
            }
        }
    }
    let disp = vyges_dpl::report::displacement(disps, network.len());
    ref_line_out("INFO", "DPL-0500", format!("Runtime: {:.2}s", started.elapsed().as_secs_f64()));
    let hpwl_after = vyges_dpl::report::odb_hpwl(&db);
    // The metrics line (ours, not the reference's): the analysis below as numbers.
    let dbu = db.dbu_per_micron() as f64;
    vyges_events::metric::metric("vyges-dpl", "detail_place", &[
        ("cells", res.placed.len() as f64), ("moved", moved as f64),
        ("failed", res.failures.len() as f64), ("displacement_total_um", disp.sum as f64 / dbu),
        ("displacement_max_um", disp.max as f64 / dbu), ("hpwl_before_um", hpwl_before as f64 / dbu), ("hpwl_um", hpwl_after as f64 / dbu),
    ]);
    // `report_legalization_stats`, which the Tcl command runs after the placement.
    for l in vyges_dpl::report::legalization_stats(diamond, res.total_moves, disp, hpwl_before,
                                                   hpwl_after, db.dbu_per_micron() as i64) {
        log_line(&l);
    }
    // ⛔ Upstream errors DPL-36 when any cell could not be seated. A legalizer that reports
    // success having left cells illegal is worse than one that fails.
    let status = if !res.failures.is_empty() { "failed" }
                 else if res.placed.is_empty() { "vacuous" } else { "legalized" };
    println!("{}", serde_json::to_string_pretty(&serde_json::json!({
        "tool": "vyges-dpl", "command": "detailed-placement", "status": status,
        // 🔑 Which legalizer ran is part of the result — the two produce different placements
        // and a report that does not say which one it was cannot be compared to anything.
        "legalizer": if diamond { "diamond" } else { "negotiation" },
        "cells": res.placed.len(), "moved": moved,
        "failures": res.failures, "not_done": res.not_done,
        // ⛔ **What the MODEL FILTER dropped, named and counted.** An instance excluded here has
        // no cell, no blockade and no capacity, so every number above is computed as though the
        // design did not contain it. Measured on `gcd`: 255 tap cells silently left the model
        // because their master type arrives spelled `CORE WELLTAP`, not `CORE_WELLTAP`.
        "filtered_out": res.filtered_out,
        // ⚠️ The DECISION, not just the count. A placer whose output cannot be inspected cannot
        // be debugged — the first bug here was invisible in a summary that said "1 moved".
        "placed": res.placed,
    })).expect("valid JSON"));
    summary!("detailed-placement: {} cell(s), {moved} moved, {} failed, status {status}",
              res.placed.len(), res.failures.len());
    if !res.filtered_out.is_empty() {
        let n: usize = res.filtered_out.values().sum();
        summary!("detailed-placement: {n} instance(s) outside the model: {:?}", res.filtered_out);
    }
    match status { "legalized" => ExitCode::SUCCESS, "vacuous" => ExitCode::from(3),
                   _ => ExitCode::from(1) }
}

/// One `set_placement_padding` call as a flag: `--padding-global L R`, `--padding-master M L R`,
/// `--padding-inst I L R` (sites). `i` is at the flag and is left on its last value. Masters are
/// kept as patterns, in call order, for `resolve_master_pads` once the database is open.
/// ⛔ Padding lives in opendp's MEMORY (`Opendp::padding_`), not in the database, so every command
/// that reads it in the reference takes these flags: the legalizer, `check_placement`, and
/// `improve_placement` (`importDb` hands the same object to the architecture).
fn padding_flag(args: &[String], i: &mut usize, padding: &mut vyges_dpl::negotiate::Padding,
                master_pads: &mut Vec<(String, (i32, i32))>) -> Result<(), String> {
    let flag = args[*i].clone();
    let key = if flag == "--padding-global" { None } else { *i += 1; args.get(*i).cloned() };
    let side = |k: usize| args.get(k).and_then(|v| v.parse::<i32>().ok());
    let r = match (side(*i + 1), side(*i + 2), key) {
        (Some(l), Some(r), None) => { padding.global = (l, r); Ok(()) }
        (Some(l), Some(r), Some(k)) if flag == "--padding-master" => { master_pads.push((k, (l, r))); Ok(()) }
        (Some(l), Some(r), Some(k)) => { padding.insts.insert(k, (l, r)); Ok(()) }
        _ => Err(format!("{flag} needs [NAME] LEFT RIGHT (sites)")),
    };
    *i += 2;
    r
}

/// `set_placement_padding -masters`: each pattern is a Tcl glob over every library's masters
/// (`get_masters_arg`), applied in CALL order — a later call for the same master replaces an
/// earlier one, as upstream's per-master map does.
fn resolve_master_pads(db: &Db, padding: &mut vyges_dpl::negotiate::Padding, pads: &[(String, (i32, i32))]) {
    let all: Vec<String> = (0..db.num_masters().unwrap_or(0)).map(|i| db.nth_master_name(i).unwrap_or_default()).collect();
    for (pattern, lr) in pads {
        for m in all.iter().filter(|m| vyges_dpl::fillers::tcl_string_match(pattern, m)) {
            padding.masters.insert(m.clone(), *lr);
        }
    }
}

fn check(args: &[String]) -> ExitCode {
    let mut odb = None;
    let mut out = None;
    // `set_placement_padding`, as `detailed-placement` takes it (sites).
    let mut padding = vyges_dpl::negotiate::Padding::default();
    // `-masters` patterns, in call order, resolved once the database is open.
    let mut master_pads: Vec<(String, (i32, i32))> = Vec::new();
    let mut pdn_aware = false;
    let (mut only_fixed, mut only_placeable) = (false, false);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => {}
            "--pdn-aware" => pdn_aware = true,
            "--fixed" => only_fixed = true,
            "--placeable" => only_placeable = true,
            "-o" => {
                i += 1;
                out = args.get(i).cloned();
            }
            "--padding-global" | "--padding-master" | "--padding-inst" => {
                if let Err(e) = padding_flag(args, &mut i, &mut padding, &mut master_pads) {
                    diag!("vyges-dpl: {e}");
                    return ExitCode::from(2);
                }
            }
            a if a.starts_with('-') => {
                diag!("vyges-dpl: unknown option `{a}`");
                return ExitCode::from(2);
            }
            a => odb = Some(a.to_string()),
        }
        i += 1;
    }
    let Some(path) = odb else {
        diag!("vyges-dpl: check-placement needs <design.odb>\n\n{USAGE}");
        return ExitCode::from(2);
    };
    let db = match Db::open(&path) {
        Ok(d) => d,
        Err(e) => {
            diag!("vyges-dpl: cannot open {path}: {e}");
            return ExitCode::from(2);
        }
    };
    resolve_master_pads(&db, &mut padding, &master_pads);
    let scope = vyges_dpl::check::Scope::from_flags(only_fixed, only_placeable);
    let report = vyges_dpl::check::check_placement_scoped(&db, !db.has_one_site_master(), &padding, pdn_aware, scope);
    for (code, text) in &report.warnings {
        ref_line!("WARNING", &format!("DPL-{code:04}"), "{text}");
    }
    // ⛔ `vacuous` is reserved across this suite: a run that examined no cell must not report
    // clean. A design with no instances is not a legal placement, it is an absent one.
    let status = if report.cells_checked == 0 {
        "vacuous"
    } else if report.is_clean() {
        "clean"
    } else {
        "violations"
    };
    let json = serde_json::json!({
        "tool": "vyges-dpl",
        "command": "check-placement",
        "status": status,
        // `-fixed` alone is the floorplan check (upstream DPL-0041 instead of DPL-0033).
        "scope": if scope.fixed_only() { "fixed" } else if !scope.fixed { "placeable" } else { "all" },
        "cells_checked": report.cells_checked,
        "violations": report.failures.len(),
        "not_checked": report.not_checked,
        // ⛔ **Emitted, because a field the command drops might as well not exist.** These are the
        // families that DID run but could not see everything — the reader who treats "checked" as
        // "checked completely" is exactly who this is for.
        "limitations": report.limitations,
        "failures": report.failures,
    });
    let text = serde_json::to_string_pretty(&json).expect("the report is valid JSON");
    match out {
        Some(p) => {
            if let Err(e) = std::fs::write(&p, format!("{text}\n")) {
                diag!("vyges-dpl: cannot write {p}: {e}");
                return ExitCode::from(2);
            }
        }
        None => println!("{text}"),
    }
    vyges_events::metric::metric("vyges-dpl", "check_placement", &[("cells", report.cells_checked as f64), ("violations", report.failures.len() as f64)]);
    summary!("check-placement: {} cell(s), {} violation(s), status {status}",
              report.cells_checked, report.failures.len());
    // Upstream errors (DPL-33) when any family has failures; the exit code is the verdict.
    match status {
        "clean" => ExitCode::SUCCESS,
        "vacuous" => ExitCode::from(3),
        _ => ExitCode::from(1),
    }
}

#[cfg(test)]
mod descriptor_tests {
    //! ⛔ **A descriptor that outlives the truth is this suite's recurring defect.** `pad` called
    //! five shipped commands "not implemented"; `tap` said "NOTHING IS PLACED" after scoring 9 of
    //! 9. Both were caught by a person reading, which is not a gate. This is the gate.
    use super::{DESCRIBE, USAGE};

    fn json() -> serde_json::Value {
        serde_json::from_str(DESCRIBE).expect("--describe must be valid JSON")
    }

    #[test]
    fn the_descriptor_parses_and_carries_the_contract_fields() {
        let d = json();
        for k in ["schema", "openroad_pin", "name", "summary", "maturity",
                  "provenance_limitations", "invocation", "consumes", "artifacts", "assertion"] {
            assert!(d.get(k).is_some(), "descriptor is missing `{k}`");
        }
        assert_eq!(d["name"], "dpl");
    }

    /// ⛔ **This test is the one `dpl` did not have**, and the 2026-09-03 re-pin is what it cost:
    /// rebuilt against `7d490b8`, the binary went on reporting `945a9f4` because the field was a
    /// hand-typed literal. ⟹ **A self-reported pin that cannot disagree with the build reports
    /// nothing**, and `--pins` compares exactly this field against the oracle a harness is about
    /// to launch.
    ///
    /// ⚠️ It guards the FIELD, not the prose. A correlation claim names the commit it was
    /// MEASURED at and must stay a literal — `945a9f4` in a limitation is correct and must not
    /// become the token, or the claim silently re-asserts itself at every future pin.
    #[test]
    fn the_descriptor_reports_the_pin_this_binary_was_built_against() {
        let d = super::describe();
        assert!(
            !d.contains(super::PIN_TOKEN),
            "the pin placeholder survived into the output -- the substitution did not run"
        );
        let v: serde_json::Value =
            serde_json::from_str(&d).expect("the descriptor is still valid JSON once filled in");
        assert_eq!(
            v["openroad_pin"], super::CRATE_PIN,
            "the descriptor must report the pin this binary was actually built against"
        );
        assert_eq!(super::CRATE_PIN.len(), 40, "a full commit SHA, not an abbreviation");
    }

    /// The `openroad_pin` FIELD specifically must never be a literal — that is the regression.
    #[test]
    fn the_openroad_pin_field_is_the_token_not_a_literal() {
        let raw: serde_json::Value = serde_json::from_str(DESCRIBE)
            .expect("the raw descriptor is valid JSON before substitution");
        assert_eq!(
            raw["openroad_pin"], super::PIN_TOKEN,
            "openroad_pin must be {} in the source so it tracks the build",
            super::PIN_TOKEN
        );
    }

    #[test]
    fn maturity_is_one_of_the_three_legal_rungs() {
        // ⛔ **The ladder is a closed enum**, and this test exists because the previous one
        // asserted `partial` — a word that is not on it. `Maturity::parse` returns `None` for an
        // unknown value and the consumer then treats the engine as `discovered`, where a verdict
        // is suppressed to `unknown` however well-formed the assertion is. ⟹ **An invalid
        // maturity is not a modest claim, it is a discarded result.**
        let m = json()["maturity"].as_str().unwrap_or_default().to_string();
        assert!(["discovered", "structured", "workflow-validated"].contains(&m.as_str()),
                "`{m}` is not a legal maturity; an unrecognised one degrades to `discovered` \
                 and suppresses the verdict");
        // 🔑 And the rung must not overstate the EVIDENCE. `workflow-validated` requires a pinned
        // design in-repo that the suite runs end to end and asserts against; this engine's
        // correlation harness lives elsewhere, so claiming it here would be false.
        assert_ne!(m, "workflow-validated",
                   "no in-repo end-to-end fixture asserts against a pinned golden");
        // ⚠️ What is UNBUILT belongs in the limitations, not in the rung — and it must be there.
        let unbuilt = vyges_dpl::check::NOT_CHECKED.len() + vyges_dpl::negotiate::NOT_DONE.len();
        if unbuilt > 0 {
            assert!(!json()["provenance_limitations"].as_array().unwrap().is_empty(),
                    "{unbuilt} families are unbuilt and the descriptor states no limitation");
        }
    }

    #[test]
    fn the_absence_is_declared_not_merely_absent() {
        let text = json()["provenance_limitations"].to_string();
        for family in vyges_dpl::check::NOT_CHECKED {
            assert!(text.contains(family),
                    "`{family}` is not evaluated and the descriptor does not say so");
        }
    }

    #[test]
    fn the_descriptor_does_not_understate_what_the_engine_does() {
        // ⛔ **This engine's descriptor rotted in the UNDERSTATING direction**, which the suite
        // had only ever seen the other way round. It said *"`detailed_placement` (legalization)
        // is NOT implemented ... never makes one legal"* for as long as legalization was
        // matching the reference on every comparable case — and the test that was supposed to
        // guard the descriptor ASSERTED that sentence, so it aged with it.
        //
        // 🔑 ⟹ **A guard written as "the descriptor must say we cannot do X" becomes a guard
        // that we never do X.** Pin what IS true and let the negative claims fall out.
        let text = json()["provenance_limitations"].to_string();
        assert!(text.contains("LEGALIZATION is implemented"),
                "legalization is implemented and the descriptor must say so");
        for stale in ["is NOT implemented", "never makes one legal"] {
            assert!(!text.contains(stale), "the descriptor still carries the stale claim `{stale}`");
        }
        // ⚠️ And the number must not be quotable without its caveat: 28 of 28 is a claim about
        // what the corpus asks, and 35 of its 63 cases are not scored at all.
        assert!(text.contains("28 of 28"), "the correlation result belongs in the contract");
        assert!(text.contains("35 of the reference's 63"),
                "the corpus caveat must travel with the number it qualifies");
    }

    #[test]
    fn every_command_the_help_advertises_is_dispatched() {
        // ⚠️ `--describe` was advertised in USAGE before it existed. That is the same class of
        // stale claim, one direction over.
        for cmd in ["check-placement", "detailed-placement", "--describe", "--help", "--version"] {
            assert!(USAGE.contains(cmd), "`{cmd}` is dispatched but not in --help");
        }
    }

    #[test]
    fn every_option_the_parser_accepts_is_documented() {
        // ⛔ An option that works and is undocumented is as bad as one that is documented and
        // does not: the generated CLI reference page IS `--help`, verbatim.
        for flag in ["--out-odb", "--dry-run", "--use-diamond-legalizer", "--max-displacement",
                     "--site-search-window", "--row-search-window", "--drc-penalty",
                     "--disable-window-extension", "-o", "--json"] {
            assert!(USAGE.contains(flag), "`{flag}` is accepted but not in --help");
        }
        // 🔑 And the two upstream options deliberately NOT offered must say why they are absent,
        // or the next reader will file their absence as an oversight.
        assert!(USAGE.contains("disallow_one_site_gaps") && USAGE.contains("incremental"),
                "an option refused on purpose must be documented as refused");
    }

    /// `set_placement_padding -left L -right R` is stored as `(L, R)` (`Padding::setPadding`), per
    /// instance, per master pattern (in call order) or global; each flag consumes exactly its own
    /// values so the next flag parses. `improve-placement` takes the same flags: the reference's
    /// DPO reads the legalizer's in-memory padding (`importDb` -> `Architecture::setPadding`).
    #[test]
    fn padding_flags_store_left_then_right_and_consume_only_their_values() {
        let args: Vec<String> = ["--padding-global", "2", "0", "--padding-master", "INV*", "1", "3",
                                 "--padding-inst", "u1", "0", "4", "--padding-global", "x", "1"]
            .iter().map(|s| s.to_string()).collect();
        let (mut pad, mut masters) = (vyges_dpl::negotiate::Padding::default(), Vec::new());
        let mut i = 0;
        assert!(super::padding_flag(&args, &mut i, &mut pad, &mut masters).is_ok());
        assert_eq!((pad.global, i), ((2, 0), 2), "global is (left, right); cursor on its last value");
        i += 1;
        assert!(super::padding_flag(&args, &mut i, &mut pad, &mut masters).is_ok());
        assert_eq!((masters.clone(), i), (vec![("INV*".to_string(), (1, 3))], 6));
        i += 1;
        assert!(super::padding_flag(&args, &mut i, &mut pad, &mut masters).is_ok());
        assert_eq!((pad.insts.get("u1").copied(), i), (Some((0, 4)), 10));
        i += 1;
        assert!(super::padding_flag(&args, &mut i, &mut pad, &mut masters).is_err(), "a non-number is refused");
        assert_eq!(pad.global, (2, 0), "a refused flag changes nothing");
        assert!(USAGE.lines().any(|l| l.contains("improve-placement") && l.contains("--padding-*")),
                "improve-placement documents the padding flags");
    }

    #[test]
    fn the_assertion_reads_the_status_field_the_tool_emits() {
        let d = json();
        assert_eq!(d["assertion"]["field"], "status");
        assert_eq!(d["assertion"]["pass_when"]["eq"], "clean");
    }
}

#[cfg(test)]
mod descriptor_args_tests {
    use super::DESCRIBE;
    /// Every advertised input reaches the command line, and every command-line token is
    /// advertised -- for the main operation and each `tools[]` entry. `vyges mcp` builds the
    /// argv from these and refuses an argument the template would drop; 0.1.51 shipped inputs
    /// that never arrived (ifp's die area, ppl's layers, fin's rules).
    #[test]
    fn every_advertised_input_reaches_the_command_line() {
        use std::collections::BTreeSet;
        let d: serde_json::Value = serde_json::from_str(DESCRIBE).expect("descriptor is valid JSON");
        let mut ops = vec![d.clone()];
        ops.extend(d["tools"].as_array().cloned().unwrap_or_default());
        for op in &ops {
            let inv = &op["invocation"];
            let mut used: BTreeSet<String> = inv["args_template"]
                .as_array()
                .expect("an args_template")
                .iter()
                .filter_map(|t| t.as_str())
                .filter(|t| t.starts_with('{') && t.ends_with('}'))
                .map(|t| t[1..t.len() - 1].to_string())
                .collect();
            if let Some(o) = inv.get("optional") {
                let o = o.as_array().expect("invocation.optional is an array of {arg, flag}");
                used.extend(o.iter().map(|x| x["arg"].as_str().expect("an arg").to_string()));
            }
            let props: BTreeSet<String> = op["inputs"]["properties"]
                .as_object()
                .expect("inputs.properties")
                .keys()
                .cloned()
                .collect();
            assert_eq!(used, props, "{}: command line vs advertised inputs", op["name"]);
        }
    }
}
