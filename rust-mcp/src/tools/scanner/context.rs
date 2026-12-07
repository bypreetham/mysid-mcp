//! `context` tool: given a task description, automatically gather the most relevant code
//! snippets into a single compact bundle — replacing 5-10 `read`/`search` round-trips.
//!
//! Strategy:
//!   1. Semantic search (if feature enabled) OR text search for top-k seeds.
//!   2. For each seed, pull 1-hop callees (what it depends on) to include key helpers.
//!   3. Read and inline the actual source for every selected symbol.
//!   4. Deduplicate, cap total lines, sort by file.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde_json::Value;

use crate::index::dao::{EdgeDao, SymbolDao};
use crate::index::model::{Located, SymbolId};
use crate::index::Index;
use crate::tools::workspace::resolve_root;

/// Total source lines included before we stop adding more symbols.
const MAX_LINES: usize = 600;
/// Top seeds from semantic/text search.
const SEED_K: usize = 8;

pub fn execute_context(params: &Value, default_root: Option<&str>) -> String {
    let root_str = match resolve_root(params, "project_path", default_root) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let root = Path::new(&root_str);
    if !root.exists() {
        return format!("ERROR: Project directory does not exist: {}", root_str);
    }

    let task = match params.get("query").and_then(|v| v.as_str()) {
        Some(q) if !q.trim().is_empty() => q.trim().to_string(),
        _ => return "ERROR: context() requires a 'query' describing the task.".to_string(),
    };
    let path_scope = params.get("paths").and_then(|v| v.as_str()).unwrap_or("");
    let no_callers = params.get("no_context").and_then(|v| v.as_bool()).unwrap_or(false);

    let index = Index::open(root);

    // ── Step 1: find seed symbols ─────────────────────────────────────────────
    let seeds: Vec<Located> = find_seeds(&index, root, &task, SEED_K, path_scope);
    if seeds.is_empty() {
        return format!("No relevant code found for: {}\nTry a more specific term or check the workspace is indexed.", task);
    }

    let conn = index.conn();
    let edges = EdgeDao::new(conn);
    let symbols = SymbolDao::new(conn);

    // ── Step 2: 1-hop callees of seeds (direct dependencies) ─────────────────
    let seed_ids: Vec<SymbolId> = seeds.iter().map(|s| s.symbol.id).collect();
    let seed_set: HashSet<SymbolId> = seed_ids.iter().copied().collect();

    let mut extra_ids: HashSet<SymbolId> = HashSet::new();
    if !no_callers {
        if let Ok(callee_edges) = edges.callees_of(&seed_ids) {
            for e in callee_edges {
                if !seed_set.contains(&e.to) {
                    extra_ids.insert(e.to);
                }
            }
        }
    }

    // Fetch extra symbols, sort by relevance (seeds first, then extras).
    let extra_ids: Vec<SymbolId> = extra_ids.into_iter().collect();
    let extras = symbols.located_by_ids(&extra_ids).unwrap_or_default();

    // ── Step 3: read source for each symbol, cap at MAX_LINES ─────────────────
    let mut selected: Vec<(&Located, String, bool)> = Vec::new(); // (sym, body, is_seed)
    let mut total_lines = 0usize;

    // Seeds first (guaranteed in).
    for sym in &seeds {
        let body = read_body(root, sym);
        let lc = body.lines().count();
        total_lines += lc;
        selected.push((sym, body, true));
    }

    // Extras fill remaining budget.
    for sym in &extras {
        if total_lines >= MAX_LINES { break; }
        let body = read_body(root, sym);
        let lc = body.lines().count();
        if total_lines + lc > MAX_LINES + 100 { continue; } // skip very large helpers
        total_lines += lc;
        selected.push((sym, body, false));
    }

    // ── Step 4: format as a code bundle ───────────────────────────────────────
    // Group by file, sort file by path.
    let mut by_file: HashMap<&str, Vec<(&Located, &str, bool)>> = HashMap::new();
    for (sym, body, seed) in &selected {
        by_file.entry(sym.path.as_str()).or_default().push((sym, body.as_str(), *seed));
    }
    let mut files: Vec<&str> = by_file.keys().copied().collect();
    files.sort();

    let mut out = format!("// Context bundle for: {}\n// {} symbol(s), ~{} lines\n\n", task, selected.len(), total_lines);

    for file in files {
        let entries = &by_file[file];
        out.push_str(&format!("// ── {} ──────────────────────────────────────\n", file));
        // Sort entries by start line within the file.
        let mut sorted = entries.clone();
        sorted.sort_by_key(|(s, _, _)| s.symbol.start_line);

        for (sym, body, _is_seed) in sorted {
            let qualifier = match &sym.symbol.owner {
                Some(o) => format!("{}.{}", o, sym.symbol.name),
                None => sym.symbol.name.clone(),
            };
            out.push_str(&format!("// L{}-L{}  {} ({})\n", sym.symbol.start_line, sym.symbol.end_line, qualifier, sym.symbol.kind.as_str()));
            out.push_str(body);
            if !body.ends_with('\n') { out.push('\n'); }
            out.push('\n');
        }
    }

    out.push_str(&format!("// ── end of context bundle ({} lines) ──────────\n", total_lines));
    if total_lines >= MAX_LINES {
        out.push_str(&format!("// (capped at ~{} lines; pass no_context=true to skip callees, or scope with paths=)\n", MAX_LINES));
    }
    out
}

// ── helpers ───────────────────────────────────────────────────────────────────

fn find_seeds(index: &Index, root: &Path, task: &str, k: usize, path_scope: &str) -> Vec<Located> {
    #[cfg(feature = "semantic")]
    {
        use crate::index::embed;
        let conn = index.conn();
        // Warm the index silently.
        let _ = embed::refresh_embeddings(conn, root);
        if let Ok(hits) = embed::semantic_query(conn, task, k * 2) {
            let mut located: Vec<Located> = hits.into_iter().map(|h| {
                Located {
                    symbol: crate::index::model::Symbol {
                        id: h.symbol_id,
                        file_id: 0, // not needed here
                        name: h.name,
                        kind: crate::index::model::SymbolKind::parse(&h.kind),
                        detail: h.detail,
                        owner: if h.owner.is_empty() { None } else { Some(h.owner) },
                        start_line: h.start_line as u32,
                        end_line: h.end_line as u32,
                        has_body: true,
                    },
                    path: h.path,
                }
            }).collect();
            apply_scope(&mut located, path_scope);
            located.truncate(k);
            if !located.is_empty() { return located; }
        }
    }

    // Fallback: use the existing candidates() text search.
    let mut found = index.candidates(task).unwrap_or_default();
    apply_scope(&mut found, path_scope);
    found.truncate(k);
    found
}

fn apply_scope(syms: &mut Vec<Located>, scope: &str) {
    if scope.is_empty() { return; }
    let scopes: Vec<&str> = scope.split(',').map(str::trim).collect();
    syms.retain(|l| scopes.iter().any(|s| l.path.starts_with(s) || l.path.contains(s)));
}

fn read_body(root: &Path, sym: &Located) -> String {
    let abs = root.join(&sym.path);
    let Ok(content) = std::fs::read_to_string(&abs) else { return String::new() };
    let lines: Vec<&str> = content.lines().collect();
    let lo = (sym.symbol.start_line as usize).saturating_sub(1);
    let hi = (sym.symbol.end_line as usize).min(lines.len());
    if lo >= hi { return String::new(); }
    lines[lo..hi].join("\n")
}
