//! Pluggable 768-dimensional text embedding engine (`multilingual-e5-base` via `fastembed`
//! when `embeddings` feature is enabled, plus a deterministic Vietnamese-folded L2-normalized
//! feature-hash embedder for instant offline/dev tests).

use crate::arrow_vectors::EMBEDDING_DIM;
use crate::error::StoreError;
use tangthu_types::fold_vietnamese;

pub trait Embedder: Send + Sync {
    fn model_id(&self) -> &str;
    fn embed_passages(&self, texts: &[&str]) -> Result<Vec<[f32; EMBEDDING_DIM]>, StoreError>;
    fn embed_query(&self, query: &str) -> Result<[f32; EMBEDDING_DIM], StoreError>;
}

/// Deterministic offline 768-dim multi-gram feature-hashing embedder (L2-normalized).
/// Preserves cosine similarity across Vietnamese diacritic variants without requiring an ONNX download.
#[derive(Clone, Debug, Default)]
pub struct FeatureHashEmbedder;

impl FeatureHashEmbedder {
    pub fn embed_one(text: &str) -> [f32; EMBEDDING_DIM] {
        let folded = fold_vietnamese(text);
        let mut vec = [0.0f32; EMBEDDING_DIM];

        for word in folded.split_whitespace() {
            if word.is_empty() {
                continue;
            }
            add_feature(&mut vec, word.as_bytes(), 2.0);
            let bytes = word.as_bytes();
            if bytes.len() >= 3 {
                for gram in bytes.windows(3) {
                    add_feature(&mut vec, gram, 1.0);
                }
            }
        }
        l2_normalize(&mut vec);
        vec
    }
}

impl Embedder for FeatureHashEmbedder {
    fn model_id(&self) -> &str {
        "tangthu-hash768-v1"
    }

    fn embed_passages(&self, texts: &[&str]) -> Result<Vec<[f32; EMBEDDING_DIM]>, StoreError> {
        Ok(texts.iter().map(|t| Self::embed_one(t)).collect())
    }

    fn embed_query(&self, query: &str) -> Result<[f32; EMBEDDING_DIM], StoreError> {
        Ok(Self::embed_one(query))
    }
}

fn add_feature(vec: &mut [f32; EMBEDDING_DIM], bytes: &[u8], weight: f32) {
    // FNV-1a 64-bit hash -> bucket + sign
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    let idx = (h as usize) % EMBEDDING_DIM;
    let sign = if (h >> 63) == 0 { 1.0 } else { -1.0 };
    vec[idx] += sign * weight;
}

pub fn l2_normalize(vec: &mut [f32; EMBEDDING_DIM]) {
    let norm_sq: f32 = vec.iter().map(|&v| v * v).sum();
    if norm_sq > 1e-12 {
        let inv = 1.0 / norm_sq.sqrt();
        for v in vec.iter_mut() {
            *v *= inv;
        }
    }
}

/// Optional ONNX `multilingual-e5-base` embedder backed by `fastembed` (`--features embeddings`).
#[cfg(feature = "embeddings")]
pub struct FastEmbedOnnxEmbedder {
    model: std::sync::Mutex<fastembed::TextEmbedding>,
}

#[cfg(feature = "embeddings")]
impl FastEmbedOnnxEmbedder {
    pub fn try_new() -> Result<Self, StoreError> {
        let opts = fastembed::InitOptions::new(fastembed::EmbeddingModel::MultilingualE5Base);
        let model = fastembed::TextEmbedding::try_new(opts)
            .map_err(|e| StoreError::Embedding(e.to_string()))?;
        Ok(Self {
            model: std::sync::Mutex::new(model),
        })
    }
}

#[cfg(feature = "embeddings")]
impl Embedder for FastEmbedOnnxEmbedder {
    fn model_id(&self) -> &str {
        "intfloat/multilingual-e5-base"
    }

    fn embed_passages(&self, texts: &[&str]) -> Result<Vec<[f32; EMBEDDING_DIM]>, StoreError> {
        let prefixed: Vec<String> = texts.iter().map(|t| format!("passage: {t}")).collect();
        let guard = self
            .model
            .lock()
            .map_err(|e| StoreError::Embedding(e.to_string()))?;
        let raw = guard
            .embed(prefixed, None)
            .map_err(|e| StoreError::Embedding(e.to_string()))?;
        let mut out = Vec::with_capacity(raw.len());
        for v in raw {
            let mut arr = [0.0f32; EMBEDDING_DIM];
            if v.len() == EMBEDDING_DIM {
                arr.copy_from_slice(&v);
                l2_normalize(&mut arr);
            }
            out.push(arr);
        }
        Ok(out)
    }

    fn embed_query(&self, query: &str) -> Result<[f32; EMBEDDING_DIM], StoreError> {
        let prefixed = vec![format!("query: {query}")];
        let guard = self
            .model
            .lock()
            .map_err(|e| StoreError::Embedding(e.to_string()))?;
        let raw = guard
            .embed(prefixed, None)
            .map_err(|e| StoreError::Embedding(e.to_string()))?;
        let mut arr = [0.0f32; EMBEDDING_DIM];
        if let Some(first) = raw.first() {
            if first.len() == EMBEDDING_DIM {
                arr.copy_from_slice(first);
                l2_normalize(&mut arr);
            }
        }
        Ok(arr)
    }
}

/// Builds the default embedder (uses ONNX `multilingual-e5-base` if compiled with `embeddings`
/// feature and available, otherwise falls back cleanly to `FeatureHashEmbedder`).
pub fn default_embedder() -> Box<dyn Embedder> {
    #[cfg(feature = "embeddings")]
    {
        if let Ok(onnx) = FastEmbedOnnxEmbedder::try_new() {
            return Box::new(onnx);
        }
    }
    Box::new(FeatureHashEmbedder)
}
