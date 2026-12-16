//! The one table from command name to handler, shared by the command line and the MCP server.

use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::cli::output::*;
use crate::cli::suggest::*;
use crate::help::*;
use crate::tools;
use crate::tools::workspace::WorkspaceManager;

/// Every command name `mysid` accepts (aliases included): the source for "did you mean" hints.
pub(crate) const KNOWN_COMMANDS: &[&str] = &[
    // Consolidated MCP group tools
    "scanner", "workspace",
    // Legacy / CLI aliases (all still work)
    "read", "peek", "search", "graph", "patch", "patch_batch", "replace", "edit", "create_file", "write", "append",
    "list_dir", "ls", "dir", "listdir", "mkdir", "rename", "mv", "delete", "rm", "file", "exec", "run",
    "lint", "check", "symbols", "overview", "signatures", "build", "release", "aab", "install",
    "apply", "list", "commit", "history", "checkpoint", "diff", "restore", "skill", "new", "debug", "dev", "deps", "test", "status", "branch", "copy", "cp", "publish", "bootstrap", "doctor", "health", "clean", "tree", "init", "vcs", "git", "purge", "msvc", "cl", "emsdk", "wasm", "android", "convert", "devices", "wifi", "connect_wifi", "inspect_symbol", "set", "set_workspace", "setworkspace", "start", "stop",
    "get_workspace", "getworkspace", "help", "semantic_search", "index",
    "context", "impact", "find_similar", "unused",
];

/// A boolean option given as `true` or as a string other than `false` (the command line passes strings).
fn flag(params: &Value, key: &str) -> bool {
    match params.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty() && s != "false",
        _ => false,
    }
}

/// What `verbose=true` adds to set_workspace / get_workspace: the alias list, the command map, the tool list and the
/// top-level entries. Left out by default: it is the same on every call.
fn workspace_extras(reply: &mut Value, root: &str, known: std::collections::HashMap<String, String>) {
    let list_raw = tools::file::execute_list_dir(&json!({ "workspace_root": root, "max_depth": 1 }), Some(root));
    let entries = serde_json::from_str::<Value>(&list_raw).ok().and_then(|v| v.get("entries").cloned()).unwrap_or_else(|| json!([]));
    reply["known_workspaces"] = json!(known);
    reply["quick_commands"] = tools::scanner::orient::quick_commands(Path::new(root));
    reply["tools"] = crate::mcp::tool_list::get_tool_registry();
    reply["entries"] = entries;
}

pub(crate) fn dispatch_method(method: &str, params: &Value, default_root: Option<&str>, workspace_mgr: &Arc<Mutex<WorkspaceManager>>) -> String {
    if params.get("help").and_then(|v| v.as_bool()).unwrap_or(false) {
        if let Some(help_text) = get_tool_help(method) {
            return help_text.to_string();
        }
    }
    if method == "help" {
        if let Some(tool) = params.get("tool").and_then(|v| v.as_str()) {
            if let Some(help_text) = get_tool_help(tool) {
                return help_text.to_string();
            }
        }
        return get_root_help().to_string();
    }

    // ── Consolidated group dispatchers (MCP tools/list advertises these) ────
    // Extract `action` from params for group tools and re-dispatch to the existing handler.
    let action_str = params.get("action").and_then(|v| v.as_str()).unwrap_or("").to_string();
    match method {
        // ── scanner group ────────────────────────────────────────────────
        "scanner" => {
            return match action_str.as_str() {
                "overview" => shorten_paths(tools::scanner::overview::execute_overview(params, default_root), params, default_root),
                "tree" => tools::scanner::orient::execute_tree(params, default_root),
                "symbols" => tools::scanner::symbols::execute_symbols(params, default_root),
                "graph" => shorten_paths(tools::graph::execute_graph(params, default_root), params, default_root),
                "context" => tools::scanner::context::execute_context(params, default_root),
                "impact" => tools::scanner::impact::execute_impact(params, default_root),
                "find_similar" => tools::scanner::find_similar::execute_find_similar(params, default_root),
                "unused" => tools::scanner::unused::execute_unused(params, default_root),
                "" => json!({ "success": false, "error": "scanner needs action: overview|tree|symbols|graph|context|impact|find_similar|unused" }).to_string(),
                other => json!({ "success": false, "error": format!("unknown scanner action '{}': use overview|tree|symbols|graph|context|impact|find_similar|unused", other) }).to_string(),
            };
        }
        // ── workspace group ──────────────────────────────────────────────
        "workspace" => {
            return match action_str.as_str() {
                "set" => dispatch_method("set_workspace", params, default_root, workspace_mgr),
                "" | "get" => dispatch_method("get_workspace", params, default_root, workspace_mgr),
                "skill" => tools::skill::execute_skill(params, default_root),
                "new" => tools::scaffold::execute_new(params, default_root),
                "convert" => tools::convert::execute_convert(params, default_root),
                other => json!({ "success": false, "error": format!("unknown workspace action '{}': use get|set|skill|new|convert", other) }).to_string(),
            };
        }
        _ => {}
    }

    match method {
        // ── Session management ────────────────────────────────────────────────
        "set_workspace" | "setworkspace" | "set" => {
            let mut path_val = params
                .get("path")
                .or_else(|| params.get("workspace"))
                .or_else(|| params.get("name"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            // `mysid set --all .` : the value-less flag took the folder; give it back.
            if let Some(Value::String(s)) = params.get("all") {
                if path_val.is_empty() && !s.is_empty() && s != "true" && s != "false" {
                    path_val = s.trim().to_string();
                }
            }

            let alias = params.get("alias").and_then(|v| v.as_str());
            let replace_alias = flag(params, "replace_alias");
            let verbose = flag(params, "verbose");

            if path_val.is_empty() {
                json!({
                    "success": false,
                    "error": "set needs a folder: mysid set <path>  (or a name from the registry)"
                })
                .to_string()
            } else {
                let mut mgr = workspace_mgr.lock().unwrap();
                mgr.notes.clear();
                match mgr.switch_workspace_with(&path_val, alias, replace_alias) {
                    Ok(resolved_path) => {
                        let known = mgr.get_known_workspaces();
                        let notes = std::mem::take(&mut mgr.notes);
                        drop(mgr);

                        // Per-project scratch dir for logs (build.log); best effort.
                        let _ = tools::build::log::ensure_dir(Path::new(&resolved_path));

                        // Auto git-init: ensure a local repo exists so the LLM can commit
                        // after edits without a separate bootstrap step. Safe no-op when
                        // a repo is already present; refuses in home/root dirs.
                        let mut git_notes: Vec<String> = Vec::new();
                        match tools::vcs::ensure_repo(Path::new(&resolved_path)) {
                            Ok(Some(msg)) => git_notes.push(msg),
                            Ok(None) => {}
                            Err(_) => {} // not a safe place to init; silently skip
                        }

                        // Kick off background symbol + semantic indexing so it's ready by the
                        // time the LLM asks its first question. Fire-and-forget; never blocks.
                        {
                            let rp = resolved_path.clone();
                            std::thread::spawn(move || {
                                let root = Path::new(&rp);
                                let idx = crate::index::Index::open(root);
                                // Symbol index (fast, always runs)
                                let _ = idx.refresh(root);
                                // Semantic index (only compiled with --features semantic)
                                #[cfg(feature = "semantic")]
                                { let _ = idx.index_semantic(root); }
                            });
                        }

                        let show_all = matches!(params.get("all"), Some(Value::Bool(true))) || matches!(params.get("all"), Some(Value::String(s)) if !s.is_empty() && s != "false");
                        let summary = tools::scanner::orient::workspace_map(Path::new(&resolved_path), show_all);
                        let mut all_notes = notes;
                        all_notes.extend(git_notes);
                        let notes_text: String = all_notes.iter().map(|n| format!("NOTE: {}\n", n)).collect();
                        let mut reply = json!({
                            "success": true,
                            "workspace": resolved_path,
                            "output": format!(
                                "Workspace set to '{}' (for this session's commands; the alias list is shared with other sessions)\n{}{}",
                                resolved_path, notes_text, summary
                            ),
                            "source_root": tools::scanner::orient::source_root_of(Path::new(&resolved_path)),
                        });
                        if !all_notes.is_empty() {
                            reply["notes"] = json!(all_notes);
                        }
                        if verbose {
                            workspace_extras(&mut reply, &resolved_path, known);
                        }
                        reply.to_string()
                    }
                    Err(e) => {
                        let known = mgr.get_known_workspaces();
                        json!({
                            "success": false,
                            "error": e,
                            "known_workspaces": known
                        })
                        .to_string()
                    }
                }
            }
        }

        "get_workspace" | "getworkspace" => {
            let verbose = flag(params, "verbose");
            let mgr = workspace_mgr.lock().unwrap();
            let current = mgr.get_current().or_else(|| default_root.map(|s| s.to_string()));
            let known = mgr.get_known_workspaces();
            let resolved_from = mgr.resolved_from;
            drop(mgr);

            let source_root = current.as_deref().map(|r| {
                tools::scanner::orient::source_root_of(Path::new(r))
            });
            let summary = match current.as_deref() {
                Some(root) => tools::scanner::orient::workspace_map(Path::new(root), false),
                None => String::new(),
            };
            let output = format!(
                "workspace: {}
chosen from: {}
{}",
                current.as_deref().unwrap_or("(none)"),
                resolved_from.unwrap_or("MCP session or set_workspace"),
                summary
            );
            let mut reply = json!({
                "success": true,
                "workspace": current,
                "output": output,
                "resolved_from": resolved_from,
                "source_root": source_root,
            });
            if verbose {
                match current.as_deref() {
                    Some(root) => workspace_extras(&mut reply, root, known),
                    None => reply["known_workspaces"] = json!(known),
                }
            }
            reply.to_string()
        }

        // ── File / project tools ──────────────────────────────────────────────
        "help" => get_root_help().to_string(),
        "search" | "semantic_search" => shorten_paths(tools::scanner::search::execute_search(params, default_root), params, default_root),
        "read" | "peek" => shorten_paths(tools::scanner::read::execute_read(params, default_root), params, default_root),
        "graph" => shorten_paths(tools::graph::execute_graph(params, default_root), params, default_root),
        "patch" | "patch_batch" => tools::file::execute_patch(params, default_root),
        "replace" => tools::file::execute_replace(params, default_root),
        "create_file" => tools::file::execute_create_file(params, default_root),
        "write" => tools::file::execute_write(params, default_root),
        "append" => tools::file::execute_append(params, default_root),
        "edit" => tools::file::execute_patch(params, default_root),
        "list" | "list_dir" | "ls" | "dir" | "listdir" => tools::file::execute_list_dir(params, default_root),
        "mkdir" => tools::file::execute_mkdir(params, default_root),
        "rename" | "mv" => tools::file::execute_rename(params, default_root),
        "delete" | "rm" => tools::file::execute_delete(params, default_root),
        "file" => {
            // Consolidated file group: action selects the operation, default is edit
            let mode = params.get("mode").and_then(|v| v.as_str()).unwrap_or("patch");
            match action_str.as_str() {
                // edit: auto-detect from mode param (patch/create/append)
                "" | "edit" => {
                    return match mode {
                        "create" => tools::file::execute_write(params, default_root),
                        "append" => tools::file::execute_append(params, default_root),
                        _ => tools::file::execute_patch(params, default_root), // "patch" or default
                    };
                }
                // Legacy action names still work
                "patch" => return tools::file::execute_patch(params, default_root),
                "write" => return tools::file::execute_write(params, default_root),
                "append" => return tools::file::execute_append(params, default_root),
                "replace" => return tools::file::execute_replace(params, default_root),
                "list" => return tools::file::execute_list_dir(params, default_root),
                "mkdir" => return tools::file::execute_mkdir(params, default_root),
                "rename" => return tools::file::execute_rename(params, default_root),
                "delete" => return tools::file::execute_delete(params, default_root),
                "copy" => return tools::file::execute_copy(params, default_root),
                "new" => return tools::file::execute_create_file(params, default_root),
                _ => tools::file::execute_file(params, default_root),
            }
        }
        "exec" | "run" => tools::build::exec::execute_exec(params, default_root),
        "lint" => tools::build::lint::execute_lint(params, default_root),
        "check" => tools::build::check::execute_check(params, default_root),
        "symbols" => tools::scanner::symbols::execute_symbols(params, default_root),
        "overview" | "signatures" => shorten_paths(tools::scanner::overview::execute_overview(params, default_root), params, default_root),
        "build" => {
            // Consolidated build group: action selects the sub-tool
            match action_str.as_str() {
                "check" => return tools::build::check::execute_check(params, default_root),
                "test" => return tools::test_run::execute_test(params, default_root),
                "release" => return tools::build::execute_release(params, default_root),
                "exec" => return tools::build::exec::execute_exec(params, default_root),
                // "build" or empty or legacy sub-actions (status/stop/clean/install) go to execute_build
                _ => tools::build::execute_build(params, default_root),
            }
        }
        "release" | "aab" => tools::build::execute_release(params, default_root),
        "install" => tools::build::execute_install(params, default_root),
        "debug" => tools::build::debug::execute_debug(params, default_root),
        "dev" => tools::dev::execute_dev(params, default_root),
        "test" => tools::test_run::execute_test(params, default_root),
        // Version control: one registry (tools/vcs) maps bootstrap, commit, status, branch, history, publish,
        // checkpoint, diff and restore to their handlers, and adds the next-step hint for the state they leave.
        name if tools::vcs::find(name).is_some() => {
            let out = tools::vcs::dispatch(name, params, default_root).unwrap_or_default();
            if name == "diff" { shorten_paths(out, params, default_root) } else { out }
        }
        "vcs" => {
            // Consolidated VCS group: action selects the sub-command
            if !action_str.is_empty() {
                if let Some(out) = tools::vcs::dispatch(&action_str, params, default_root) {
                    return if action_str == "diff" { shorten_paths(out, params, default_root) } else { out };
                }
                return json!({ "success": false, "error": format!("unknown vcs action '{}': use commit|status|branch|history|checkpoint|diff|restore|bootstrap|publish|purge", action_str) }).to_string();
            }
            json!({ "success": true, "output": tools::vcs::overview() }).to_string()
        }
        "copy" | "cp" => tools::file::execute_copy(params, default_root),
        "convert" => tools::convert::execute_convert(params, default_root),
        "deps" => tools::deps::execute_deps(params, default_root),
        "doctor" => {
            // deps is folded into the doctor group tool
            if params.get("sub").and_then(|v| v.as_str()) == Some("deps") {
                return tools::deps::execute_deps(params, default_root);
            }
            tools::doctor::execute_doctor(params, default_root)
        }
        "clean" => {
            let mut p = params.clone();
            p["sub"] = json!("clean");
            tools::doctor::execute_doctor(&p, default_root)
        }
        "health" => {
            let mut p = params.clone();
            p["sub"] = json!("health");
            tools::doctor::execute_doctor(&p, default_root)
        }
        "tree" => tools::scanner::orient::execute_tree(params, default_root),
        "context" => tools::scanner::context::execute_context(params, default_root),
        "impact" => tools::scanner::impact::execute_impact(params, default_root),
        "find_similar" => tools::scanner::find_similar::execute_find_similar(params, default_root),
        "unused" => tools::scanner::unused::execute_unused(params, default_root),
        #[cfg(feature = "semantic")]
        "index" => {
            let root_str = match crate::tools::workspace::resolve_root(params, "project_path", default_root) {
                Ok(p) => p,
                Err(e) => return e,
            };
            let root = Path::new(&root_str);
            let index = crate::index::Index::open(root);
            match index.index_semantic(root) {
                Ok((embedded, skipped)) => format!("Semantic index updated: {} embedded, {} already up to date.", embedded, skipped),
                Err(e) => format!("ERROR: {}", e),
            }
        }
        "skill" => tools::skill::execute_skill(params, default_root),
        "new" => tools::scaffold::execute_new(params, default_root),
        "apply" => tools::file::execute_apply(params, default_root),

        "android" => {
            // debug action is folded into the android group tool
            if action_str == "debug" {
                return tools::build::debug::execute_debug(params, default_root);
            }
            tools::android::execute_android(params, default_root)
        }
        "devices" => {
            let mut p = params.clone();
            if let Some(obj) = p.as_object_mut() {
                obj.insert("action".to_string(), json!("devices"));
            }
            tools::android::execute_android(&p, default_root)
        }
        "wifi" | "connect_wifi" => {
            let mut p = params.clone();
            if let Some(obj) = p.as_object_mut() {
                obj.insert("action".to_string(), json!("connect_wifi"));
            }
            tools::android::execute_android(&p, default_root)
        }
        "inspect_symbol" => shorten_paths(tools::scanner::read::execute_read(params, default_root), params, default_root),
        _ => {
            let hint = suggest_commands(method);
            let did_you_mean = if hint.is_empty() { String::new() } else { format!(" Did you mean: {}?", hint.join(", ")) };
            format!("ERROR: No such command: '{}'.{} Run 'mysid help' for all commands.", method, did_you_mean)
        }
    }
}
