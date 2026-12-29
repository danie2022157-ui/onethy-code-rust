use ignore::WalkBuilder;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

const VECTOR_DIMS: usize = 256;
const MAX_INDEXED_FILES: usize = 800;
const MAX_FILE_BYTES: u64 = 128 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct IndexedChunk {
    id: String,
    source: String, // "file" | "memory"
    path: String,
    line_start: usize,
    snippet: String,
    vector: Vec<f32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct StoredIndex {
    workspace: String,
    chunks: Vec<IndexedChunk>,
}

pub struct SemanticIndex {
    path: PathBuf,
    chunks: RwLock<Vec<IndexedChunk>>,
}

impl SemanticIndex {
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join("semantic-index.json");
        let stored: StoredIndex = fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        Self {
            path,
            chunks: RwLock::new(stored.chunks),
        }
    }

    pub fn stats(&self) -> Value {
        let count = self.chunks.read().map(|g| g.len()).unwrap_or(0);
        json!({ "chunks": count, "dimensions": VECTOR_DIMS })
    }

    pub fn index_workspace(&self, workspace: &Path, memory_docs: &[(String, String)]) -> Value {
        let mut built = Vec::new();
        for (name, content) in memory_docs {
            for (idx, chunk) in split_chunks(content, 40).into_iter().enumerate() {
                built.push(IndexedChunk {
                    id: format!("mem:{name}:{idx}"),
                    source: "memory".to_string(),
                    path: name.clone(),
                    line_start: idx * 40 + 1,
                    snippet: chunk.chars().take(480).collect(),
                    vector: embed_text(&chunk),
                });
            }
        }

        let mut files_indexed = 0usize;
        let walker = WalkBuilder::new(workspace)
            .max_depth(Some(8))
            .hidden(true)
            .git_ignore(true)
            .build();
        for entry in walker.flatten() {
            if files_indexed >= MAX_INDEXED_FILES {
                break;
            }
            if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                continue;
            }
            let p = entry.path();
            if !is_text_code_ext(p) {
                continue;
            }
            let Ok(meta) = fs::metadata(p) else {
                continue;
            };
            if meta.len() == 0 || meta.len() > MAX_FILE_BYTES {
                continue;
            }
            let Ok(text) = fs::read_to_string(p) else {
                continue;
            };
            files_indexed += 1;
            let rel = p
                .strip_prefix(workspace)
                .unwrap_or(p)
                .to_string_lossy()
                .replace('\\', "/");
            for (idx, chunk) in split_chunks(&text, 45).into_iter().enumerate().take(12) {
                let enriched = format!("{rel}\n{chunk}");
                built.push(IndexedChunk {
                    id: format!("file:{rel}:{idx}"),
                    source: "file".to_string(),
                    path: rel.clone(),
                    line_start: idx * 45 + 1,
                    snippet: chunk.chars().take(480).collect(),
                    vector: embed_text(&enriched),
                });
            }
        }

        let total = built.len();
        if let Ok(mut g) = self.chunks.write() {
            *g = built.clone();
        }
        if let Some(parent) = self.path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let stored = StoredIndex {
            workspace: workspace.display().to_string(),
            chunks: built,
        };
        if let Ok(text) = serde_json::to_string(&stored) {
            let _ = fs::write(&self.path, text);
        }
        json!({ "filesIndexed": files_indexed, "chunks": total, "dimensions": VECTOR_DIMS })
    }

    pub fn search(&self, query: &str, limit: usize, source_filter: Option<&str>) -> Vec<Value> {
        let qv = embed_text(query);
        let q_tokens: Vec<String> = tokenize(query);
        let Ok(guard) = self.chunks.read() else {
            return Vec::new();
        };
        let mut scored: Vec<(f32, &IndexedChunk)> = guard
            .iter()
            .filter(|c| source_filter.is_none_or(|f| c.source == f))
            .map(|c| {
                let cos = cosine(&qv, &c.vector);
                let lower = c.snippet.to_ascii_lowercase();
                let lex_bonus = if q_tokens.is_empty() {
                    0.0
                } else {
                    let hits = q_tokens.iter().filter(|t| lower.contains(t.as_str())).count();
                    (hits as f32 / q_tokens.len() as f32) * 0.25
                };
                (cos + lex_bonus, c)
            })
            .filter(|(score, _)| *score > 0.08)
            .collect();
        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        scored
            .into_iter()
            .take(limit.clamp(1, 50))
            .map(|(score, c)| {
                json!({
                    "source": c.source,
                    "path": c.path,
                    "lineStart": c.line_start,
                    "score": ((score * 1000.0).round() / 1000.0),
                    "snippet": c.snippet,
                })
            })
            .collect()
    }
}

fn is_text_code_ext(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "rs" | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "mjs"
            | "py"
            | "go"
            | "java"
            | "kt"
            | "cs"
            | "cpp"
            | "c"
            | "h"
            | "md"
            | "json"
            | "toml"
            | "yaml"
            | "yml"
            | "html"
            | "css"
            | "sql"
            | "sh"
            | "ps1"
    )
}

fn split_chunks(text: &str, lines_per_chunk: usize) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return Vec::new();
    }
    lines
        .chunks(lines_per_chunk)
        .map(|slice| slice.join("\n"))
        .filter(|s| !s.trim().is_empty())
        .collect()
}

fn tokenize(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| s.len() >= 2)
        .collect()
}

fn hash_str(s: &str) -> usize {
    let mut h: u64 = 14695981039346656037;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(1099511628211);
    }
    (h as usize) % VECTOR_DIMS
}

fn embed_text(text: &str) -> Vec<f32> {
    let mut vec = vec![0.0f32; VECTOR_DIMS];
    let mut tf: HashMap<String, f32> = HashMap::new();
    for tok in tokenize(text) {
        *tf.entry(tok).or_insert(0.0) += 1.0;
    }
    for (tok, count) in tf {
        let weight = 1.0 + count.ln();
        vec[hash_str(&tok)] += weight * 1.4;
        let bytes = tok.as_bytes();
        if bytes.len() >= 3 {
            for win in bytes.windows(3) {
                if let Ok(gram) = std::str::from_utf8(win) {
                    vec[hash_str(gram)] += weight * 0.5;
                }
            }
        }
    }
    let norm: f32 = vec.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm > 0.0 {
        for v in &mut vec {
            *v /= norm;
        }
    }
    vec
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semantic_index_ranks_relevant_chunks() {
        let dir = std::env::temp_dir().join(format!("onethy-sem-{}", uuid::Uuid::new_v4().simple()));
        let ws = dir.join("ws");
        fs::create_dir_all(&ws).unwrap();
        fs::write(ws.join("auth.rs"), "pub fn verify_oauth_token(jwt: &str) -> bool { true }").unwrap();
        fs::write(ws.join("math.rs"), "pub fn add_numbers(a: i32, b: i32) -> i32 { a + b }").unwrap();
        let idx = SemanticIndex::load(&dir);
        idx.index_workspace(&ws, &[("prefs.md".to_string(), "Always use PostgreSQL migrations".to_string())]);
        let res = idx.search("oauth jwt token verification", 5, None);
        assert!(!res.is_empty());
        assert_eq!(res[0]["path"], "auth.rs");
        let _ = fs::remove_dir_all(dir);
    }
}
