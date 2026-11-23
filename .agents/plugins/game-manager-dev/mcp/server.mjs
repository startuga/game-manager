// Zero-dependency stdio MCP server + SEP-1865 MCP App for Game Manager UI verification.
// Wraps `.claude/skills/check-app/scripts/gm.ps1` with strict safety guards:
//   - Only ever starts, connects to, or closes `target\agent\debug\app.exe` (never the user's own
//     window).
//   - Validates capture filenames against path traversal and reads PNG dimensions directly from
//     PNG IHDR headers.
//   - Serves `ui://game-manager/inspector.html` (side-pane pixel-diff & UIA inspector) dynamically
//     from `mcp/ui/inspector.html`.

import { execFile } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import readline from "node:readline";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

const execFileAsync = promisify(execFile);

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const PLUGIN_ROOT = path.resolve(__dirname, "..");
const REPO_ROOT = path.resolve(PLUGIN_ROOT, "..", "..", "..");
const GM_PS1 = path.join(REPO_ROOT, ".claude", "skills", "check-app", "scripts", "gm.ps1");
const AGENT_DEBUG_EXE = path.join(REPO_ROOT, "target", "agent", "debug", "app.exe");
const AGENT_RELEASE_EXE = path.join(REPO_ROOT, "target", "agent", "release", "app.exe");
const CHECK_DIR = path.join(REPO_ROOT, "target", "agent", "check");
const INSPECTOR_HTML =
  process.env.GM_INSPECTOR_HTML || path.join(__dirname, "ui", "inspector.html");

const APP_URI = "ui://game-manager/inspector.html";
const PROTOCOL_VERSION = "2025-03-26";

function psQuote(value) {
  return "'" + String(value).replace(/'/g, "''") + "'";
}

function assertSafeName(name) {
  const s = String(name || "").trim();
  if (!/^[a-zA-Z0-9._-]{1,80}$/.test(s) || s.includes("..")) {
    throw new Error(`Invalid capture name '${s}': use 1-80 alphanumeric, '.', '_' or '-' characters.`);
  }
  return s.replace(/\.png$/i, "");
}

function readPngDimensions(filePath) {
  try {
    const fd = fs.openSync(filePath, "r");
    try {
      const buf = Buffer.alloc(24);
      const bytesRead = fs.readSync(fd, buf, 0, 24, 0);
      if (
        bytesRead === 24 &&
        buf[0] === 0x89 &&
        buf[1] === 0x50 &&
        buf[2] === 0x4e &&
        buf[3] === 0x47
      ) {
        return { width: buf.readUInt32BE(16), height: buf.readUInt32BE(20) };
      }
    } finally {
      fs.closeSync(fd);
    }
  } catch {
    // Ignore unreadable or non-PNG files.
  }
  return { width: null, height: null };
}

function listCaptures() {
  if (!fs.existsSync(CHECK_DIR)) return [];
  return fs
    .readdirSync(CHECK_DIR, { withFileTypes: true })
    .filter((d) => d.isFile() && /\.png$/i.test(d.name) && !d.name.endsWith(".tmp.png"))
    .map((d) => {
      const fullPath = path.join(CHECK_DIR, d.name);
      const stat = fs.statSync(fullPath);
      const dims = readPngDimensions(fullPath);
      return {
        filename: d.name,
        path: fullPath,
        sizeBytes: stat.size,
        mtimeMs: Math.round(stat.mtimeMs),
        width: dims.width,
        height: dims.height,
      };
    })
    .sort((a, b) => b.mtimeMs - a.mtimeMs);
}

async function runPs(body, timeoutMs = 30000) {
  const script = `$ErrorActionPreference = 'Stop'; Set-Location ${psQuote(REPO_ROOT)}; . ${psQuote(GM_PS1)}; ${body}`;
  try {
    const { stdout, stderr } = await execFileAsync(
      "powershell.exe",
      ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script],
      { cwd: REPO_ROOT, timeout: timeoutMs, maxBuffer: 4 * 1024 * 1024 },
    );
    return { stdout: (stdout || "").trim(), stderr: (stderr || "").trim() };
  } catch (err) {
    const detail = [err.stderr, err.stdout, err.message].filter(Boolean).join("\n").trim();
    throw new Error(detail || "PowerShell execution failed");
  }
}

async function queryProcesses() {
  const cmd =
    "Get-Process app -ErrorAction SilentlyContinue | ForEach-Object { [PSCustomObject]@{ Id=$_.Id; Path=$_.Path } } | ConvertTo-Json -Compress";
  try {
    const { stdout } = await execFileAsync(
      "powershell.exe",
      ["-NoProfile", "-NonInteractive", "-Command", cmd],
      { cwd: REPO_ROOT, timeout: 8000 },
    );
    const trimmed = (stdout || "").trim();
    if (!trimmed) return [];
    const parsed = JSON.parse(trimmed);
    const list = Array.isArray(parsed) ? parsed : [parsed];
    const normAgent = AGENT_DEBUG_EXE.toLowerCase();
    const normAgentRel = AGENT_RELEASE_EXE.toLowerCase();
    return list.map((p) => {
      const low = String(p.Path || "").toLowerCase();
      return {
        pid: p.Id,
        path: p.Path || "",
        isAgentBuild: low === normAgent || low === normAgentRel,
      };
    });
  } catch {
    return [];
  }
}

async function getStatus() {
  const processes = await queryProcesses();
  const captures = listCaptures();
  return {
    repoRoot: REPO_ROOT,
    gmPs1Exists: fs.existsSync(GM_PS1),
    agentDebugBuilt: fs.existsSync(AGENT_DEBUG_EXE),
    agentReleaseBuilt: fs.existsSync(AGENT_RELEASE_EXE),
    agentRunning: processes.some((p) => p.isAgentBuild),
    userWindowRunning: processes.some((p) => !p.isAgentBuild),
    processes,
    captureDir: CHECK_DIR,
    captures,
  };
}

const TOOLS = [
  {
    name: "gm_status",
    description:
      "Read-only status check of Game Manager agent builds (target/agent), running app.exe instances (distinguishing agent vs user window), and available PNG captures in target/agent/check.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
  },
  {
    name: "gm_start",
    description:
      "Start only the Game Manager agent build (target\\agent\\debug\\app.exe) via gm.ps1 Start-GmApp. Optionally backs up %APPDATA%\\Game Manager first.",
    inputSchema: {
      type: "object",
      properties: {
        load_seconds: { type: "integer", minimum: 1, maximum: 20, default: 6 },
        normal: { type: "boolean", default: false },
        backup_settings: { type: "boolean", default: true },
      },
      additionalProperties: false,
    },
  },
  {
    name: "gm_stop",
    description: "Safely close only the Game Manager agent build (target\\agent\\debug\\app.exe) via Stop-GmApp.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
  },
  {
    name: "gm_tree",
    description:
      "Inspect the running agent build's Windows UI Automation element tree (control type, name, automation id, screen rect, enabled state).",
    inputSchema: {
      type: "object",
      properties: {
        control_type: { type: "string", description: "Optional UIA control type filter, e.g. Button, TabItem, ListItem, Edit." },
        max_items: { type: "integer", minimum: 1, maximum: 500, default: 200 },
      },
      additionalProperties: false,
    },
  },
  {
    name: "gm_select_game",
    description: "Select a game by exact sidebar name in the running agent build via Select-GmGame.",
    inputSchema: {
      type: "object",
      properties: { name: { type: "string", minLength: 1 } },
      required: ["name"],
      additionalProperties: false,
    },
  },
  {
    name: "gm_capture",
    description:
      "Capture a PNG of the running agent build into target\\agent\\check\\<name>.png using Save-GmScreen (real scaled pixels via PrintWindow) or Save-GmDrawing (1 px/DIP renderer output).",
    inputSchema: {
      type: "object",
      properties: {
        name: { type: "string", description: "Capture filename stem (without .png), e.g. 'library-after'." },
        mode: { type: "string", enum: ["screen", "drawing"], default: "screen" },
        crop: {
          type: "array",
          items: { type: "number" },
          minItems: 4,
          maxItems: 4,
          description: "Optional [x, y, width, height] crop in DIPs from window top-left (screen mode only).",
        },
      },
      required: ["name"],
      additionalProperties: false,
    },
  },
  {
    name: "gm_settings_diff",
    description:
      "Backup, compare, or restore %APPDATA%\\Game Manager using gm.ps1 (Backup-GmSettings / Compare-GmSettings / Restore-GmSettings).",
    inputSchema: {
      type: "object",
      properties: { action: { type: "string", enum: ["backup", "compare", "restore"] } },
      required: ["action"],
      additionalProperties: false,
    },
  },
  {
    name: "gm_open_inspector",
    title: "GM UI Inspector",
    description:
      "Open the interactive Game Manager UI Inspector & Pixel-Diff side pane to compare Save-GmScreen / Save-GmDrawing captures (side-by-side, split curtain slider, pixel delta heatmap) and browse the live UI Automation tree.",
    inputSchema: {
      type: "object",
      properties: {
        before: { type: "string", description: "Optional capture filename for slot A." },
        after: { type: "string", description: "Optional capture filename for slot B." },
        tab: { type: "string", enum: ["diff", "tree"], default: "diff" },
      },
      additionalProperties: false,
    },
    _meta: {
      ui: { resourceUri: APP_URI },
      "com.google.antigravity/ui": {
        entrypoints: [{ type: "aux_pane", title: "GM UI Inspector" }],
      },
    },
  },
  {
    name: "gm_app_list_captures",
    description: "App-only: list available PNG captures and live agent build status.",
    inputSchema: { type: "object", properties: {}, additionalProperties: false },
    _meta: { ui: { visibility: ["app"] } },
  },
  {
    name: "gm_app_get_capture",
    description: "App-only: fetch a capture PNG as a base64 data URL for in-pane rendering and pixel diffing.",
    inputSchema: {
      type: "object",
      properties: { filename: { type: "string", minLength: 1 } },
      required: ["filename"],
      additionalProperties: false,
    },
    _meta: { ui: { visibility: ["app"] } },
  },
];

async function handleToolCall(name, rawArgs) {
  const args = rawArgs && typeof rawArgs === "object" ? rawArgs : {};

  switch (name) {
    case "gm_status": {
      const status = await getStatus();
      const summary = [
        `Agent debug build: ${status.agentDebugBuilt ? "present" : "missing"}`,
        `Agent release build: ${status.agentReleaseBuilt ? "present" : "missing"}`,
        `Agent running: ${status.agentRunning}`,
        `User window running: ${status.userWindowRunning}`,
        `Captures (${status.captures.length}): ${status.captures.map((c) => c.filename).join(", ") || "none"}`,
      ].join("\n");
      return { content: [{ type: "text", text: summary }], structuredContent: status };
    }

    case "gm_start": {
      const loadSeconds = Math.max(1, Math.min(20, Number(args.load_seconds ?? 6) || 6));
      const normalFlag = args.normal ? " -Normal" : "";
      const backupPrefix = args.backup_settings !== false ? "Backup-GmSettings; " : "";
      const { stdout } = await runPs(`${backupPrefix}Start-GmApp -LoadSeconds ${loadSeconds}${normalFlag}`, 45000);
      return { content: [{ type: "text", text: stdout || "Started agent build." }] };
    }

    case "gm_stop": {
      const { stdout } = await runPs("Stop-GmApp; 'stopped agent build'", 15000);
      return { content: [{ type: "text", text: stdout || "Stopped agent build." }] };
    }

    case "gm_tree": {
      const maxItems = Math.max(1, Math.min(500, Number(args.max_items ?? 200) || 200));
      const typeFilter = args.control_type ? ` -Type ${psQuote(String(args.control_type).trim())}` : "";
      const { stdout } = await runPs(
        `Connect-GmApp | Out-Null; Show-GmTree${typeFilter} | Select-Object -First ${maxItems}`,
        20000,
      );
      const lines = stdout ? stdout.split(/\r?\n/).filter(Boolean) : [];
      return {
        content: [{ type: "text", text: stdout || "(no elements returned)" }],
        structuredContent: { count: lines.length, lines },
      };
    }

    case "gm_select_game": {
      const gameName = String(args.name || "").trim();
      if (!gameName) throw new Error("Missing required 'name' argument.");
      const { stdout } = await runPs(`Connect-GmApp | Out-Null; Select-GmGame ${psQuote(gameName)}`, 15000);
      return { content: [{ type: "text", text: stdout || `Selected ${gameName}.` }] };
    }

    case "gm_capture": {
      const stem = assertSafeName(args.name);
      const mode = args.mode === "drawing" ? "drawing" : "screen";
      let psCmd = "";
      if (mode === "drawing") {
        psCmd = `Connect-GmApp | Out-Null; Save-GmDrawing ${psQuote(stem)}`;
      } else {
        let cropArg = "";
        if (Array.isArray(args.crop) && args.crop.length === 4) {
          const nums = args.crop.map((n) => Number(n));
          if (nums.some((n) => !Number.isFinite(n) || n < 0)) {
            throw new Error("crop must be four non-negative numbers [x, y, width, height].");
          }
          cropArg = ` -Crop ${nums.join(", ")}`;
        }
        psCmd = `Connect-GmApp | Out-Null; Save-GmScreen ${psQuote(stem)}${cropArg}`;
      }
      const { stdout } = await runPs(psCmd, 25000);
      const outPath = path.join(CHECK_DIR, `${stem}.png`);
      const stat = fs.existsSync(outPath) ? fs.statSync(outPath) : null;
      const dims = stat ? readPngDimensions(outPath) : { width: null, height: null };
      const payload = {
        filename: `${stem}.png`,
        path: outPath,
        mode,
        sizeBytes: stat ? stat.size : 0,
        width: dims.width,
        height: dims.height,
        message: stdout,
      };
      return {
        content: [
          {
            type: "text",
            text: `Captured ${payload.filename} (${payload.width ?? "?"}x${payload.height ?? "?"}, ${payload.sizeBytes} bytes) at ${payload.path}`,
          },
        ],
        structuredContent: payload,
      };
    }

    case "gm_settings_diff": {
      const map = {
        backup: "Backup-GmSettings",
        compare: "Compare-GmSettings",
        restore: "Restore-GmSettings",
      };
      const fn = map[args.action];
      if (!fn) throw new Error("action must be 'backup', 'compare', or 'restore'.");
      const { stdout } = await runPs(fn, 15000);
      return { content: [{ type: "text", text: stdout || `${fn} completed.` }] };
    }

    case "gm_open_inspector": {
      const status = await getStatus();
      const structured = {
        initialBefore: args.before || status.captures[1]?.filename || status.captures[0]?.filename || "",
        initialAfter: args.after || status.captures[0]?.filename || "",
        initialTab: args.tab === "tree" ? "tree" : "diff",
        agentRunning: status.agentRunning,
        userWindowRunning: status.userWindowRunning,
        captures: status.captures,
      };
      return {
        content: [
          {
            type: "text",
            text: `GM UI Inspector ready (${status.captures.length} capture(s) in target\\agent\\check, agent running: ${status.agentRunning}).`,
          },
        ],
        structuredContent: structured,
      };
    }

    case "gm_app_list_captures": {
      const status = await getStatus();
      return {
        content: [{ type: "text", text: `${status.captures.length} capture(s)` }],
        structuredContent: {
          agentRunning: status.agentRunning,
          userWindowRunning: status.userWindowRunning,
          captures: status.captures,
        },
      };
    }

    case "gm_app_get_capture": {
      const stem = assertSafeName(args.filename);
      const filename = `${stem}.png`;
      const fullPath = path.join(CHECK_DIR, filename);
      if (!fs.existsSync(fullPath)) {
        throw new Error(`Capture not found: ${filename}`);
      }
      const bytes = fs.readFileSync(fullPath);
      const dims = readPngDimensions(fullPath);
      return {
        content: [{ type: "text", text: `${filename} (${dims.width ?? "?"}x${dims.height ?? "?"})` }],
        structuredContent: {
          filename,
          width: dims.width,
          height: dims.height,
          sizeBytes: bytes.length,
          dataUrl: `data:image/png;base64,${bytes.toString("base64")}`,
        },
      };
    }

    default:
      throw Object.assign(new Error(`Unknown tool: ${name}`), { rpcCode: -32601 });
  }
}

function send(msg) {
  process.stdout.write(JSON.stringify(msg) + "\n");
}

async function handleRequest(msg) {
  const { id, method, params } = msg;
  const isNotification = id === undefined || id === null;

  try {
    if (method === "initialize") {
      return send({
        jsonrpc: "2.0",
        id,
        result: {
          protocolVersion: PROTOCOL_VERSION,
          capabilities: {
            tools: { listChanged: false },
            resources: { subscribe: false, listChanged: false },
          },
          serverInfo: { name: "game-manager-uia", version: "1.0.0" },
        },
      });
    }

    if (method === "notifications/initialized" || method === "notifications/cancelled") {
      return;
    }

    if (method === "ping") {
      return send({ jsonrpc: "2.0", id, result: {} });
    }

    if (method === "tools/list") {
      return send({ jsonrpc: "2.0", id, result: { tools: TOOLS } });
    }

    if (method === "tools/call") {
      const toolName = params && params.name;
      const toolArgs = params && params.arguments;
      try {
        const result = await handleToolCall(toolName, toolArgs);
        return send({ jsonrpc: "2.0", id, result });
      } catch (err) {
        if (err && err.rpcCode) {
          return send({
            jsonrpc: "2.0",
            id,
            error: { code: err.rpcCode, message: err.message },
          });
        }
        return send({
          jsonrpc: "2.0",
          id,
          result: {
            isError: true,
            content: [{ type: "text", text: err?.message || String(err) }],
          },
        });
      }
    }

    if (method === "resources/list") {
      return send({
        jsonrpc: "2.0",
        id,
        result: {
          resources: [
            {
              uri: APP_URI,
              name: "Game Manager UI Inspector",
              description: "Interactive pixel-diff, curtain slider, and UIA tree viewer for Game Manager captures.",
              mimeType: "text/html;profile=mcp-app",
              _meta: { ui: { prefersBorder: false } },
            },
          ],
        },
      });
    }

    if (method === "resources/read") {
      const uri = params && params.uri;
      if (uri !== APP_URI) {
        return send({
          jsonrpc: "2.0",
          id,
          error: { code: -32002, message: `Resource not found: ${uri}` },
        });
      }
      const html = fs.readFileSync(INSPECTOR_HTML, "utf8");
      return send({
        jsonrpc: "2.0",
        id,
        result: {
          contents: [
            {
              uri: APP_URI,
              mimeType: "text/html;profile=mcp-app",
              text: html,
            },
          ],
        },
      });
    }

    if (!isNotification) {
      return send({
        jsonrpc: "2.0",
        id,
        error: { code: -32601, message: `Method not found: ${method}` },
      });
    }
  } catch (err) {
    if (!isNotification) {
      send({
        jsonrpc: "2.0",
        id,
        error: { code: -32603, message: err?.message || String(err) },
      });
    }
  }
}

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on("line", (line) => {
  const trimmed = line.trim();
  if (!trimmed) return;
  try {
    const msg = JSON.parse(trimmed);
    void handleRequest(msg);
  } catch (err) {
    send({ jsonrpc: "2.0", id: null, error: { code: -32700, message: `Parse error: ${err.message}` } });
  }
});
