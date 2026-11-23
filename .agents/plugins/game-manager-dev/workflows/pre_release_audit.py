"""Pre-release parallel audit workflow for Game Manager.

Run via Antigravity's `run_workflow` tool:
    run_workflow(
        ScriptPath="c:/Users/start/Downloads/dev/game-manager/.agents/plugins/game-manager-dev/workflows/pre_release_audit.py",
        Description="Pre-release 4-angle audit of Game Manager",
        Args={"scope": "uncommitted"},  # "uncommitted" (default) or "full"
    )
"""

scope = (args or {}).get("scope", "uncommitted")

finding_schema = {
    "type": "object",
    "properties": {
        "angle": {"type": "string"},
        "status": {"type": "string", "enum": ["clean", "issues_found"]},
        "findings": {
            "type": "array",
            "items": {
                "type": "object",
                "properties": {
                    "severity": {"type": "string", "enum": ["high", "medium", "low", "nit"]},
                    "location": {"type": "string"},
                    "title": {"type": "string"},
                    "detail": {"type": "string"},
                },
                "required": ["severity", "location", "title", "detail"],
            },
        },
    },
    "required": ["angle", "status", "findings"],
}

scope_note = (
    "Focus primarily on uncommitted changes (`git status --short` and `git diff`) and any closely "
    "related callers or docs they interact with."
    if scope == "uncommitted"
    else "Audit across the full workspace (`core/src`, `app/src`, `config/`, and root docs)."
)

phase("Parallel 4-Angle Audit")

angles = [
    (
        "self",
        "Unsafe, Win32 & Security",
        f"""Act as the `unsafe-win32-auditor` specialist. Audit Game Manager for unsafe Rust,
Win32/Direct2D/NVAPI FFI, handle lifetimes, DACL/junction/symlink handling, elevated `--*-ops`
SHA-256 vetting, and cross-process JSON locking.
{scope_note}
Stay strictly read-only. Return structured findings with exact file:line locations.""",
    ),
    (
        "self",
        "Concurrency, Caching & State",
        f"""Audit Game Manager's background threads, generation-guarded caches (`AsyncMap`/`AsyncSlot`),
play tracking/display restore persistence, coalesced ReShade deploys, store watcher cancellation,
and rollback/error recovery paths for races, stale replies, or lost state.
{scope_note}
Stay strictly read-only. Return structured findings with exact file:line locations.""",
    ),
    (
        "self",
        "UI, Direct2D, DPI & Accessibility",
        f"""Audit `app/src/` for Direct2D/DirectWrite rendering regressions (including rounded covers
at 150-225% DPI, page-art blur reloads, layout/wrap overflow), UI Automation roles/names,
keyboard/gamepad focus & Escape priority, and UI-thread blocking risks.
{scope_note}
Stay strictly read-only. Return structured findings with exact file:line locations.""",
    ),
    (
        "self",
        "Docs, Error Variants & Tests",
        f"""Act as the `doc-sync-reviewer` specialist. Audit `CLAUDE.md`, `app/CLAUDE.md`,
`core/CLAUDE.md`, `AGENTS.md`, and leading `//!` module doc comments for drift against current
code; also check whether new failure paths use dedicated `gm_core::Error` variants and have
targeted unit/regression tests.
{scope_note}
Stay strictly read-only. Return structured findings with exact file:line locations.""",
    ),
]

results = await parallel(
    angles,
    lambda item: agent(
        item[2],
        schema=finding_schema,
        role=item[1],
        type_name=item[0],
    ),
)

phase("Summary")

severity_rank = {"high": 0, "medium": 1, "low": 2, "nit": 3}
all_findings = []
for res in results:
    angle = res.get("angle", "Unknown")
    items = res.get("findings", [])
    log(f"[{angle}] status={res.get('status')} findings={len(items)}")
    for f in items:
        all_findings.append((severity_rank.get(f["severity"], 9), angle, f))

all_findings.sort(key=lambda x: x[0])
if not all_findings:
    log("ALL 4 AUDIT ANGLES CLEAN — no issues found.")
else:
    log(f"Total findings: {len(all_findings)}")
    for _, angle, f in all_findings:
        log(f"- [{f['severity'].upper()}] ({angle}) {f['location']} — {f['title']}: {f['detail']}")
