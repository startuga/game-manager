// Antigravity Stop hook:
// Inspects the current turn in `transcriptPath` (steps since the last USER_INPUT).
// Only fires when:
//   - terminationReason === "NO_TOOL_CALL" (normal turn completion),
//   - continuationActive is falsy (prevents infinite continuation loops),
//   - at least one workspace `.rs` file (outside `target/`) was edited/written in this turn, AND
//   - `cargo clippy` or a Rust test runner (`cargo test` / `cargo nextest`) has not run since the
//     last `.rs` edit.
// Always exits 0 and emits valid Antigravity Stop JSON (`{}` or `{"decision":"continue","reason":...}`).

const fs = require("fs");
const path = require("path");

function normalizeForCompare(p) {
  const resolved = path.resolve(p);
  return process.platform === "win32" ? resolved.toLowerCase() : resolved;
}

function isWorkspaceRustFile(filePath, root) {
  if (!filePath || !root || !/\.rs$/i.test(filePath)) return false;
  const rel = path.relative(normalizeForCompare(root), normalizeForCompare(filePath));
  return Boolean(rel && !rel.startsWith("..") && !path.isAbsolute(rel) && !/^target[\\/]/i.test(rel));
}

function parseArgs(raw) {
  if (!raw) return {};
  if (typeof raw === "string") {
    try {
      return JSON.parse(raw);
    } catch {
      return {};
    }
  }
  return typeof raw === "object" ? raw : {};
}

let input = "";
process.stdin.on("data", (chunk) => (input += chunk));
process.stdin.on("end", () => {
  try {
    const event = JSON.parse(input || "{}");
    if (event.continuationActive || event.terminationReason !== "NO_TOOL_CALL") {
      process.stdout.write("{}");
      return;
    }

    const transcriptPath = event.transcriptPath;
    const root =
      (Array.isArray(event.workspacePaths) && event.workspacePaths[0]) ||
      event.cwd ||
      path.resolve(__dirname, "..", "..");

    if (!transcriptPath || !fs.existsSync(transcriptPath)) {
      process.stdout.write("{}");
      return;
    }

    const rawLines = fs.readFileSync(transcriptPath, "utf8").split(/\r?\n/).filter(Boolean);
    // Find the last USER_INPUT step to bound the current turn.
    let turnStart = 0;
    const parsed = [];
    for (let i = 0; i < rawLines.length; i++) {
      try {
        const step = JSON.parse(rawLines[i]);
        parsed.push(step);
        if (step.type === "USER_INPUT") {
          turnStart = parsed.length - 1;
        }
      } catch {
        // Ignore partial/malformed lines.
      }
    }

    const editedRs = new Set();
    let lastRsEditIdx = -1;
    let lastClippyIdx = -1;
    let lastTestIdx = -1;
    let docTouched = false;

    let callCounter = 0;
    for (let i = turnStart; i < parsed.length; i++) {
      const step = parsed[i];
      const calls = Array.isArray(step.tool_calls) ? step.tool_calls : [];
      for (const call of calls) {
        callCounter++;
        const name = String(call.name || "");
        const args = parseArgs(call.arguments || call.args);

        if (name === "edit_file" || name === "write_file") {
          const p = String(args.Path || args.path || args.file_path || "");
          if (isWorkspaceRustFile(p, root)) {
            editedRs.add(path.relative(root, path.resolve(p)));
            lastRsEditIdx = callCounter;
          } else if (/(?:^|[\\/])CLAUDE\.md$/i.test(p)) {
            docTouched = true;
          }
        } else if (name === "run_command") {
          const cmd = String(args.CommandLine || args.command || "");
          if (/\bcargo\s+clippy\b/i.test(cmd)) {
            lastClippyIdx = callCounter;
          }
          if (/\bcargo\s+(?:test|nextest)\b/i.test(cmd)) {
            lastTestIdx = callCounter;
          }
        }
      }
    }

    if (editedRs.size === 0) {
      process.stdout.write("{}");
      return;
    }

    const missing = [];
    if (lastClippyIdx < lastRsEditIdx) {
      missing.push("`cargo clippy --all-targets --target-dir target/agent -- -D warnings`");
    }
    if (lastTestIdx < lastRsEditIdx) {
      missing.push("`cargo test --target-dir target/agent` (or `cargo nextest run`)");
    }

    if (missing.length > 0) {
      const filesList = Array.from(editedRs).slice(0, 6).join(", ");
      const extra = editedRs.size > 6 ? ` (+${editedRs.size - 6} more)` : "";
      const docNote = docTouched
        ? ""
        : " Also double-check whether `CLAUDE.md` / `app/CLAUDE.md` / `core/CLAUDE.md` or module `//!` doc comments need updating.";
      process.stdout.write(
        JSON.stringify({
          decision: "continue",
          reason: `Rust source file(s) edited this turn (${filesList}${extra}) have not been verified since the last edit. Please run ${missing.join(" and ")} before finishing.${docNote}`,
        }),
      );
      return;
    }
  } catch {
    // Non-fatal: never trap the agent on hook errors.
  }
  process.stdout.write("{}");
});
