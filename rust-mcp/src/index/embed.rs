//! Semantic vector index: embed every symbol (name + signature + body), store as f32 BLOB,
//! answer cosine-similarity queries. Compiled only with `--features semantic`.
//!
//! Uses tract-onnx (pure Rust, zero C/C++ deps) + HuggingFace tokenizers.
//! Model: BAAI/bge-small-en-v1.5 (384-dim, CLS pooling).
//! Model files are downloaded once to the platform cache dir on first use.
//! Vectors stored in SQLite as raw f32 LE blobs; cosine search runs in Rust.

#![cfg(feature = "semantic")]

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection};
use tokenizers::{Encoding, Tokenizer};
use tract_onnx::prelude::*;

// ── schema ───────────────────────────────────────────────────────────────────

pub(crate) const EMBED_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS embeddings (
    symbol_id  INTEGER PRIMARY KEY REFERENCES symbols(id) ON DELETE CASCADE,
    vec        BLOB    NOT NULL,
    file_mtime INTEGER NOT NULL
);
";

// ── model type alias ─────────────────────────────────────────────────────────

type TractModel = std::sync::Arc<TypedRunnableModel>;

struct Embedder {
    model: TractModel,
    tokenizer: Tokenizer,
}

// ── lazy per-thread singleton (no Send/Sync required) ────────────────────────

fn with_embedder<F, T>(f: F) -> std::result::Result<T, String>
where
    F: FnOnce(&Embedder) -> std::result::Result<T, String>,
{
    thread_local! {
        // Some(Ok) after first successful load; Some(Err) after failure (no retry).
        static SLOT: RefCell<Option<std::result::Result<Embedder, String>>> = RefCell::new(None);
    }
    SLOT.with(|cell| {
        let mut borrow = cell.borrow_mut();
        if borrow.is_none() {
            *borrow = Some(Embedder::load());
        }
        match borrow.as_ref().unwrap() {
            Ok(emb) => f(emb),
            Err(e) => Err(e.clone()),
        }
    })
}

// ── model loading ─────────────────────────────────────────────────────────────

impl Embedder {
    fn load() -> std::result::Result<Self, String> {
        let cache = model_cache_dir().join("bge-small-en-v1.5");
        std::fs::create_dir_all(&cache).map_err(|e| e.to_string())?;

        let model_path = cache.join("model.onnx");
        let tok_path   = cache.join("tokenizer.json");

        const REPO: &str = "https://huggingface.co/BAAI/bge-small-en-v1.5/resolve/main";
        download_if_missing(&model_path, &format!("{}/onnx/model.onnx", REPO))?;
        download_if_missing(&tok_path,   &format!("{}/tokenizer.json", REPO))?;

        let tokenizer = Tokenizer::from_file(&tok_path)
            .map_err(|e| format!("tokenizer: {}", e))?;

        // tract-onnx: pure Rust ONNX runtime — no C++ runtime, no glibc version dep.
        let model = tract_onnx::onnx()
            .model_for_path(&model_path)
            .map_err(|e| format!("onnx load: {}", e))?
            .into_optimized()
            .map_err(|e| format!("onnx optimize: {}", e))?
            .into_runnable()
            .map_err(|e| format!("onnx runnable: {}", e))?;

        Ok(Embedder { model, tokenizer })
    }
}

// ── download helper ───────────────────────────────────────────────────────────

fn download_if_missing(dest: &Path, url: &str) -> std::result::Result<(), String> {
    if dest.exists() {
        return Ok(());
    }
    eprintln!("mysid: downloading {} …", dest.file_name().unwrap_or_default().to_string_lossy());
    let tmp = dest.with_extension("tmp");
    let resp = ureq::get(url)
        .call()
        .map_err(|e| format!("download {}: {}", url, e))?;
    let mut body = resp.into_body();
    let mut file = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
    std::io::copy(&mut body.as_reader(), &mut file).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, dest).map_err(|e| e.to_string())?;
    Ok(())
}

// ── platform cache dir ────────────────────────────────────────────────────────

fn model_cache_dir() -> PathBuf {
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

// ── embedding ─────────────────────────────────────────────────────────────────

const MAX_SEQ: usize = 512;
const HIDDEN:  usize = 384; // BGE-small-en-v1.5

fn encode(tokenizer: &Tokenizer, text: &str) -> std::result::Result<Encoding, String> {
    tokenizer.encode(text, true).map_err(|e| format!("encode: {}", e))
}

fn run_model(emb: &Embedder, text: &str) -> std::result::Result<Vec<f32>, String> {
    let enc = encode(&emb.tokenizer, text)?;

    // Truncate to MAX_SEQ
    let ids:   Vec<i64> = enc.get_ids()           .iter().take(MAX_SEQ).map(|&x| x as i64).collect();
    let mask:  Vec<i64> = enc.get_attention_mask() .iter().take(MAX_SEQ).map(|&x| x as i64).collect();
    let types: Vec<i64> = enc.get_type_ids()       .iter().take(MAX_SEQ).map(|&x| x as i64).collect();
    let seq = ids.len();

    let ids_t:   Tensor = tract_ndarray::Array2::from_shape_vec((1, seq), ids)  .map_err(|e| e.to_string())?.into();
    let mask_t:  Tensor = tract_ndarray::Array2::from_shape_vec((1, seq), mask) .map_err(|e| e.to_string())?.into();
    let types_t: Tensor = tract_ndarray::Array2::from_shape_vec((1, seq), types).map_err(|e| e.to_string())?.into();

    let out = emb.model.run(tvec![ids_t.into(), mask_t.into(), types_t.into()])
        .map_err(|e| format!("inference: {}", e))?;

    // last_hidden_state: [1, seq, 384] — BGE uses CLS token (pos 0)
    // tract 0.23: access via try_as_plain_ram() -> as_slice::<f32>()
    let tensor = out[0].try_as_plain_ram().map_err(|e| format!("output ram: {}", e))?;
    let flat = tensor.as_slice::<f32>().map_err(|e| format!("output slice: {}", e))?;
    // flat is [1, seq, 384] laid out row-major; CLS token is the first HIDDEN values
    let embedding: Vec<f32> = flat[..HIDDEN.min(flat.len())].to_vec();
    Ok(embedding)
}

fn embed_texts(texts: &[String]) -> std::result::Result<Vec<Vec<f32>>, String> {
    with_embedder(|emb| {
        texts.iter().map(|t| run_model(emb, t)).collect()
    })
}

fn vec_to_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
}

fn blob_to_vec(b: &[u8]) -> Vec<f32> {
    b.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect()
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let na: f32  = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let nb: f32  = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if na == 0.0 || nb == 0.0 { 0.0 } else { dot / (na * nb) }
}

// ── build embedding text for a symbol ────────────────────────────────────────

struct SymbolRow {
    id: i64, name: String, kind: String, detail: String, owner: String,
    start_line: i64, end_line: i64, file_path: String, file_mtime: i64,
}

fn build_text(sym: &SymbolRow, root: &Path) -> String {
    let body = read_lines(root, &sym.file_path, sym.start_line as usize, sym.end_line as usize);
    let qualifier = if sym.owner.is_empty() { sym.name.clone() } else { format!("{}.{}", sym.owner, sym.name) };
    if body.is_empty() {
        format!("{} {} {}", sym.kind, qualifier, sym.detail)
    } else {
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

// ── public: incremental embed ─────────────────────────────────────────────────

pub fn refresh_embeddings(conn: &Connection, root: &Path) -> std::result::Result<(usize, usize), String> {
    conn.execute_batch(EMBED_SCHEMA).map_err(|e| e.to_string())?;

    let mut stmt = conn.prepare(
        "SELECT s.id, s.name, s.kind, s.detail, s.owner, s.start_line, s.end_line,
                f.path, f.mtime, e.file_mtime
         FROM symbols s
         JOIN files f ON f.id = s.file_id
         LEFT JOIN embeddings e ON e.symbol_id = s.id",
    ).map_err(|e| e.to_string())?;

    let rows: Vec<(SymbolRow, Option<i64>)> = stmt.query_map([], |r| {
        Ok((SymbolRow {
            id: r.get(0)?, name: r.get(1)?, kind: r.get(2)?, detail: r.get(3)?,
            owner: r.get(4)?, start_line: r.get(5)?, end_line: r.get(6)?,
            file_path: r.get(7)?, file_mtime: r.get(8)?,
        }, r.get(9)?))
    }).map_err(|e| e.to_string())?
      .filter_map(|r| r.ok()).collect();

    let stale: Vec<&SymbolRow> = rows.iter()
        .filter(|(sym, cached)| cached.map_or(true, |m| m != sym.file_mtime))
        .map(|(sym, _)| sym).collect();

    let skipped = rows.len() - stale.len();
    if stale.is_empty() { return Ok((0, skipped)); }

    const BATCH: usize = 64;
    let mut embedded = 0usize;

    for chunk in stale.chunks(BATCH) {
        let texts: Vec<String> = chunk.iter().map(|s| build_text(s, root)).collect();
        let vecs = embed_texts(&texts)?;

        let mut ins = conn.prepare_cached(
            "INSERT OR REPLACE INTO embeddings (symbol_id, vec, file_mtime) VALUES (?1, ?2, ?3)",
        ).map_err(|e| e.to_string())?;

        for (sym, vec) in chunk.iter().zip(vecs.iter()) {
            ins.execute(params![sym.id, vec_to_blob(vec), sym.file_mtime])
               .map_err(|e| e.to_string())?;
        }
        embedded += chunk.len();
    }

    Ok((embedded, skipped))
}

// ── public: query ─────────────────────────────────────────────────────────────

#[derive(Debug)]
pub struct SemanticHit {
    pub symbol_id: i64, pub name: String, pub kind: String, pub owner: String,
    pub detail: String, pub path: String, pub start_line: i64, pub end_line: i64,
    pub score: f32,
}

pub fn semantic_query(conn: &Connection, query: &str, k: usize) -> std::result::Result<Vec<SemanticHit>, String> {
    conn.execute_batch(EMBED_SCHEMA).map_err(|e| e.to_string())?;

    let count: i64 = conn.query_row("SELECT COUNT(*) FROM embeddings", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if count == 0 {
        return Err("Semantic index is empty. Run `mysid index` to build it.".into());
    }

    let q_vec = embed_texts(&[query.to_string()])?.remove(0);

    let mut stmt = conn.prepare(
        "SELECT e.symbol_id, e.vec, s.name, s.kind, s.owner, s.detail, f.path, s.start_line, s.end_line
         FROM embeddings e
         JOIN symbols s ON s.id = e.symbol_id
         JOIN files f ON f.id = s.file_id",
    ).map_err(|e| e.to_string())?;

    let mut hits: Vec<SemanticHit> = stmt.query_map([], |r| {
        let blob: Vec<u8> = r.get(1)?;
        Ok((r.get::<_,i64>(0)?, blob,
            r.get::<_,String>(2)?, r.get::<_,String>(3)?, r.get::<_,String>(4)?,
            r.get::<_,String>(5)?, r.get::<_,String>(6)?, r.get::<_,i64>(7)?, r.get::<_,i64>(8)?))
    }).map_err(|e| e.to_string())?
      .filter_map(|r| r.ok())
      .map(|(id, blob, name, kind, owner, detail, path, sl, el)| {
          let score = cosine(&q_vec, &blob_to_vec(&blob));
          SemanticHit { symbol_id: id, name, kind, owner, detail, path, start_line: sl, end_line: el, score }
      }).collect();

    hits.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    hits.truncate(k);
    Ok(hits)
}
