// Antigravity PreToolUse hook (run_command):
// 1. Hard-blocks any command that could close or kill Game Manager processes other than the agent
//    build (`target\agent\debug\app.exe` or `target\agent\release\app.exe`), protecting the user's
//    own running window (see CLAUDE.md, "Checking the app from an agent session").
// 2. Requires explicit user confirmation (`force_ask`) before running a release Cargo build/run
//    directly into the user's `target\release` directory instead of `target\agent`.
// Always exits 0 and emits a valid Antigravity PreToolUse JSON object on stdout.

let input = "";
process.stdin.on("data", (chunk) => (input += chunk));
process.stdin.on("end", () => {
  let command = "";
  try {
    const event = JSON.parse(input);
    const args = (event.toolCall && event.toolCall.args) || {};
    command = String(args.CommandLine || args.command || "");
  } catch {
    process.stdout.write(JSON.stringify({ decision: "allow" }));
    return;
  }

  // Stopping processes in PowerShell, cmd, or Bash.
  const stops =
    /\b(Stop-Process|spps|taskkill|tskill|pkill|killall)\b|\.Kill\s*\(|CloseMainWindow\s*\(|(^|[;&|(\s])kill\s+(-\w+\s+)*[%$\d]/i;
  // Game Manager processes: app.exe, or a process named "app".
  const app =
    /\bapp\.exe\b|(-(Process)?Name|\/IM|Get-Process|gps|ps)\s+['"]?app\b|Name\s+-(eq|like|match)\s+['"]\*?app\b/i;
  const agentBuild = /target[\\/]+agent|Stop-GmApp/i;

  // Evaluate each statement separately (keeping `|` pipelines together) so mentioning
  // `target/agent` in an earlier statement cannot mask an unsafe kill in a later one.
  const statements = command.split(/&&|\|\||;|\r?\n/);
  for (const stmt of statements) {
    if (stops.test(stmt) && app.test(stmt) && !agentBuild.test(stmt)) {
      process.stdout.write(
        JSON.stringify({
          decision: "deny",
          reason:
            "Blocked: this command could stop the user's own Game Manager window. Only the agent " +
            "build may be closed: match it by its path (target\\agent\\debug\\app.exe), or use " +
            "Stop-GmApp from .claude/skills/check-app/scripts/gm.ps1.",
        }),
      );
      return;
    }
  }

  // Guard the user's live target\release build against accidental agent overwrites.
  const releaseCargo = /\bcargo\s+(?:\+\S+\s+)?(build|run)\b[^\r\n]*\s--release\b/i;
  const usesAgentTarget =
    /(?:--target-dir[\s=]+|(?:\$env:)?CARGO_TARGET_DIR\s*=\s*)['"]?target[\\/]+agent/i;
  if (releaseCargo.test(command) && !usesAgentTarget.test(command)) {
    process.stdout.write(
      JSON.stringify({
        decision: "force_ask",
        reason:
          "This release cargo command targets the default target\\release directory, which may " +
          "hold the user's own live app.exe. Prefer --target-dir target/agent unless overwriting " +
          "target\\release is explicitly intended.",
      }),
    );
    return;
  }

  process.stdout.write(JSON.stringify({ decision: "allow" }));
});
