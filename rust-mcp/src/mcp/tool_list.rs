//! The tools the MCP server advertises: names, descriptions and input schemas.
//!
//! Consolidated into ~10 group tools (down from ~40) so LLMs scan fewer entries per turn.
//! Each group has an `action` enum; the description documents which params apply to which action.

use serde_json::{json, Value};

pub(crate) fn get_mcp_tools_list() -> Value {
    json!([
        // ── 1. read (standalone — high frequency, simple schema) ─────────────
        {
            "name": "read",
            "description": "The CODE of a file: a short file whole, a longer source file returns its outline with line numbers and the exact command for a slice (so a bare read never floods), a slice (Player.kt#L10-40), several slices in one call, or a symbol definition with callers. For the full outline use scanner(action=overview); not for folders (use file action=list). Use just the file name (Player.kt), never the full path: mysid finds it anywhere in the workspace, and output prints short names too. Give a folder (ui/Player.kt) only when two files share a name. Bundle all file slices into a single call.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Symbol name (e.g. 'StreamResolver') or file slices (e.g. 'Player.kt#L10-40' or 'AudioEngine.cpp#L100-140')"
                    },
                    "files": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional list of file slice specs to inspect together (e.g. ['FileA.kt#L1-30', 'FileB.cpp#L40-80'])"
                    }
                }
            }
        },
        // ── 2. search (standalone — high frequency, many params) ─────────────
        {
            "name": "search",
            "description": "Search the codebase. Two modes — auto-detected:\n• Text/regex (default): fast multi-threaded grep respecting .gitignore. Results list short file names (Foo.kt:12) — pass to read/file(action=patch). grep-style \\| alternation; auto-detects regex.\n• Semantic (k= or semantic=true): natural-language search using local BGE-small embeddings — finds functions by meaning, not by name. Returns ranked symbol locations. First call builds the index automatically.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search text, regex pattern, or natural-language description (semantic mode)" },
                    "k": { "type": "integer", "description": "Semantic mode: top-k results to return (1-50, default 10). Passing k triggers semantic search." },
                    "semantic": { "type": "boolean", "description": "Force semantic (natural-language) search even without k" },
                    "paths": { "type": "string", "description": "Scope to file or folder (comma-separated), e.g. 'src/ui,src/data'" },
                    "types": { "type": "string", "description": "Comma-separated file extensions (e.g. 'kt,cpp,rs')" },
                    "max_results": { "type": "integer", "description": "Text mode: max matches (default 15, up to 500)" },
                    "offset": { "type": "integer", "description": "Text mode: skip first n matches (next page)" },
                    "count": { "type": "boolean", "description": "Text mode: matching lines per file, no hit text" },
                    "context": { "type": "integer", "description": "Text mode: context lines around each match (default 1)" },
                    "group": { "type": "boolean", "description": "Text mode: file name once, then matches under it" },
                    "all": { "type": "boolean", "description": "Text mode: also search md, txt and rst files" },
                    "case_sensitive": { "type": "boolean", "description": "Text mode: case-sensitive (default false)" },
                    "is_regex": { "type": "boolean", "description": "Text mode: treat query as regex (auto-detected otherwise)" }
                },
                "required": ["query"]
            }
        },
        // ── 3. scanner — code intelligence (8 actions) ───────────────────────
        {
            "name": "scanner",
            "description": "Code intelligence and navigation.\n\nActions and their params:\n• overview: signatures + line numbers for a file or folder. Params: path, files[], format, depth, match\n• tree: folder map with code-file counts. Params: path, depth, all\n• symbols: flat [KIND name lineN] list for one file. Params: path\n• graph: callers/callees of a symbol, file card, or workspace map. Params: symbol, depth, flow\n• context: smart code bundle — NL query finds relevant functions in one call. Params: query(required), paths, no_context\n• impact: what breaks if Symbol changes (transitive callers). Params: query(required), depth, limit, paths\n• find_similar: code doing the same thing as a symbol/snippet. Params: query(required), k, paths\n• unused: dead code finder — symbols with no callers. Params: paths, classes, limit\n\nGlobal params (all actions): action(required)",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["overview", "tree", "symbols", "graph", "context", "impact", "find_similar", "unused"],
                        "description": "Which scanner to run"
                    },
                    "query": { "type": "string", "description": "context/impact/find_similar: the query or symbol name. graph: also accepted as symbol name" },
                    "path": { "type": "string", "description": "overview/tree/symbols: file or folder name" },
                    "symbol": { "type": "string", "description": "graph: function, class, Class.method, file name, or directory" },
                    "files": { "type": "array", "items": { "type": "string" }, "description": "overview: list of files to inspect simultaneously" },
                    "format": { "type": "string", "description": "overview: 'text' (default) or 'json'" },
                    "depth": { "type": "integer", "description": "overview: folder depth for counts only. tree: levels (default 2, max 4). graph: hops (default 1, max 5). impact: max hops (default 5, max 10)" },
                    "match": { "type": "string", "description": "overview: keep only files whose path/class/function contains this word" },
                    "all": { "type": "boolean", "description": "tree: include dot-folders" },
                    "flow": { "type": "boolean", "description": "graph: draw UPSTREAM/TARGET/DOWNSTREAM trees" },
                    "paths": { "type": "string", "description": "context/impact/find_similar/unused: path scope" },
                    "no_context": { "type": "boolean", "description": "context: skip 1-hop callees (seed symbols only)" },
                    "limit": { "type": "integer", "description": "impact: max callers (default 100). unused: max symbols (default 50, max 500)" },
                    "k": { "type": "integer", "description": "find_similar: number of results (default 8, max 30)" },
                    "classes": { "type": "boolean", "description": "unused: also include class/struct symbols" }
                },
                "required": ["action"]
            }
        },
        // ── 4. file — edit + file system ops ────────────────────────────────
        {
            "name": "file",
            "description": "File editing and file system operations.\n\nActions and their params:\n• edit: THE single tool for all file edits. Mode is auto-detected from params:\n  - file + old + new → search-and-replace in one file (most common)\n  - patches=[{file,old,new},...] → multi-file edits in one call\n  - path + text with SEARCH/REPLACE blocks → multi-hunk all-or-nothing\n  - path as File#L10-20 + text → line-range edit (insert_before/insert_after/delete)\n  - path + text + mode='create' → create a new file (refuses if exists unless overwrite=true)\n  - path + text + mode='append' → append text to end of file (create=true makes it if missing)\n  Params: file, old, new, patches[], path, text, mode, start, end, insert_after, insert_before, delete, expect, replace_all, dry_run, show, overwrite, create\n• replace: project-wide find-and-replace refactoring. Params: old(required), new(required), path, types, dry_run\n• list: entries of a folder. Params: path\n• mkdir: create directory. Params: path(required)\n• rename: rename/move. Params: path(required), new_path(required)\n• delete: delete file/folder. Params: path(required)\n• copy: copy files/folders. Params: path(required), new_path(required)\n\nGlobal params (all actions): action (default: edit — omit action when editing)",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["edit", "replace", "list", "mkdir", "rename", "delete", "copy"],
                        "description": "File operation (default: edit — can be omitted for edits)"
                    },
                    "mode": { "type": "string", "enum": ["patch", "create", "append"], "description": "edit: patch (default, search-and-replace), create (new file), append (add to end)" },
                    "file": { "type": "string", "description": "edit: file name (e.g. Foo.kt). For line edits use path with #L range" },
                    "old": { "type": "string", "description": "edit: exact text to find. replace: text to search globally" },
                    "new": { "type": "string", "description": "edit/replace: replacement text" },
                    "patches": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": { "file": { "type": "string" }, "old": { "type": "string" }, "new": { "type": "string" } },
                            "required": ["file", "old", "new"]
                        },
                        "description": "edit: multi-file edits [{file, old, new}, ...]"
                    },
                    "path": { "type": "string", "description": "Target path. edit: file for SEARCH/REPLACE blocks or line edit (Foo.kt#L10-20). create/append/list/mkdir/rename/delete/copy: the path" },
                    "new_path": { "type": "string", "description": "rename/copy: destination path" },
                    "text": { "type": "string", "description": "edit: SEARCH/REPLACE block text, line content, or file content (create/append mode)" },
                    "start": { "type": "integer", "description": "edit line mode: first line" },
                    "end": { "type": "integer", "description": "edit line mode: last line" },
                    "insert_after": { "type": "boolean", "description": "edit line mode: insert after the named line" },
                    "insert_before": { "type": "boolean", "description": "edit line mode: insert before the named line" },
                    "delete": { "type": "boolean", "description": "edit line mode: delete the named lines" },
                    "expect": { "type": "string", "description": "edit line mode: refuse unless line contains this" },
                    "replace_all": { "type": "boolean", "description": "edit/replace: replace every match" },
                    "dry_run": { "type": "boolean", "description": "edit/replace: preview, write nothing" },
                    "show": { "type": "boolean", "description": "edit: return removed/added lines after applying" },
                    "overwrite": { "type": "boolean", "description": "edit create mode: allow replacing an existing file" },
                    "create": { "type": "boolean", "description": "edit append mode: create the file if missing" },
                    "types": { "type": "string", "description": "replace: comma-separated file extensions to restrict" }
                }
            }
        },
        // ── 5. vcs — version control (10 actions) ───────────────────────────
        {
            "name": "vcs",
            "description": "Version control: git operations, checkpoints, and publishing.\n\nActions and their params:\n• commit: commit changes locally. Params: message(required), branch, paths[]\n• status: branch + changed files (read only). No extra params\n• branch: local branches with their last commit. No extra params\n• history: last N commits compactly. Params: past\n• checkpoint: snapshot working tree before edits. Params: query (label or 'list')\n• diff: what changed since a checkpoint. Params: query (checkpoint#, 'HEAD', or git rev)\n• restore: roll back to a checkpoint (preview without yes=true). Params: query, yes\n• bootstrap: git init only (no staging/commit). Params: branch, gitignore\n• publish: first push to remote (preview; yes=true pushes). NEVER yes=true without user approval. Params: url(required), yes, name\n• purge: remove git entirely (preview; yes=true removes). IRREVERSIBLE. Params: yes, gitignore, gitattributes, gitmodules, extras, nested, all\n\nGlobal params (all actions): action(required)",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["commit", "status", "branch", "history", "checkpoint", "diff", "restore", "bootstrap", "publish", "purge"],
                        "description": "VCS operation to perform"
                    },
                    "message": { "type": "string", "description": "commit: commit message" },
                    "branch": { "type": "string", "description": "commit: target branch. bootstrap: initial branch name (default main)" },
                    "paths": { "type": "array", "items": { "type": "string" }, "description": "commit: only these paths" },
                    "past": { "type": "integer", "description": "history: how many commits (default 5, max 100)" },
                    "query": { "type": "string", "description": "checkpoint: label or 'list'. diff/restore: checkpoint#, 'HEAD', or git rev" },
                    "yes": { "type": "boolean", "description": "restore/publish/purge: apply (otherwise preview only). Ask user first" },
                    "url": { "type": "string", "description": "publish: remote URL (https://github.com/owner/repo.git or owner/repo)" },
                    "name": { "type": "string", "description": "publish: remote name (default origin)" },
                    "gitignore": { "type": "boolean", "description": "bootstrap: write .gitignore. purge: also remove .gitignore" },
                    "gitattributes": { "type": "boolean", "description": "purge: also remove .gitattributes" },
                    "gitmodules": { "type": "boolean", "description": "purge: also remove .gitmodules" },
                    "extras": { "type": "boolean", "description": "purge: also remove .git-blame-ignore-revs and .gitkeep" },
                    "nested": { "type": "boolean", "description": "purge: also remove nested repositories" },
                    "all": { "type": "boolean", "description": "purge: every optional removal above" }
                },
                "required": ["action"]
            }
        },
        // ── 6. build — build, check, test, release, exec (5 actions) ────────
        {
            "name": "build",
            "description": "Build, check, test, release and run commands.\n\nActions and their params:\n• build: build the project (Gradle/Cargo/npm/Python). Params: wait, sub (build/clean/status/stop/install)\n• check: fast type-check without building (tsc --noEmit or lint fallback). Params: timeout\n• test: run tests (one line when green, failures only when red). Params: query (filter by name), timeout\n• release: Android release bundle or web deploy. Params: wait\n• exec: run a shell command in the workspace sandbox. Params: command(required), timeout, out\n\nGlobal params (all actions): action (default: build)",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["build", "check", "test", "release", "exec"],
                        "description": "What to run (default: build)"
                    },
                    "sub": { "type": "string", "enum": ["build", "clean", "status", "stop", "install"], "description": "build: sub-action (default build)" },
                    "wait": { "type": "integer", "description": "build/release: seconds to wait before returning progress (default 20)" },
                    "timeout": { "type": "integer", "description": "check: seconds before tsc is killed (default 120). test: seconds before run is killed (default 600). exec: seconds (default 30)" },
                    "query": { "type": "string", "description": "test: only tests matching this name" },
                    "command": { "type": "string", "description": "exec: shell command to execute" },
                    "out": { "type": "string", "description": "exec: file to save complete output to" }
                }
            }
        },
        // ── 7. android (already consolidated — kept as-is) ──────────────────
        {
            "name": "android",
            "description": "Android ADB device bridge and device control. tap/swipe/longpress/type/keyevent/screenshot/batch act on the device and ALWAYS return a screenshot (image) plus one line mapping image pixels to device pixels (x device = x image * scale). tap accepts text/desc/id to find an element itself; ui_dump lists visible elements.\n\nAlso includes: debug (device log recorder — query=keywords records logcat for N seconds).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["devices", "connect_wifi", "install", "launch_app", "logcat", "crashes", "clear_logcat", "tap", "swipe", "longpress", "type", "keyevent", "screenshot", "ui_dump", "focus", "goto", "scenario", "batch", "debug"],
                        "description": "Android device command"
                    },
                    "package_name": { "type": "string", "description": "Application package ID (optional)" },
                    "lines": { "type": "integer", "description": "logcat/debug: line limit (default: 50/60)" },
                    "x": { "type": "integer", "description": "tap/longpress: X in device pixels (or image pixels with space=image)" },
                    "y": { "type": "integer", "description": "tap/longpress: Y" },
                    "x1": { "type": "integer", "description": "swipe: start X" },
                    "y1": { "type": "integer", "description": "swipe: start Y" },
                    "x2": { "type": "integer", "description": "swipe: end X" },
                    "y2": { "type": "integer", "description": "swipe: end Y" },
                    "text": { "type": "string", "description": "type: text to type. tap/longpress: element text" },
                    "desc": { "type": "string", "description": "tap/longpress: element content-description" },
                    "id": { "type": "string", "description": "tap/longpress: element resource-id" },
                    "index": { "type": "integer", "description": "tap/longpress: which match when several" },
                    "key": { "type": "string", "description": "keyevent: key code or name (BACK, HOME, ENTER, KEYCODE_..., 66)" },
                    "duration": { "type": "integer", "description": "swipe/longpress: duration ms" },
                    "wait": { "type": "integer", "description": "ms to wait after action before screenshot (default 600)" },
                    "scale": { "type": "number", "description": "image size fraction (0.1-1)" },
                    "space": { "type": "string", "enum": ["device", "image"], "description": "coordinate space" },
                    "grid": { "type": "boolean", "description": "overlay labelled grid + crosshair" },
                    "app": { "type": "string", "description": "require this package in foreground" },
                    "expect": { "type": "string", "description": "wait for this text on screen" },
                    "timeout": { "type": "integer", "description": "expect: max ms (default 5000)" },
                    "times": { "type": "integer", "description": "keyevent: repeat count" },
                    "fast": { "type": "boolean", "description": "keyevent: all presses in ONE adb call" },
                    "keys": { "type": "string", "description": "keyevent: key sequence in one call" },
                    "gap": { "type": "integer", "description": "keyevent: ms between presses" },
                    "nth": { "type": "integer", "description": "goto: pick nth match" },
                    "to": { "type": "string", "description": "scroll: until this text appears" },
                    "targets": { "type": "array", "items": { "type": "string" }, "description": "goto: labels to reach" },
                    "max": { "type": "integer", "description": "goto: max presses per target" },
                    "keep_going": { "type": "boolean", "description": "scenario: continue after failure" },
                    "no_ok": { "type": "boolean", "description": "goto: only focus, no OK" },
                    "list": { "type": "boolean", "description": "focus: list all focusable elements" },
                    "no_shot": { "type": "boolean", "description": "text answer instead of screenshot" },
                    "focus": { "type": "boolean", "description": "add focus line to screenshot" },
                    "device": { "type": "string", "description": "adb serial" },
                    "steps": { "type": "array", "items": { "type": "object" }, "description": "batch/scenario: step list" },
                    "json": { "type": "string", "description": "batch: steps JSON file path" },
                    "query": { "type": "string", "description": "debug: comma-separated keywords, or status/stop/clear" },
                    "raw": { "type": "boolean", "description": "debug: capture whole device log" },
                    "seconds": { "type": "integer", "description": "debug: recording window 10-60 (default 20)" },
                    "do": { "type": "string", "description": "debug: steps to run while recording" },
                    "level": { "type": "string", "description": "debug: minimum level V D I W E" },
                    "new": { "type": "boolean", "description": "debug: only lines since previous call" }
                },
                "required": ["action"]
            }
        },
        // ── 8. dev (standalone — simple) ────────────────────────────────────
        {
            "name": "dev",
            "description": "Run the project's dev server in the background. No query: start and return the URL. Also 'log', 'status', 'stop'. Output in .mysid/dev.log.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "start (default), log, status or stop" },
                    "port": { "type": "integer", "description": "Port to pass to the server" },
                    "lines": { "type": "integer", "description": "log: raw tail of this many lines" },
                    "wait": { "type": "integer", "description": "start: seconds to wait for URL (default 30)" }
                }
            }
        },
        // ── 9. doctor (already consolidated — kept as-is) ───────────────────
        {
            "name": "doctor",
            "description": "Project checks.\n\nActions and their params:\n• health: total size, largest folders/files. Params: path, top, depth\n• clean: delete node_modules (preview without yes=true). Params: path, yes, include_tools\n• compare: diff two folder trees. Params: a(required), b(required), max, brief, everything\n\nAlso: deps (no sub required) — npm packages imported but missing from package.json.\n\nGlobal params: sub(required unless deps=true), deps",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "sub": { "type": "string", "enum": ["compare", "health", "clean", "deps"], "description": "the check to run" },
                    "path": { "type": "string", "description": "health/clean: folder (default workspace)" },
                    "top": { "type": "integer", "description": "health: entries per list (default 5)" },
                    "yes": { "type": "boolean", "description": "clean: really delete. Ask user first" },
                    "include_tools": { "type": "boolean", "description": "clean: also .netlify/.aws-sam node_modules" },
                    "depth": { "type": "integer", "description": "health: sub-folder levels (default 1)" },
                    "a": { "type": "string", "description": "compare: old folder" },
                    "b": { "type": "string", "description": "compare: new folder" },
                    "max": { "type": "integer", "description": "compare: entries per group (default 25)" },
                    "brief": { "type": "boolean", "description": "compare: totals and verdict only" },
                    "everything": { "type": "boolean", "description": "compare: include generated folders" }
                },
                "required": ["sub"]
            }
        },
        // ── 10. workspace (2 actions) ───────────────────────────────────────
        {
            "name": "workspace",
            "description": "Workspace management.\n\nActions and their params:\n• get: retrieve current workspace root, source_root, and how it was chosen. Run this first in a new session. Params: verbose\n• set: pin a project path for this session. Params: path(required), alias, replace_alias, verbose\n\nAlso accepts: skill (workflow guides), new (scaffold a project), convert (React→Flutter)\nPass these as action with their own params.\n\nGlobal params: action (default: get)",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["get", "set", "skill", "new", "convert"],
                        "description": "Workspace operation (default: get)"
                    },
                    "path": { "type": "string", "description": "set: absolute path or alias. convert: not used here" },
                    "alias": { "type": "string", "description": "set: alias to register" },
                    "replace_alias": { "type": "boolean", "description": "set: move alias even if it names another folder" },
                    "verbose": { "type": "boolean", "description": "get/set: also return aliases, quick_commands, tool list" },
                    "query": { "type": "string", "description": "skill: name (base/android/react), 'install', or empty to list. new: '<stack> <name>' e.g. 'react my-app'" },
                    "dir": { "type": "string", "description": "new: folder to create project in" },
                    "template": { "type": "string", "description": "new: react template (react-ts, react, react-swc-ts, react-swc)" },
                    "source": { "type": "string", "description": "convert: React project folder" },
                    "dest": { "type": "string", "description": "convert: Flutter project folder" },
                    "dry_run": { "type": "boolean", "description": "convert: report only, write nothing" },
                    "analyze": { "type": "boolean", "description": "convert: run dart analyze" },
                    "notes": { "type": "boolean", "description": "convert: list constructs needing stand-ins" }
                }
            }
        }
    ])
}

/// Compact tool registry for embedding in get_workspace / set_workspace responses.
/// Each entry: { name, hint, actions } — one line per tool so an LLM can pick the right one
/// without loading all schemas.
pub(crate) fn get_tool_registry() -> Value {
    json!([
        { "name": "read",      "hint": "file/symbol source; File#L10-50 for a slice" },
        { "name": "search",    "hint": "text/regex grep; k=N for semantic top-k" },
        { "name": "scanner",   "hint": "code intel", "actions": "overview|tree|symbols|graph|context|impact|find_similar|unused" },
        { "name": "file",      "hint": "file ops",   "actions": "edit(mode=patch|create|append)|replace|list|mkdir|rename|delete|copy" },
        { "name": "vcs",       "hint": "git ops",    "actions": "commit|status|branch|history|checkpoint|diff|restore|bootstrap|publish|purge" },
        { "name": "build",     "hint": "build/test",  "actions": "build|check|test|release|exec" },
        { "name": "android",   "hint": "device control + debug", "actions": "devices|tap|swipe|keyevent|screenshot|goto|scenario|debug|..." },
        { "name": "dev",       "hint": "dev server: start → URL; query=log|status|stop" },
        { "name": "doctor",    "hint": "project checks", "actions": "health|clean|compare|deps" },
        { "name": "workspace", "hint": "session workspace", "actions": "get|set|skill|new|convert" }
    ])
}
