//! `semantic_search` tool: natural-language code search via local BGE-small embeddings.
//! Compiled only with `--features semantic`.

#![cfg(feature = "semantic")]

use serde_json::Value;

use crate::index::Index;
use crate::tools::workspace::resolve_root;

pub fn execute_semantic_search(params: &Value, default_root: Option<&str>) -> String {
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
        _ => return "ERROR: semantic_search() requires a 'query' string.".to_string(),
    };
    let k = params.get("k").and_then(|v| v.as_u64()).unwrap_or(10).clamp(1, 50) as usize;
    let path_scope = params.get("paths").and_then(|v| v.as_str()).unwrap_or("");

    let index = Index::open(root);

    // Ensure embeddings are up to date before querying.
    match index.index_semantic(root) {
        Ok((embedded, _skipped)) => {
            if embedded > 0 {
                // Printed to stderr in real use; here we just note it inline if no hits.
                let _ = embedded;
            }
        }
        Err(e) => return format!("ERROR building semantic index: {}", e),
    }

    let hits = match index.semantic_query(&query, k * 3) {
        Ok(h) => h,
        Err(e) => return format!("ERROR: {}", e),
    };

    // Filter by path scope if requested.
    let hits: Vec<_> = if path_scope.is_empty() {
        hits
    } else {
        let scopes: Vec<&str> = path_scope.split(',').map(str::trim).collect();
        hits.into_iter()
            .filter(|h| scopes.iter().any(|s| h.path.starts_with(s) || h.path.contains(s)))
            .collect()
    };
    let hits: Vec<_> = hits.into_iter().take(k).collect();

    if hits.is_empty() {
        return format!("No semantic matches found for: {}", query);
    }

    let mut out = format!("Semantic matches for: {}\n\n", query);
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
        if !hit.detail.is_empty() {
            out.push_str(&format!("    {}\n", hit.detail));
        }
    }
    out.push_str(&format!("\n{} result(s). Pass k=N for more/fewer.", hits.len()));
    out
}
