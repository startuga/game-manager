// Antigravity PostToolUse hook (edit_file|write_file):
// Formats any `.rs` file inside this project right after the agent edits or writes it, using the
// project's toolchain (`rust-toolchain.toml`) and edition 2024, matching `cargo fmt`.
// Never blocks: parse errors or formatting failures are ignored so the compiler reports them.
// Always exits 0 and emits `{}` on stdout.

const { execFileSync } = require("child_process");
const fs = require("fs");
const path = require("path");

function normalizeForCompare(p) {
  const resolved = path.resolve(p);
  return process.platform === "win32" ? resolved.toLowerCase() : resolved;
}

let input = "";
process.stdin.on("data", (chunk) => (input += chunk));
process.stdin.on("end", () => {
  try {
    const event = JSON.parse(input);
    const args = (event.toolCall && event.toolCall.args) || {};
    const file = args.Path || args.path || args.file_path;
    const root =
      (Array.isArray(event.workspacePaths) && event.workspacePaths[0]) ||
      event.cwd ||
      path.resolve(__dirname, "..", "..");

    if (file && root && /\.rs$/i.test(file) && fs.existsSync(file)) {
      const rel = path.relative(normalizeForCompare(root), normalizeForCompare(file));
      if (rel && !rel.startsWith("..") && !path.isAbsolute(rel) && !/^target[\\/]/i.test(rel)) {
        execFileSync("rustfmt", ["--edition", "2024", path.resolve(file)], {
          cwd: path.resolve(root),
          stdio: "ignore",
          timeout: 20000,
        });
      }
    }
  } catch {
    // Formatting is a convenience: never disrupt the agent loop.
  }
  process.stdout.write("{}");
});
