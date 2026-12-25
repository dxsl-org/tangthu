//! Zero-copy 64-byte-aligned 768-dimensional vector tables stored in uncompressed Apache Arrow
//! Feather v2 (`hot_index/doc_vectors.arrow` and `hot_index/concept_vectors.arrow`).

use crate::error::StoreError;
use crate::mmap_io::MmapArrowFile;
use arrow_array::cast::AsArray;
use arrow_array::types::{Float32Type, UInt32Type};
use arrow_array::{
    Array, ArrayRef, FixedSizeBinaryArray, FixedSizeListArray, Float32Array, RecordBatch,
    UInt32Array,
};
use arrow_ipc::writer::{FileWriter, IpcWriteOptions};
use arrow_schema::{DataType, Field, Schema};
use std::collections::HashSet;
use std::fs::File;
use std::path::Path;
use std::sync::Arc;
use tangthu_types::{ObjectId, SymbolId};

/// Canonical embedding dimensionality (`multilingual-e5-base` = 768).
pub const EMBEDDING_DIM: usize = 768;

#[derive(Clone, Debug)]
pub struct VectorRow {
    pub item_id: ObjectId,
    pub owner_sym: SymbolId,
    pub domain_sym: SymbolId,
    pub embedding: [f32; EMBEDDING_DIM],
}

fn vector_schema() -> Arc<Schema> {
    Arc::new(Schema::new(vec![
        Field::new("item_id", DataType::FixedSizeBinary(16), false),
        Field::new("owner_sym", DataType::UInt32, false),
        Field::new("domain_sym", DataType::UInt32, false),
        Field::new(
            "embedding",
            DataType::FixedSizeList(
                Arc::new(Field::new("item", DataType::Float32, false)),
                EMBEDDING_DIM as i32,
            ),
            false,
        ),
    ]))
}

/// Writes L2-normalized 768-dim vectors into an uncompressed 64-byte-aligned Feather v2 file.
pub fn write_vectors_arrow(path: &Path, rows: &[VectorRow]) -> Result<(), StoreError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let schema = vector_schema();
    let id_bytes: Vec<[u8; 16]> = rows.iter().map(|r| r.item_id.to_be_bytes()).collect();
    let item_ids = Arc::new(
        FixedSizeBinaryArray::try_from_iter(id_bytes.iter().map(|b| b.as_slice()))?,
    ) as ArrayRef;
    let owner_syms =
        Arc::new(UInt32Array::from_iter_values(rows.iter().map(|r| r.owner_sym.0))) as ArrayRef;
    let domain_syms =
        Arc::new(UInt32Array::from_iter_values(rows.iter().map(|r| r.domain_sym.0))) as ArrayRef;

    let mut flat = Vec::with_capacity(rows.len() * EMBEDDING_DIM);
    for r in rows {
        flat.extend_from_slice(&r.embedding);
    }
    let values = Arc::new(Float32Array::from(flat)) as ArrayRef;
    let emb_list = Arc::new(FixedSizeListArray::try_new(
        Arc::new(Field::new("item", DataType::Float32, false)),
        EMBEDDING_DIM as i32,
        values,
        None,
    )?) as ArrayRef;

    let batch = RecordBatch::try_new(
        Arc::clone(&schema),
        vec![item_ids, owner_syms, domain_syms, emb_list],
    )?;

    let opts = IpcWriteOptions::try_new(64, false, arrow_ipc::MetadataVersion::V5)?;
    let file = File::create(path)?;
    let mut writer = FileWriter::try_new_with_options(file, &schema, opts)?;
    writer.write(&batch)?;
    writer.finish()?;
    let inner = writer.into_inner()?;
    inner.sync_all()?;
    Ok(())
}

/// Zero-copy memory-mapped vector table backed by Feather v2 `mmap`.
#[derive(Debug)]
pub struct MmapVectorIndex {
    _file: MmapArrowFile,
    item_ids: FixedSizeBinaryArray,
    owner_syms: UInt32Array,
    domain_syms: UInt32Array,
    flat_values: Float32Array,
}

impl MmapVectorIndex {
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        let file = MmapArrowFile::open(path)?;
        let batches = file.read_batches_zero_copy()?;
        let batch = batches
            .first()
            .ok_or_else(|| StoreError::InvalidData("vector arrow file has 0 batches".into()))?;

        let item_ids = batch.column(0).as_fixed_size_binary().clone();
        let owner_syms = batch.column(1).as_primitive::<UInt32Type>().clone();
        let domain_syms = batch.column(2).as_primitive::<UInt32Type>().clone();
        let emb_list = batch.column(3).as_fixed_size_list();
        let flat_values = emb_list.values().as_primitive::<Float32Type>().clone();

        Ok(Self {
            _file: file,
            item_ids,
            owner_syms,
            domain_syms,
            flat_values,
        })
    }

    pub fn len(&self) -> usize {
        self.item_ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns the raw zero-copy `&[f32]` vector for row `idx`.
    pub fn vector_slice(&self, idx: usize) -> Option<&[f32]> {
        let start = idx * EMBEDDING_DIM;
        let end = start + EMBEDDING_DIM;
        let all = self.flat_values.values();
        (end <= all.len()).then(|| &all[start..end])
    }

    /// Scans L2-normalized vectors via auto-vectorized 8-wide dot-product and returns top-K
    /// `(item_id, owner_sym, cosine_score)` restricted to `allowed_domains`.
    pub fn search_top_k(
        &self,
        query: &[f32; EMBEDDING_DIM],
        top_k: usize,
        allowed_domains: Option<&HashSet<SymbolId>>,
    ) -> Vec<(ObjectId, SymbolId, f32)> {
        if self.is_empty() || top_k == 0 {
            return Vec::new();
        }
        let all = self.flat_values.values();
        let mut hits: Vec<(ObjectId, SymbolId, f32)> = Vec::new();

        for i in 0..self.len() {
            if let Some(allowed) = allowed_domains {
                let dom = SymbolId(self.domain_syms.value(i));
                if !allowed.contains(&dom) {
                    continue;
                }
            }
            let start = i * EMBEDDING_DIM;
            let vec_slice = &all[start..start + EMBEDDING_DIM];
            let score = dot_product_768(query, vec_slice);
            if score > 0.0 {
                if let Ok(item_id) = ObjectId::from_slice(self.item_ids.value(i)) {
                    hits.push((item_id, SymbolId(self.owner_syms.value(i)), score));
                }
            }
        }

        hits.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
        hits.truncate(top_k);
        hits
    }

    /// Exports all rows back into owned `VectorRow`s (used when appending new rows before compaction).
    pub fn to_rows(&self) -> Vec<VectorRow> {
        let all = self.flat_values.values();
        let mut out = Vec::with_capacity(self.len());
        for i in 0..self.len() {
            if let Ok(item_id) = ObjectId::from_slice(self.item_ids.value(i)) {
                let mut emb = [0.0f32; EMBEDDING_DIM];
                let start = i * EMBEDDING_DIM;
                emb.copy_from_slice(&all[start..start + EMBEDDING_DIM]);
                out.push(VectorRow {
                    item_id,
                    owner_sym: SymbolId(self.owner_syms.value(i)),
                    domain_sym: SymbolId(self.domain_syms.value(i)),
                    embedding: emb,
                });
            }
        }
        out
    }
}

/// Auto-vectorization friendly 8-accumulator dot product for 768-dim L2-normalized vectors.
#[inline]
pub fn dot_product_768(a: &[f32; EMBEDDING_DIM], b: &[f32]) -> f32 {
    let mut acc = [0.0f32; 8];
    let (a_chunks, _) = a.as_chunks::<8>();
    let (b_chunks, _) = b.as_chunks::<8>();
    for (ca, cb) in a_chunks.iter().zip(b_chunks.iter()) {
        acc[0] += ca[0] * cb[0];
        acc[1] += ca[1] * cb[1];
        acc[2] += ca[2] * cb[2];
        acc[3] += ca[3] * cb[3];
        acc[4] += ca[4] * cb[4];
        acc[5] += ca[5] * cb[5];
        acc[6] += ca[6] * cb[6];
        acc[7] += ca[7] * cb[7];
    }
    (acc[0] + acc[1]) + (acc[2] + acc[3]) + (acc[4] + acc[5]) + (acc[6] + acc[7])
}
