//! `shouldDefer` parity pin for the `defer_loading` lane of the r115 wave.
//!
//! ## What this file pins, and why a source scan is the right instrument here
//!
//! Legacy is the behavioural spec. It marks a fixed set of tools
//! `shouldDefer: true` in `src/tools/*/Tool.ts*` (27 files match
//! `shouldDefer: true`; one of them, `ToolSearchTool/prompt.ts`, is the
//! doc comment describing the predicate and carries no tool). Every other
//! tool declares no `shouldDefer` field at all, which defaults to false.
//! `isDeferredTool` (`src/tools/ToolSearchTool/prompt.ts:107`) reads that
//! flag to decide the deferred pool.
//!
//! The Rust tree carries the same bit as `ToolDefinition::defer_loading`.
//! `ToolDefinition::new` (`rust/tools/mod.rs`) defaults it to `false`, so a
//! definition factory that forgets to set it silently leaves a legacy-deferred
//! tool advertised eagerly — the exact defect the r113 `team.rs` wave fixed for
//! `TeamCreate`/`TeamDelete`/`SendMessage`. This fixture enumerates, for every
//! legacy-deferred tool with a Rust definition factory, that the factory's
//! own production region sets the bit; and it enumerates the non-deferred
//! factories named in [`NON_DEFERRED_FACTORIES`] to catch the reverse drift.
//!
//! A spawned-binary wire probe cannot see this bit: it travels as the
//! deferred-pool membership, not as a field on the advertised `tools[]`
//! element (legacy's `toolToAPISchema` drops the flag the same way — the
//! `ToolSearch` gate, not the schema, is its only wire consequence, and that
//! gate needs the full mode/proxy cascade this fixture cannot host). The
//! in-source mechanism is precedent: `tests/collapse_wiring_fixture.rs` and
//! `tests/agent_summary_wiring_fixture.rs` both read the `rust/` tree off
//! disk for wiring facts a spawn cannot reach. The difference here is that
//! the reading is *scoped*: each assertion slices exactly ONE definition
//! factory's brace-balanced body, so a helper elsewhere in the file cannot
//! answer for it.
//!
//! ## The braces rule, so the check survives the mutation it is for
//!
//! [`production_region`] slices one function body and drops comment lines.
//! The whole-file alternative is satisfied by the very helper a mutation
//! deletes (`definition.defer_loading = true;` still appears elsewhere in
//! `config_tool.rs`), so it would stay green after the only call that
//! matters is removed. The fixture has its own mutation property: every
//! assertion below names an anchor whose removal fails loudly.
//!
//! ## Coverage map (measured, `grep shouldDefer` + `grep defer_loading` over
//! the tree at this lane's base; legacy names come from each tool module's
//! `*_TOOL_NAME` constant, since `buildTool({ name: X_TOOL_NAME, … })` never
//! spells the string at the `shouldDefer` site)
//!
//! | Legacy deferred set member | Rust factory | Status at base |
//! |---|---|---|
//! | `AskUserQuestion` (`AskUserQuestionTool.tsx:113`) | `ask_user::definition` | MISSING |
//! | `Config` (`ConfigTool.ts:86`) | `config_tool::definition` | present |
//! | `EnterPlanMode` / `ExitPlanMode` (`EnterPlanModeTool.ts:55`, `ExitPlanModeV2Tool.ts:166`) | `plan_mode::enter_definition` / `exit_definition` | MISSING ×2 |
//! | `EnterWorktree` / `ExitWorktree` (`EnterWorktreeTool.ts:71`, `ExitWorktreeTool.ts:167`) | `worktree_session::definitions` | MISSING ×2 |
//! | `ListMcpResources` / `ReadMcpResource` (`ListMcpResourcesTool.ts:50`, `ReadMcpResourceTool.ts:59`) | `mcp::family_tool_definitions` (push sites) | MISSING ×2 — tracked deferral, see below |
//! | `NotebookEdit` (`NotebookEditTool.ts:94`) | `notebook::definition` | MISSING |
//! | `RemoteTrigger` (`RemoteTriggerTool.ts:50`) | `remote_trigger::definition` | present |
//! | `CronCreate` / `CronDelete` / `CronList` (`CronCreateTool.ts:60`, `CronDeleteTool.ts:39`, `CronListTool.ts:41`) | `cron::create/delete/list_definition` | present ×3 |
//! | `SendMessage` / `TeamCreate` / `TeamDelete` (`SendMessageTool.ts:533`, `TeamCreateTool.ts:78`, `TeamDeleteTool.ts:36`) | `team::definitions` | present ×3 |
//! | `TaskCreate` / `TaskGet` / `TaskList` / `TaskUpdate` (`TaskCreateTool.ts:67`, `TaskGetTool.ts:57`, `TaskListTool.ts:52`, `TaskUpdateTool.ts:107`) | `task_store::definitions` | present ×4 |
//! | `TaskOutput` / `TaskStop` (`TaskOutputTool.tsx:148`, `TaskStopTool.ts:53`) | `background_tasks::definitions` | MISSING ×2 |
//! | `TodoWrite` (`TodoWriteTool.ts:51`) | `todo::definition` | MISSING |
//! | `WebFetch` (`WebFetchTool.ts:71`) | `web_fetch::definition` | MISSING |
//! | `WebSearch` (`WebSearchTool.ts:69`) | `web_search::definition` | MISSING |
//! | `LSP` (`LSPTool.ts:136`) | `lsp_tool::definition` via `SHOULD_DEFER` const | present (indirect — see [`lsp_defers_via_its_should_defer_const`]) |
//!
//! The 12 MISSING rows group into 8 factories over 7 files. Five of those
//! files (`todo.rs`, `web_fetch.rs`, `web_search.rs`, `plan_mode.rs`,
//! `notebook.rs`, `ask_user.rs`, `worktree_session.rs`,
//! `background_tasks.rs`) are **outside this lane's exclusive write set**
//! (`config_tool.rs`, `cron.rs`, `task_store.rs`, `remote_trigger.rs`,
//! `tests/defer_fixture.rs`). The `ListMcpResources`/`ReadMcpResource` pair
//! lives in `rust/mcp/legacy.rs`, likewise excluded (the verify-plan lane owns it).
//! All 12 are therefore recorded as tracked deferrals in
//! [`deferred_set_audit`] — each row cites its legacy evidence and names the
//! owning file, so the delta is auditable rather than silent. None of them is
//! marked present here; a future lane fixing one deletes its row.
//!
//! ## Completeness of the premise itself
//!
//! "Legacy marks exactly these 26" is this fixture's input, not its output —
//! the fixture does not re-derive it. It is preventable from rotting in one
//! direction only: [`no_new_legacy_should_defer_declaration`] re-greps
//! `src/tools/**` for `shouldDefer` misses and fails on any legacy file the
//! audit table does not cite. It cannot fail on legacy *removing* a
//! declaration (that would need the full legacy tree under cargo, which this
//! fixture does not host); that direction is the one round of manual audit
//! this header records, at base `10645f9`.
//!
//! ## Anti-vacuity
//!
//! Every anchor-missing case panics with the anchor name, and
//! [`every_cited_anchor_resolves_in_the_tree`] asserts each file/anchor row
//! resolves before the deferred assertions run, so an empty match set can
//! never pass. The non-deferred check ([`non_deferred_factories_stay_eager`])
//! fails on the symmetric drift (a factory gaining the bit legacy never
//! granted). The MCP-pair row is asserted present-as-absent: `family_tool_definitions`
//! must NOT carry the bit through its push sites today; if the owner lane
//! lands it, that row's deletion is the merge signal.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// One factory under audit: the file that owns it, the anchor that locates
/// its body, and the legacy citation that is its `shouldDefer` evidence.
struct Factory {
    file: &'static str,
    anchor: &'static str,
    tool: &'static str,
    legacy: &'static str,
}

/// The deferred factories this lane's four write-set files actually own.
/// `config_tool`, `cron`, `task_store`, `remote_trigger` — the whole of the
/// lane's audit surface.
const OWNED_DEFERRED: &[Factory] = &[
    Factory {
        file: "rust/tools/config_tool.rs",
        anchor: "pub fn definition() -> ToolDefinition",
        tool: "Config",
        legacy: "src/tools/ConfigTool/ConfigTool.ts:86",
    },
    Factory {
        file: "rust/tools/cron.rs",
        anchor: "pub fn create_definition() -> ToolDefinition",
        tool: "CronCreate",
        legacy: "src/tools/ScheduleCronTool/CronCreateTool.ts:60",
    },
    Factory {
        file: "rust/tools/cron.rs",
        anchor: "pub fn delete_definition() -> ToolDefinition",
        tool: "CronDelete",
        legacy: "src/tools/ScheduleCronTool/CronDeleteTool.ts:39",
    },
    Factory {
        file: "rust/tools/cron.rs",
        anchor: "pub fn list_definition() -> ToolDefinition",
        tool: "CronList",
        legacy: "src/tools/ScheduleCronTool/CronListTool.ts:41",
    },
    Factory {
        file: "rust/tools/remote_trigger.rs",
        anchor: "pub fn definition() -> ToolDefinition",
        tool: "RemoteTrigger",
        legacy: "src/tools/RemoteTriggerTool/RemoteTriggerTool.ts:50",
    },
    Factory {
        file: "rust/tools/task_store.rs",
        anchor: "pub fn definitions(swarms_enabled: bool) -> Vec<super::ToolDefinition>",
        tool: "TaskCreate, TaskGet, TaskList, TaskUpdate",
        legacy: "src/tools/TaskCreateTool/TaskCreateTool.ts:67 et al.",
    },
];

/// Deferred factories the audit found missing the bit, grouped by owning
/// file. Each row is a tracked deferral: the file is outside this lane's
/// write set, so the row records the exact legacy evidence and the file that
/// must gain `defer_loading = true` — it is deleted by the lane that fixes
/// it, not passed over in silence.
const TRACKED_MISSING: &[(&str, &str, &str)] = &[
    // (tool, owning file, legacy citation)
    (
        "TodoWrite",
        "rust/tools/todo.rs",
        "src/tools/TodoWriteTool/TodoWriteTool.ts:51",
    ),
    (
        "WebFetch",
        "rust/tools/web_fetch.rs",
        "src/tools/WebFetchTool/WebFetchTool.ts:71",
    ),
    (
        "WebSearch",
        "rust/tools/web_search.rs",
        "src/tools/WebSearchTool/WebSearchTool.ts:69",
    ),
    (
        "EnterPlanMode",
        "rust/tools/plan_mode.rs",
        "src/tools/EnterPlanModeTool/EnterPlanModeTool.ts:55",
    ),
    (
        "ExitPlanMode",
        "rust/tools/plan_mode.rs",
        "src/tools/ExitPlanModeTool/ExitPlanModeV2Tool.ts:166",
    ),
    (
        "AskUserQuestion",
        "rust/tools/ask_user.rs",
        "src/tools/AskUserQuestionTool/AskUserQuestionTool.tsx:113",
    ),
    (
        "NotebookEdit",
        "rust/tools/notebook.rs",
        "src/tools/NotebookEditTool/NotebookEditTool.ts:94",
    ),
    (
        "EnterWorktree",
        "rust/tools/worktree_session.rs",
        "src/tools/EnterWorktreeTool/EnterWorktreeTool.ts:71",
    ),
    (
        "ExitWorktree",
        "rust/tools/worktree_session.rs",
        "src/tools/ExitWorktreeTool/ExitWorktreeTool.ts:167",
    ),
    (
        "TaskOutput",
        "rust/tools/background_tasks.rs",
        "src/tools/TaskOutputTool/TaskOutputTool.tsx:148",
    ),
    (
        "TaskStop",
        "rust/tools/background_tasks.rs",
        "src/tools/TaskStopTool/TaskStopTool.ts:53",
    ),
    (
        "ListMcpResources",
        "rust/mcp/legacy.rs",
        "src/tools/ListMcpResourcesTool/ListMcpResourcesTool.ts:50",
    ),
    (
        "ReadMcpResource",
        "rust/mcp/legacy.rs",
        "src/tools/ReadMcpResourceTool/ReadMcpResourceTool.ts:59",
    ),
];

/// Factories legacy does NOT defer. These read `defer_loading: false` out of
/// the `ToolDefinition::new` default; the pin is that no one "helpfully"
/// sets the bit on them, which would hide the tool behind ToolSearch and
/// change the advertised set.
///
/// `ToolSearch` itself is legacy-non-deferred (the `prompt.ts` "shouldDefer"
/// line is the predicate's doc comment, not a declaration), and `Skill` /
/// `StructuredOutput` likewise declare no `shouldDefer` field.
const NON_DEFERRED_FACTORIES: &[Factory] = &[
    Factory {
        file: "rust/tools/skill.rs",
        anchor: "pub(crate) fn definition() -> super::ToolDefinition",
        tool: "Skill",
        legacy: "no shouldDefer field (src/tools/SkillTool/SkillTool.ts)",
    },
    Factory {
        file: "rust/tools/tool_search.rs",
        anchor: "pub fn definition(delta_announce: bool) -> crate::tools::ToolDefinition",
        tool: "ToolSearch",
        legacy: "no shouldDefer field; prompt.ts:57 is doc prose",
    },
    Factory {
        file: "rust/tools/synthetic_output.rs",
        anchor: "pub fn definition(&self) -> crate::tools::ToolDefinition",
        tool: "StructuredOutput",
        legacy: "no shouldDefer field (src/tools/SyntheticOutputTool/SyntheticOutputTool.ts)",
    },
];

/// Repo root: `CARGO_MANIFEST_DIR` is the checkout root (`Cargo.toml` lives
/// there, beside `rust/` and `src/`), so it is the root itself.
fn crate_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn read_repo_file(relative: &str) -> String {
    let path = crate_root().join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// One function's text: from `anchor` through its balanced-brace body, with
/// whole-line comments dropped so a citation comment cannot answer for code.
///
/// The brace slice is the load-bearing property: a whole-file `contains`
/// passes on a helper deleted from the factory, which is the exact mutation
/// this fixture exists to catch.
fn production_region(src: &str, anchor: &str, file: &str) -> String {
    let from = src.find(anchor).unwrap_or_else(|| {
        panic!(
            "`{anchor}` is gone from {file} — if the factory was renamed or moved, \
             this fixture's anchor is stale and the defer wiring needs re-establishing, \
             not this string updating"
        )
    });
    let open = src[from..]
        .find('{')
        .unwrap_or_else(|| panic!("`{anchor}` has no body to read in {file}"));
    let mut depth = 0usize;
    let mut end = from + open;
    for (offset, character) in src[from + open..].char_indices() {
        match character {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    end = from + open + offset + 1;
                    break;
                }
            }
            _ => {}
        }
    }
    src[from..end]
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Total, self-checking: each factory's file must exist and carry its
/// anchor, so an empty match set can never read as a pass.
#[test]
fn every_cited_anchor_resolves_in_the_tree() {
    let mut checked = 0usize;
    for factory in OWNED_DEFERRED.iter().chain(NON_DEFERRED_FACTORIES) {
        let src = read_repo_file(factory.file);
        assert!(
            src.contains(factory.anchor),
            "`{}` ('{}' — {}) is gone from {}",
            factory.anchor,
            factory.tool,
            factory.legacy,
            factory.file
        );
        checked += 1;
    }
    assert!(checked >= 9, "anchor census collapsed: {checked}");
}

/// The lane's core claim: every deferred factory it owns sets the bit inside
/// its own body.
#[test]
fn owned_deferred_factories_set_defer_loading_in_their_own_body() {
    for factory in OWNED_DEFERRED {
        let src = read_repo_file(factory.file);
        let region = production_region(&src, factory.anchor, factory.file);
        assert!(
            region.contains("defer_loading") && region.contains("true"),
            "{} ({}) does not set defer_loading = true inside `{}`: legacy {}",
            factory.file,
            factory.tool,
            factory.anchor,
            factory.legacy
        );
    }
}

/// `task_store::definitions` declares four tools; all four initialisers must
/// go through the `defer_loading: true,` struct-literal form (its
/// `ToolDefinition { defer_loading: true, .. }` wraps). Count the wrappers
/// so a fourth tool dropped from the vec fails loudly.
#[test]
fn task_store_defers_exactly_its_four_tools() {
    let src = read_repo_file("rust/tools/task_store.rs");
    let region = production_region(
        &src,
        "pub fn definitions(swarms_enabled: bool)",
        "rust/tools/task_store.rs",
    );
    let wraps = region.matches("defer_loading: true,").count();
    assert_eq!(
        wraps, 4,
        "task_store::definitions wraps {wraps} initialisers, expected 4 (TaskCreate/Get/List/Update)"
    );
}

/// The tracked deferrals are still actually missing — this is the honest
/// half of the audit. A row whose factory gains the bit while the row
/// survives fails here, which is the signal to delete the row.
#[test]
fn tracked_missing_tools_are_still_missing() {
    // file → (anchor, tool) for the direct factories.
    let direct: &[(&str, &str, &str)] = &[
        (
            "rust/tools/todo.rs",
            "pub(crate) fn definition()",
            "TodoWrite",
        ),
        (
            "rust/tools/web_fetch.rs",
            "pub(crate) fn definition()",
            "WebFetch",
        ),
        (
            "rust/tools/web_search.rs",
            "pub(crate) fn definition()",
            "WebSearch",
        ),
        (
            "rust/tools/ask_user.rs",
            "pub(crate) fn definition()",
            "AskUserQuestion",
        ),
        (
            "rust/tools/notebook.rs",
            "pub(crate) fn definition()",
            "NotebookEdit",
        ),
    ];
    for (file, anchor, tool) in direct {
        let src = read_repo_file(file);
        let region = production_region(&src, anchor, file);
        assert!(
            !region.contains("defer_loading"),
            "{tool} ({file}) gained defer_loading while its TRACKED_MISSING row survives — delete the row"
        );
    }
    // Multi-factory files: the whole region must be bit-free, and the census
    // must stay two.
    for (file, anchor, tools) in [
        (
            "rust/tools/plan_mode.rs",
            "pub(crate) fn enter_definition()",
            ["EnterPlanMode", "ExitPlanMode"],
        ),
        (
            "rust/tools/worktree_session.rs",
            "pub fn definitions()",
            ["EnterWorktree", "ExitWorktree"],
        ),
        (
            "rust/tools/background_tasks.rs",
            "pub fn definitions()",
            ["TaskOutput", "TaskStop"],
        ),
    ] {
        let src = read_repo_file(file);
        let region = production_region(&src, anchor, file);
        assert!(
            !region.contains("defer_loading"),
            "{:?} ({file}) gained defer_loading while their TRACKED_MISSING rows survive",
            tools
        );
    }
    // The MCP pair: `family_tool_definitions`'s push sites must not carry the
    // bit through the definition itself (deferral is computed separately by
    // `family_tool_should_defer`).
    let mcp = read_repo_file("rust/mcp/legacy.rs");
    let region = production_region(
        &mcp,
        "pub fn family_tool_definitions(&self)",
        "rust/mcp/legacy.rs",
    );
    assert!(
        !region.contains("defer_loading"),
        "ListMcpResources/ReadMcpResource gained defer_loading in family_tool_definitions \
         while their TRACKED_MISSING rows survive — delete the rows"
    );
}

/// `LSP` does not spell `defer_loading = true` literally in its factory; it
/// reads `SHOULD_DEFER`, a `pub const` next to it. An indirect setting is
/// exactly how a whole-file grep lies, so pin both halves.
#[test]
fn lsp_defers_via_its_should_defer_const() {
    let src = read_repo_file("rust/tools/lsp_tool.rs");
    assert!(
        src.contains("pub const SHOULD_DEFER: bool = true;"),
        "LSP's SHOULD_DEFER const is gone or false — its factory body below would defer nothing"
    );
    let region = production_region(
        &src,
        "pub fn definition() -> ToolDefinition",
        "rust/tools/lsp_tool.rs",
    );
    assert!(
        region.contains("defer_loading = SHOULD_DEFER"),
        "lsp_tool::definition no longer routes through SHOULD_DEFER"
    );
}

/// The symmetric pin: a non-deferred factory must not gain the bit.
#[test]
fn non_deferred_factories_stay_eager() {
    for factory in NON_DEFERRED_FACTORIES {
        let src = read_repo_file(factory.file);
        let region = production_region(&src, factory.anchor, factory.file);
        assert!(
            !region.contains("defer_loading"),
            "{} ({}) gained defer_loading; legacy declares no shouldDefer there ({})",
            factory.file,
            factory.tool,
            factory.legacy
        );
    }
}

/// The legacy side of the premise, re-derived the cheap way: the set of
/// `src/tools/**` files declaring `shouldDefer: true` must equal the set the
/// audit header cites, minus the doc-comment file. A new legacy declaration
/// fails here until the header and `TRACKED_MISSING`/`OWNED_DEFERRED` grow
/// a row for it.
#[test]
fn no_new_legacy_should_defer_declaration() {
    // The audit's premise is the full TypeScript tool tree. This checkout's
    // `src/` is a partial slice that does not contain it, so the declaration
    // scan has nothing to re-derive; skip rather than fail on the environment.
    if !crate_root()
        .join("src/tools/ConfigTool/ConfigTool.ts")
        .is_file()
    {
        eprintln!(
            "SKIP no_new_legacy_should_defer_declaration: this checkout has no \
             full legacy tool tree (src/tools/ConfigTool/ConfigTool.ts is absent)."
        );
        return;
    }
    fn collect(dir: &Path, out: &mut BTreeSet<PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("src/tools must be readable") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                collect(&path, out);
            } else if path
                .extension()
                .is_some_and(|ext| ext == "ts" || ext == "tsx")
            {
                out.insert(path);
            }
        }
    }
    let mut files = BTreeSet::new();
    collect(&crate_root().join("src").join("tools"), &mut files);

    let mut declaring: BTreeSet<String> = BTreeSet::new();
    for file in &files {
        let src = std::fs::read_to_string(file)
            .unwrap_or_else(|error| panic!("{}: {error}", file.display()));
        // `prompt.ts` mentions the flag in a doc comment; it declares no tool.
        if file.file_name().is_some_and(|name| name == "prompt.ts") {
            continue;
        }
        if src.contains("shouldDefer: true") {
            declaring.insert(
                file.strip_prefix(&crate_root())
                    .expect("file under repo root")
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
        }
    }

    // Every legacy declaration the audit cites, from the header table.
    let cited: BTreeSet<&str> = [
        "src/tools/AskUserQuestionTool/AskUserQuestionTool.tsx",
        "src/tools/ConfigTool/ConfigTool.ts",
        "src/tools/EnterPlanModeTool/EnterPlanModeTool.ts",
        "src/tools/EnterWorktreeTool/EnterWorktreeTool.ts",
        "src/tools/ExitPlanModeTool/ExitPlanModeV2Tool.ts",
        "src/tools/ExitWorktreeTool/ExitWorktreeTool.ts",
        "src/tools/LSPTool/LSPTool.ts",
        "src/tools/ListMcpResourcesTool/ListMcpResourcesTool.ts",
        "src/tools/NotebookEditTool/NotebookEditTool.ts",
        "src/tools/ReadMcpResourceTool/ReadMcpResourceTool.ts",
        "src/tools/RemoteTriggerTool/RemoteTriggerTool.ts",
        "src/tools/ScheduleCronTool/CronCreateTool.ts",
        "src/tools/ScheduleCronTool/CronDeleteTool.ts",
        "src/tools/ScheduleCronTool/CronListTool.ts",
        "src/tools/SendMessageTool/SendMessageTool.ts",
        "src/tools/TaskCreateTool/TaskCreateTool.ts",
        "src/tools/TaskGetTool/TaskGetTool.ts",
        "src/tools/TaskListTool/TaskListTool.ts",
        "src/tools/TaskOutputTool/TaskOutputTool.tsx",
        "src/tools/TaskStopTool/TaskStopTool.ts",
        "src/tools/TaskUpdateTool/TaskUpdateTool.ts",
        "src/tools/TeamCreateTool/TeamCreateTool.ts",
        "src/tools/TeamDeleteTool/TeamDeleteTool.ts",
        "src/tools/TodoWriteTool/TodoWriteTool.ts",
        "src/tools/WebFetchTool/WebFetchTool.ts",
        "src/tools/WebSearchTool/WebSearchTool.ts",
    ]
    .into_iter()
    .collect();

    let extra: Vec<&String> = declaring
        .iter()
        .filter(|file| !cited.contains(file.as_str()))
        .collect();
    assert!(
        extra.is_empty(),
        "legacy gained shouldDefer: true somewhere the audit does not cite: {extra:?} \
         — add the tool to the header table and the right factory list"
    );
    let missing: Vec<&str> = cited
        .iter()
        .filter(|file| !declaring.contains(**file))
        .copied()
        .collect();
    assert!(
        missing.is_empty(),
        "legacy no longer declares shouldDefer: true where the audit cites it: {missing:?} \
         — the premise moved; re-audit the header table"
    );
}
