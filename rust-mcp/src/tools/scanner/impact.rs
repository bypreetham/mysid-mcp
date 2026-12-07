//! `impact` tool: transitive callers of a symbol — "what breaks if I change X?"
//! BFS upward through CALLS/DISPATCH edges; stops at `depth` hops (default 5).

use std::collections::{HashMap, HashSet, VecDeque};

use serde_json::Value;

use crate::index::dao::{EdgeDao, SymbolDao};
use crate::index::model::SymbolId;
use crate::index::Index;
use crate::tools::workspace::resolve_root;

pub fn execute_impact(params: &Value, default_root: Option<&str>) -> String {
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
        _ => return "ERROR: impact() requires a 'query' string (symbol name).".to_string(),
    };
    let max_depth = params.get("depth").and_then(|v| v.as_u64()).unwrap_or(5).clamp(1, 10) as usize;
    let limit = params.get("limit").and_then(|v| v.as_u64()).unwrap_or(100).clamp(1, 500) as usize;

    let index = Index::open(root);

    // Resolve seed symbol(s).
    let seeds = match index.candidates(&query) {
        Ok(s) if !s.is_empty() => s,
        Ok(_) => return format!("No symbol found matching '{}'.", query),
        Err(e) => return format!("ERROR: {}", e),
    };

    let conn = index.conn();
    let edges = EdgeDao::new(conn);
    let symbols = SymbolDao::new(conn);

    // BFS upward: at each hop collect callers, record depth.
    let seed_ids: Vec<SymbolId> = seeds.iter().map(|s| s.symbol.id).collect();
    let mut visited: HashMap<SymbolId, usize> = seed_ids.iter().map(|&id| (id, 0)).collect();
    let mut queue: VecDeque<(SymbolId, usize)> = seed_ids.iter().map(|&id| (id, 0)).collect();
    let mut total = 0usize;

    while let Some((id, depth)) = queue.pop_front() {
        if depth >= max_depth || total >= limit { break; }
        let callers = match edges.callers_of(&[id]) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for e in callers {
            if !visited.contains_key(&e.from) {
                visited.insert(e.from, depth + 1);
                queue.push_back((e.from, depth + 1));
                total += 1;
            }
        }
    }

    // Remove seeds themselves from results.
    let seed_set: HashSet<SymbolId> = seed_ids.iter().copied().collect();
    let caller_ids: Vec<SymbolId> = visited.keys().copied().filter(|id| !seed_set.contains(id)).collect();

    if caller_ids.is_empty() {
        return format!("'{}' has no callers — it is not called by any indexed symbol.", query);
    }

    let located = match symbols.located_by_ids(&caller_ids) {
        Ok(l) => l,
        Err(e) => return format!("ERROR: {}", e),
    };

    // Sort by depth then path.
    let mut sorted: Vec<_> = located.iter().map(|l| {
        let depth = visited.get(&l.symbol.id).copied().unwrap_or(0);
        (depth, l)
    }).collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.path.cmp(&b.1.path)));

    // Describe seed(s).
    let seed_desc: Vec<String> = seeds.iter().map(|s| {
        let q = match &s.symbol.owner { Some(o) => format!("{}.{}", o, s.symbol.name), None => s.symbol.name.clone() };
        format!("{}  ({}:L{})", q, s.path, s.symbol.start_line)
    }).collect();

    let mut out = format!("Impact of changing '{}':\n", query);
    for d in seed_desc { out.push_str(&format!("  seed: {}\n", d)); }
    out.push_str(&format!("\n{} caller(s) across {} hop(s) (depth limit {}):\n\n", sorted.len(), max_depth, max_depth));

    let mut cur_depth = usize::MAX;
    for (depth, l) in &sorted {
        if *depth != cur_depth {
            out.push_str(&format!("── depth {} ─────────────────────────\n", depth));
            cur_depth = *depth;
        }
        let qualifier = match &l.symbol.owner {
            Some(o) => format!("{}.{}", o, l.symbol.name),
            None => l.symbol.name.clone(),
        };
        out.push_str(&format!("  {}:L{}-L{}  {}  ({})\n",
            l.path, l.symbol.start_line, l.symbol.end_line, qualifier, l.symbol.kind.as_str()));
    }

    if total >= limit {
        out.push_str(&format!("\n(output capped at {}; pass limit=N for more)", limit));
    }
    out
}
