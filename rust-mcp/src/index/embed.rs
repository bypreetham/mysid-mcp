//! Semantic vector index: embed every symbol (name + signature + body), store as f32 BLOB,
//! answer cosine-similarity queries. Compiled only with `--features semantic`.
//!
//! Vectors are stored in a plain SQLite table (raw f32 LE bytes) so the bundled SQLite works
//! without loading any extension. Cosine search loads all vectors into memory and runs in Rust;
//! for 50k symbols × 384 dims that is ~19 MB and < 100 ms.

#![cfg(feature = "semantic")]

use std::path::{Path, PathBuf};

use fastembed::{EmbeddingModel, InitOptions, TextEmbedding};
use rusqlite::{params, Connection};

// ── schema ───────────────────────────────────────────────────────────────────

pub(crate) const EMBED_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS embeddings (
    symbol_id  INTEGER PRIMARY KEY REFERENCES symbols(id) ON DELETE CASCADE,
    vec        BLOB    NOT NULL,
    file_mtime INTEGER NOT NULL
);
";

// ── model singleton ──────────────────────────────────────────────────────────

fn with_model<F, T>(f: F) -> std::result::Result<T, String>
where
    F: FnOnce(&mut TextEmbedding) -> std::result::Result<T, String>,
{
    // We need mutable access; store in a Mutex instead of directly.
    // Re-initialize each call if needed — OnceLock only guards the first init.
    // For simplicity keep a thread-local mutable model.
    use std::cell::RefCell;
    thread_local! {
        static LOCAL_MODEL: RefCell<Option<TextEmbedding>> = const { RefCell::new(None) };
    }
    LOCAL_MODEL.with(|cell| {
        let mut borrow = cell.borrow_mut();
        if borrow.is_none() {
            let cache = model_cache_dir();
            std::fs::create_dir_all(&cache).ok();
            match TextEmbedding::try_new(
                InitOptions::new(EmbeddingModel::BGESmallENV15).with_cache_dir(cache),
            ) {
                Ok(m) => *borrow = Some(m),
                Err(e) => return Err(format!("fastembed init: {}", e)),
            }
        }
        f(borrow.as_mut().unwrap())
    })
}

fn model_cache_dir() -> PathBuf {
    // Linux: ~/.local/share/mysid/models
    // Windows: %APPDATA%\mysid\models
    // macOS: ~/Library/Application Support/mysid/models
    #[cfg(target_os = "windows")]
    let base = std::env::var("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."));
    #[cfg(target_os = "macos")]
    let base = std::env::var("HOME")
        .map(|h| PathBuf::from(h).join("Library/Application Support"))
        .unwrap_or_else(|_| PathBuf::from("."));
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let base = std::env::var("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            std::env::var("HOME")
                .map(|h| PathBuf::from(h).join(".local/share"))
                .unwrap_or_else(|_| PathBuf::from("."))
        });
    base.join("mysid").join("models")
}

// ── embedding helpers ────────────────────────────────────────────────────────

fn embed_texts(texts: &[String]) -> std::result::Result<Vec<Vec<f32>>, String> {
    with_model(|m| m.embed(texts.to_vec(), None).map_err(|e| format!("embed: {}", e)))
}

fn vec_to_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
}

fn blob_to_vec(b: &[u8]) -> Vec<f32> {
    b.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect()
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let na: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let nb: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if na == 0.0 || nb == 0.0 { 0.0 } else { dot / (na * nb) }
}

// ── build the text to embed for a symbol ─────────────────────────────────────

struct SymbolRow {
    id: i64,
    name: String,
    kind: String,
    detail: String,
    owner: String,
    start_line: i64,
    end_line: i64,
    file_path: String,
    file_mtime: i64,
}

fn build_text(sym: &SymbolRow, root: &Path) -> String {
    // Try to include the actual source lines for richer semantic signal.
    let body = read_lines(root, &sym.file_path, sym.start_line as usize, sym.end_line as usize);
    let qualifier = if sym.owner.is_empty() {
        sym.name.clone()
    } else {
        format!("{}.{}", sym.owner, sym.name)
    };
    if body.is_empty() {
        format!("{} {} {}", sym.kind, qualifier, sym.detail)
    } else {
        // Cap at 512 chars so very long functions don't dominate the embedding.
        let snippet: String = body.chars().take(512).collect();
        format!("{} {} {}\n{}", sym.kind, qualifier, sym.detail, snippet)
    }
}

/// Public re-export so `find_similar` can build the same text representation.
pub fn read_lines_pub(root: &Path, rel: &str, start: usize, end: usize) -> String {
    read_lines(root, rel, start, end)
}

fn read_lines(root: &Path, rel: &str, start: usize, end: usize) -> String {
    let abs = root.join(rel);
    let Ok(content) = std::fs::read_to_string(&abs) else { return String::new() };
    let lines: Vec<&str> = content.lines().collect();
    let lo = start.saturating_sub(1);
    let hi = end.min(lines.len());
    if lo >= hi { return String::new() }
    lines[lo..hi].join("\n")
}

// ── public: incremental embed ────────────────────────────────────────────────

/// Ensures every symbol that lacks (or has a stale) embedding is embedded.
/// Skips any symbol whose `file_mtime` matches the stored value.
/// Returns `(embedded, skipped)` counts.
pub fn refresh_embeddings(conn: &Connection, root: &Path) -> std::result::Result<(usize, usize), String> {
    // Ensure the table exists.
    conn.execute_batch(EMBED_SCHEMA).map_err(|e| e.to_string())?;

    // Load all symbols with their file mtime, joined to existing embed mtime.
    let mut stmt = conn
        .prepare(
            "SELECT s.id, s.name, s.kind, s.detail, s.owner, s.start_line, s.end_line,
                    f.path, f.mtime,
                    e.file_mtime
             FROM symbols s
             JOIN files f ON f.id = s.file_id
             LEFT JOIN embeddings e ON e.symbol_id = s.id",
        )
        .map_err(|e| e.to_string())?;

    let rows: Vec<(SymbolRow, Option<i64>)> = stmt
        .query_map([], |r| {
            Ok((
                SymbolRow {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    kind: r.get(2)?,
                    detail: r.get(3)?,
                    owner: r.get(4)?,
                    start_line: r.get(5)?,
                    end_line: r.get(6)?,
                    file_path: r.get(7)?,
                    file_mtime: r.get(8)?,
                },
                r.get(9)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .filter_map(|r| r.ok())
        .collect();

    let stale: Vec<&SymbolRow> = rows
        .iter()
        .filter(|(sym, cached_mtime)| cached_mtime.map_or(true, |m| m != sym.file_mtime))
        .map(|(sym, _)| sym)
        .collect();

    let skipped = rows.len() - stale.len();
    if stale.is_empty() {
        return Ok((0, skipped));
    }

    // Batch embed in chunks of 64 to bound memory and give progress on large repos.
    const BATCH: usize = 64;
    let mut embedded = 0usize;

    for chunk in stale.chunks(BATCH) {
        let texts: Vec<String> = chunk.iter().map(|s| build_text(s, root)).collect();
        let vecs = embed_texts(&texts)?;

        let mut ins = conn
            .prepare_cached(
                "INSERT OR REPLACE INTO embeddings (symbol_id, vec, file_mtime) VALUES (?1, ?2, ?3)",
            )
            .map_err(|e| e.to_string())?;

        for (sym, vec) in chunk.iter().zip(vecs.iter()) {
            let blob = vec_to_blob(vec);
            ins.execute(params![sym.id, blob, sym.file_mtime])
                .map_err(|e| e.to_string())?;
        }
        embedded += chunk.len();
    }

    Ok((embedded, skipped))
}

// ── public: query ─────────────────────────────────────────────────────────────

#[derive(Debug)]
pub struct SemanticHit {
    pub symbol_id: i64,
    pub name: String,
    pub kind: String,
    pub owner: String,
    pub detail: String,
    pub path: String,
    pub start_line: i64,
    pub end_line: i64,
    pub score: f32,
}

/// Embed `query`, compute cosine similarity against every stored vector, return top `k`.
pub fn semantic_query(
    conn: &Connection,
    query: &str,
    k: usize,
) -> std::result::Result<Vec<SemanticHit>, String> {
    // Ensure table exists (may be empty if no embed pass ran yet).
    conn.execute_batch(EMBED_SCHEMA).map_err(|e| e.to_string())?;

    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM embeddings", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if count == 0 {
        return Err("Semantic index is empty. Run `mysid index` to build it.".into());
    }

    let q_vec = embed_texts(&[query.to_string()])?.remove(0);

    // Load all stored vectors + metadata.
    let mut stmt = conn
        .prepare(
            "SELECT e.symbol_id, e.vec, s.name, s.kind, s.owner, s.detail,
                    f.path, s.start_line, s.end_line
             FROM embeddings e
             JOIN symbols s ON s.id = e.symbol_id
             JOIN files f ON f.id = s.file_id",
        )
        .map_err(|e| e.to_string())?;

    let mut hits: Vec<SemanticHit> = stmt
        .query_map([], |r| {
            let blob: Vec<u8> = r.get(1)?;
            Ok((
                r.get::<_, i64>(0)?,
                blob,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, i64>(8)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .filter_map(|r| r.ok())
        .map(|(id, blob, name, kind, owner, detail, path, sl, el)| {
            let vec = blob_to_vec(&blob);
            let score = cosine(&q_vec, &vec);
            SemanticHit { symbol_id: id, name, kind, owner, detail, path, start_line: sl, end_line: el, score }
        })
        .collect();

    // Partial sort: top-k by score descending.
    hits.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    hits.truncate(k);
    Ok(hits)
}
