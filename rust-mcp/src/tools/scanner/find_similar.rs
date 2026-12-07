//! `find_similar` tool: find code that does the same thing as a named symbol or a snippet.
//! With `--features semantic`: uses BGE-small embeddings for true semantic similarity.
//! Without: falls back to fuzzy name matching via the existing index.

use serde_json::Value;

use crate::index::Index;
use crate::tools::workspace::resolve_root;

pub fn execute_find_similar(params: &Value, default_root: Option<&str>) -> String {
    let root_str = match resolve_root(params, "project_path", default_root) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let root = std::path::Path::new(&root_str);
    if !root.exists() {
        return format!("ERROR: Project directory does not exist: {}", root_str);
    }

    let query = match params.get("query").and_then(|v| v.as_str()) {
        Some(q) if !q.trim().is_empty() => q.trim().to_string(),
        _ => return "ERROR: find_similar() requires a 'query' (symbol name or code snippet).".to_string(),
    };
    let k = params.get("k").and_then(|v| v.as_u64()).unwrap_or(8).clamp(1, 30) as usize;
    let path_scope = params.get("paths").and_then(|v| v.as_str()).unwrap_or("");

    #[cfg(feature = "semantic")]
    return semantic_similar(root, &query, k, path_scope);

    #[cfg(not(feature = "semantic"))]
    return fallback_similar(root, &query, k, path_scope);
}

// ── semantic path ─────────────────────────────────────────────────────────────

#[cfg(feature = "semantic")]
fn semantic_similar(root: &std::path::Path, query: &str, k: usize, path_scope: &str) -> String {
    use crate::index::embed;

    let index = Index::open(root);
    let conn = index.conn();

    // Refresh embeddings (incremental).
    if let Err(e) = embed::refresh_embeddings(conn, root) {
        return format!("ERROR building semantic index: {}", e);
    }

    // If query looks like a symbol name, try to find its stored embedding first
    // so the query vector is "code-flavoured" rather than "NL-flavoured".
    let effective_query = resolve_symbol_text(conn, root, query).unwrap_or_else(|| query.to_string());

    let mut hits = match embed::semantic_query(conn, &effective_query, k + 5) {
        Ok(h) => h,
        Err(e) => return format!("ERROR: {}", e),
    };

    // Exclude exact name match (the seed itself).
    let query_lower = query.to_lowercase();
    hits.retain(|h| h.name.to_lowercase() != query_lower);

    // Filter by path scope.
    if !path_scope.is_empty() {
        let scopes: Vec<&str> = path_scope.split(',').map(str::trim).collect();
        hits.retain(|h| scopes.iter().any(|s| h.path.starts_with(s) || h.path.contains(s)));
    }
    hits.truncate(k);

    if hits.is_empty() {
        return format!("No similar code found for '{}'.", query);
    }

    let mut out = format!("Code similar to '{}':\n\n", query);
    for hit in &hits {
        let qualifier = if hit.owner.is_empty() {
            hit.name.clone()
        } else {
            format!("{}.{}", hit.owner, hit.name)
        };
        out.push_str(&format!(
            "  {}:L{}-L{}  {}  ({})  score={:.3}\n",
            hit.path, hit.start_line, hit.end_line, qualifier, hit.kind, hit.score
        ));
        if !hit.detail.is_empty() && hit.detail != hit.kind {
            out.push_str(&format!("    {}\n", hit.detail));
        }
    }
    out.push_str(&format!("\n{} result(s). Pass k=N for more.", hits.len()));
    out
}

/// If `query` matches a known symbol, return the text that was embedded for it
/// (name + signature). Otherwise return None so the raw query string is used.
#[cfg(feature = "semantic")]
fn resolve_symbol_text(conn: &rusqlite::Connection, root: &std::path::Path, query: &str) -> Option<String> {
    let lower = query.to_lowercase();
    // Quick lookup by name.
    let row: Option<(String, String, String, String, i64, i64, String)> = conn
        .query_row(
            "SELECT s.name, s.kind, s.detail, s.owner, s.start_line, s.end_line, f.path
             FROM symbols s JOIN files f ON f.id = s.file_id
             WHERE s.name_lower = ?1 LIMIT 1",
            rusqlite::params![lower],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
        )
        .ok();
    row.map(|(name, kind, detail, owner, sl, el, path)| {
        let qualifier = if owner.is_empty() { name.clone() } else { format!("{}.{}", owner, name) };
        let body = crate::index::embed::read_lines_pub(root, &path, sl as usize, el as usize);
        if body.is_empty() {
            format!("{} {} {}", kind, qualifier, detail)
        } else {
            let snippet: String = body.chars().take(512).collect();
            format!("{} {} {}\n{}", kind, qualifier, detail, snippet)
        }
    })
}

// ── fallback (no semantic feature) ───────────────────────────────────────────

#[cfg(not(feature = "semantic"))]
fn fallback_similar(root: &std::path::Path, query: &str, k: usize, path_scope: &str) -> String {
    let index = Index::open(root);
    // Use the existing fuzzy/candidates search as a rough proxy.
    let found = match index.candidates(query) {
        Ok(f) => f,
        Err(e) => return format!("ERROR: {}", e),
    };

    let found: Vec<_> = if path_scope.is_empty() {
        found
    } else {
        let scopes: Vec<&str> = path_scope.split(',').map(str::trim).collect();
        found.into_iter()
            .filter(|l| scopes.iter().any(|s| l.path.starts_with(s) || l.path.contains(s)))
            .collect()
    };

    let found: Vec<_> = found.into_iter().take(k).collect();
    if found.is_empty() {
        return format!("No similar code found for '{}'. Build with --features semantic for embedding-based search.", query);
    }

    let mut out = format!("Code similar to '{}' (name-match; build with --features semantic for semantic similarity):\n\n", query);
    for l in &found {
        let qualifier = match &l.symbol.owner {
            Some(o) => format!("{}.{}", o, l.symbol.name),
            None => l.symbol.name.clone(),
        };
        out.push_str(&format!("  {}:L{}-L{}  {}  ({})\n",
            l.path, l.symbol.start_line, l.symbol.end_line, qualifier, l.symbol.kind.as_str()));
    }
    out
}
