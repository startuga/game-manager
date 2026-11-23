// Antigravity SessionStart hook:
// Injects a compact, read-only workspace snapshot (git branch/dirty count, Rust toolchain, and
// whether a Game Manager `app.exe` process is currently running) once at session startup.
// Always exits 0 and emits valid Antigravity SessionStart JSON on stdout.

const { execFileSync } = require("child_process");
const path = require("path");

function runQuiet(cmd, args, cwd, timeout = 3000) {
  try {
    return execFileSync(cmd, args, {
      cwd,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
      timeout,
    }).trim();
  } catch {
    return "";
  }
}

let input = "";
process.stdin.on("data", (chunk) => (input += chunk));
process.stdin.on("end", () => {
  try {
    const event = JSON.parse(input || "{}");
    const root =
      (Array.isArray(event.workspacePaths) && event.workspacePaths[0]) ||
      event.cwd ||
      path.resolve(__dirname, "..", "..");

    const lines = ["Workspace snapshot (game-manager):"];

    const branch = runQuiet("git", ["rev-parse", "--abbrev-ref", "HEAD"], root);
    const status = runQuiet("git", ["status", "--porcelain"], root);
    if (branch) {
      const changed = status ? status.split(/\r?\n/).filter(Boolean).length : 0;
      lines.push(`- Git: branch \`${branch}\`, ${changed} uncommitted path(s)`);
    }

    const rustc = runQuiet("rustc", ["--version"], root);
    if (rustc) {
      lines.push(`- Toolchain: ${rustc}`);
    }

    if (process.platform === "win32") {
      const tasks = runQuiet("tasklist", ["/FI", "IMAGENAME eq app.exe", "/NH"], root);
      const running = /\bapp\.exe\b/i.test(tasks);
      lines.push(
        running
          ? "- Live process: `app.exe` is running (never stop non-`target\\agent` instances)."
          : "- Live process: no `app.exe` currently running.",
      );
    }

    if (lines.length > 1) {
      process.stdout.write(
        JSON.stringify({
          injectSteps: [
            {
              systemMessage: {
                systemMessage: lines.join("\n"),
              },
            },
          ],
        }),
      );
      return;
    }
  } catch {
    // Non-fatal: fall through to empty object.
  }
  process.stdout.write("{}");
});
