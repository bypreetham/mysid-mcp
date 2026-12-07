//! `unused` tool: symbols defined but never called (dead code finder).
//! Pure SQL over the existing edges table — no new indexing needed.

use serde_json::Value;

use crate::index::Index;
use crate::tools::workspace::resolve_root;

/// Kinds that are legitimately "unreferenced" in the call graph but aren't dead code.
/// Classes and interfaces are instantiated/implemented, not "called"; constructors may be
/// called only from tests or the framework. We show them but mark them separately.
const ENTRY_NAMES: &[&str] = &[
    "main", "Main",
    // common framework entry points
    "onCreate", "onStart", "onResume", "onPause", "onStop", "onDestroy",
    "onCreateView", "onViewCreated", "onAttach", "onDetach",
    "setup", "teardown", "setUp", "tearDown",
    "beforeEach", "afterEach", "beforeAll", "afterAll",
    "configure", "initialize", "init",
];

pub fn execute_unused(params: &Value, default_root: Option<&str>) -> String {
    let root_str = match resolve_root(params, "project_path", default_root) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let root = std::path::Path::new(&root_str);
    if !root.exists() {
        return format!("ERROR: Project directory does not exist: {}", root_str);
    }

    let path_scope = params.get("paths").and_then(|v| v.as_str()).unwrap_or("");
    let show_classes = params.get("classes").and_then(|v| v.as_bool()).unwrap_or(false);
    let limit = params.get("limit").and_then(|v| v.as_u64()).unwrap_or(50).clamp(1, 500) as usize;

    let index = Index::open(root);
    let conn = index.conn();

    // Symbols with no incoming edges (never called/referenced by another indexed symbol).
    // LEFT JOIN edges … WHERE to_id IS NULL finds the unreferenced set.
    let sql = if show_classes {
        "SELECT s.name, s.kind, s.detail, s.owner, s.start_line, s.end_line, f.path
         FROM symbols s
         JOIN files f ON f.id = s.file_id
         LEFT JOIN edges e ON e.to_id = s.id
         WHERE e.to_id IS NULL
           AND s.body = 1
         ORDER BY f.path, s.start_line
         LIMIT ?1"
    } else {
        "SELECT s.name, s.kind, s.detail, s.owner, s.start_line, s.end_line, f.path
         FROM symbols s
         JOIN files f ON f.id = s.file_id
         LEFT JOIN edges e ON e.to_id = s.id
         WHERE e.to_id IS NULL
           AND s.body = 1
           AND s.kind != 'class'
         ORDER BY f.path, s.start_line
         LIMIT ?1"
    };

    let mut stmt = match conn.prepare(sql) {
        Ok(s) => s,
        Err(e) => return format!("ERROR: {}", e),
    };

    struct Row { name: String, kind: String, detail: String, owner: String, start: i64, end: i64, path: String }

    let rows: Vec<Row> = match stmt.query_map(rusqlite::params![limit as i64], |r| {
        Ok(Row {
            name:   r.get(0)?,
            kind:   r.get(1)?,
            detail: r.get(2)?,
            owner:  r.get(3)?,
            start:  r.get(4)?,
            end:    r.get(5)?,
            path:   r.get(6)?,
        })
    }) {
        Ok(iter) => iter.filter_map(|r| r.ok()).collect(),
        Err(e) => return format!("ERROR: {}", e),
    };

    // Filter by path scope
    let rows: Vec<Row> = if path_scope.is_empty() {
        rows
    } else {
        let scopes: Vec<&str> = path_scope.split(',').map(str::trim).collect();
        rows.into_iter()
            .filter(|r| scopes.iter().any(|s| r.path.starts_with(s) || r.path.contains(s)))
            .collect()
    };

    if rows.is_empty() {
        return "No unused symbols found. (Only symbols with bodies and no incoming call edges are shown.)".to_string();
    }

    let mut out = format!("Unused symbols ({} shown):\n\n", rows.len());
    let mut cur_file = String::new();
    for r in &rows {
        if r.path != cur_file {
            out.push_str(&format!("{}:\n", r.path));
            cur_file = r.path.clone();
        }
        let qualifier = if r.owner.is_empty() { r.name.clone() } else { format!("{}.{}", r.owner, r.name) };
        let entry_hint = if ENTRY_NAMES.contains(&r.name.as_str()) { "  [entry point?]" } else { "" };
        let detail_part = if r.detail.is_empty() || r.detail == r.kind { String::new() } else { format!("  — {}", r.detail) };
        out.push_str(&format!("  L{}-L{}  {}  ({}){}{}\n", r.start, r.end, qualifier, r.kind, detail_part, entry_hint));
    }
    out.push_str("\nNote: symbols called only from test files or via reflection may appear here.");
    out
}
