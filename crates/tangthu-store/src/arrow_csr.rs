//! Zero-copy bidirectional CSR graph stored in uncompressed Apache Arrow Feather v2
//! (`hot_index/graph_csr.arrow`).
//!
//! Layout: 1-row uncompressed `RecordBatch` containing 5 `List` columns whose child arrays are
//! contiguous 64-byte-aligned Arrow primitive/struct buffers (`symbols`, `forward_offsets`,
//! `forward_edges`, `reverse_offsets`, `reverse_edges`), with schema metadata `snapshot_tx_id`.

use crate::error::StoreError;
use crate::mmap_io::MmapArrowFile;
use arrow_array::cast::AsArray;
use arrow_array::types::{Int64Type, UInt16Type, UInt32Type, UInt8Type};
use arrow_array::{
    Array, ArrayRef, FixedSizeBinaryArray, Int64Array, ListArray, RecordBatch, StructArray,
    UInt16Array, UInt32Array, UInt8Array,
};
use arrow_buffer::OffsetBuffer;
use arrow_ipc::writer::{FileWriter, IpcWriteOptions};
use arrow_schema::{DataType, Field, Fields, Schema};
use std::collections::HashMap;
use std::fs::File;
use std::path::Path;
use std::sync::Arc;
use tangthu_ontology::GraphEdge;
use tangthu_types::{ClaimStatus, ObjectId, SymbolId, TxId, Validity};

#[derive(Clone, Copy, Debug)]
pub struct SymbolMeta {
    pub symbol_id: SymbolId,
    pub object_id: ObjectId,
    pub kind_sym: SymbolId,
    pub domain_sym: SymbolId,
}

#[derive(Clone, Copy, Debug)]
pub struct CsrBuildEdge {
    pub source: SymbolId,
    pub target: SymbolId,
    pub predicate: SymbolId,
    pub claim_sym: SymbolId,
    pub confidence_bps: u16,
    pub validity: Validity,
    pub status: ClaimStatus,
}

fn graph_csr_schema(snapshot_tx_id: TxId) -> Arc<Schema> {
    let sym_fields = Fields::from(vec![
        Field::new("symbol_id", DataType::UInt32, false),
        Field::new("object_id", DataType::FixedSizeBinary(16), false),
        Field::new("kind_sym", DataType::UInt32, false),
        Field::new("domain_sym", DataType::UInt32, false),
    ]);
    let fwd_edge_fields = Fields::from(vec![
        Field::new("target", DataType::UInt32, false),
        Field::new("predicate", DataType::UInt32, false),
        Field::new("claim_sym", DataType::UInt32, false),
        Field::new("confidence_bps", DataType::UInt16, false),
        Field::new("valid_from_ms", DataType::Int64, true),
        Field::new("valid_until_ms", DataType::Int64, true),
        Field::new("status", DataType::UInt8, false),
    ]);
    let rev_edge_fields = Fields::from(vec![
        Field::new("source", DataType::UInt32, false),
        Field::new("edge_idx", DataType::UInt32, false),
    ]);

    let mut metadata = HashMap::new();
    metadata.insert("snapshot_tx_id".to_string(), snapshot_tx_id.0.to_string());

    Arc::new(Schema::new_with_metadata(
        vec![
            Field::new(
                "symbols",
                DataType::List(Arc::new(Field::new(
                    "item",
                    DataType::Struct(sym_fields),
                    false,
                ))),
                false,
            ),
            Field::new(
                "forward_offsets",
                DataType::List(Arc::new(Field::new("item", DataType::UInt32, false))),
                false,
            ),
            Field::new(
                "forward_edges",
                DataType::List(Arc::new(Field::new(
                    "item",
                    DataType::Struct(fwd_edge_fields),
                    false,
                ))),
                false,
            ),
            Field::new(
                "reverse_offsets",
                DataType::List(Arc::new(Field::new("item", DataType::UInt32, false))),
                false,
            ),
            Field::new(
                "reverse_edges",
                DataType::List(Arc::new(Field::new(
                    "item",
                    DataType::Struct(rev_edge_fields),
                    false,
                ))),
                false,
            ),
        ],
        metadata,
    ))
}

/// Writes a bidirectional CSR graph into an uncompressed 64-byte-aligned Arrow Feather v2 file
/// and fsyncs before returning.
pub fn write_graph_csr_arrow(
    path: &Path,
    snapshot_tx_id: TxId,
    symbols: &[SymbolMeta],
    edges: &[CsrBuildEdge],
) -> Result<(), StoreError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let n = symbols.len();
    let e = edges.len();

    // 1. Build forward CSR buckets sorted by source symbol
    let mut fwd_counts = vec![0u32; n];
    let mut rev_counts = vec![0u32; n];
    for edge in edges {
        let s = edge.source.0 as usize;
        let t = edge.target.0 as usize;
        if s < n && t < n {
            fwd_counts[s] += 1;
            rev_counts[t] += 1;
        }
    }

    let mut fwd_offsets = vec![0u32; n + 1];
    let mut rev_offsets = vec![0u32; n + 1];
    for i in 0..n {
        fwd_offsets[i + 1] = fwd_offsets[i] + fwd_counts[i];
        rev_offsets[i + 1] = rev_offsets[i] + rev_counts[i];
    }
    let valid_edge_count = fwd_offsets[n] as usize;

    let mut fwd_cursor = fwd_offsets[..n].to_vec();
    let mut targets = vec![0u32; valid_edge_count];
    let mut predicates = vec![0u32; valid_edge_count];
    let mut claim_syms = vec![0u32; valid_edge_count];
    let mut confidences = vec![0u16; valid_edge_count];
    let mut valid_froms: Vec<Option<i64>> = vec![None; valid_edge_count];
    let mut valid_untils: Vec<Option<i64>> = vec![None; valid_edge_count];
    let mut statuses = vec![0u8; valid_edge_count];

    let mut rev_cursor = rev_offsets[..n].to_vec();
    let mut rev_sources = vec![0u32; valid_edge_count];
    let mut rev_edge_idxs = vec![0u32; valid_edge_count];

    for edge in edges {
        let s = edge.source.0 as usize;
        let t = edge.target.0 as usize;
        if s >= n || t >= n {
            continue;
        }
        let pos = fwd_cursor[s] as usize;
        fwd_cursor[s] += 1;
        targets[pos] = edge.target.0;
        predicates[pos] = edge.predicate.0;
        claim_syms[pos] = edge.claim_sym.0;
        confidences[pos] = edge.confidence_bps;
        valid_froms[pos] = edge.validity.valid_from;
        valid_untils[pos] = edge.validity.valid_until;
        statuses[pos] = edge.status.to_u8();

        let rpos = rev_cursor[t] as usize;
        rev_cursor[t] += 1;
        rev_sources[rpos] = edge.source.0;
        rev_edge_idxs[rpos] = pos as u32;
    }

    let _ = e;
    let schema = graph_csr_schema(snapshot_tx_id);

    // Symbols struct array
    let sym_ids = Arc::new(UInt32Array::from_iter_values(
        symbols.iter().map(|s| s.symbol_id.0),
    )) as ArrayRef;
    let obj_bytes_vec: Vec<[u8; 16]> = symbols.iter().map(|s| s.object_id.to_be_bytes()).collect();
    let obj_ids = Arc::new(
        FixedSizeBinaryArray::try_from_iter(obj_bytes_vec.iter().map(|b| b.as_slice()))?,
    ) as ArrayRef;
    let kind_syms = Arc::new(UInt32Array::from_iter_values(
        symbols.iter().map(|s| s.kind_sym.0),
    )) as ArrayRef;
    let dom_syms = Arc::new(UInt32Array::from_iter_values(
        symbols.iter().map(|s| s.domain_sym.0),
    )) as ArrayRef;

    let sym_fields = match schema.field(0).data_type() {
        DataType::List(inner) => match inner.data_type() {
            DataType::Struct(f) => f.clone(),
            _ => unreachable!(),
        },
        _ => unreachable!(),
    };
    let sym_struct = Arc::new(StructArray::try_new(
        sym_fields,
        vec![sym_ids, obj_ids, kind_syms, dom_syms],
        None,
    )?) as ArrayRef;
    let symbols_list = Arc::new(ListArray::new(
        Arc::new(Field::new("item", sym_struct.data_type().clone(), false)),
        OffsetBuffer::new(vec![0i32, n as i32].into()),
        sym_struct,
        None,
    )) as ArrayRef;

    // Forward offsets list
    let fwd_off_arr = Arc::new(UInt32Array::from(fwd_offsets)) as ArrayRef;
    let fwd_off_list = Arc::new(ListArray::new(
        Arc::new(Field::new("item", DataType::UInt32, false)),
        OffsetBuffer::new(vec![0i32, (n + 1) as i32].into()),
        fwd_off_arr,
        None,
    )) as ArrayRef;

    // Forward edges struct list
    let fwd_edge_fields = match schema.field(2).data_type() {
        DataType::List(inner) => match inner.data_type() {
            DataType::Struct(f) => f.clone(),
            _ => unreachable!(),
        },
        _ => unreachable!(),
    };
    let fwd_edge_struct = Arc::new(StructArray::try_new(
        fwd_edge_fields,
        vec![
            Arc::new(UInt32Array::from(targets)) as ArrayRef,
            Arc::new(UInt32Array::from(predicates)) as ArrayRef,
            Arc::new(UInt32Array::from(claim_syms)) as ArrayRef,
            Arc::new(UInt16Array::from(confidences)) as ArrayRef,
            Arc::new(Int64Array::from(valid_froms)) as ArrayRef,
            Arc::new(Int64Array::from(valid_untils)) as ArrayRef,
            Arc::new(UInt8Array::from(statuses)) as ArrayRef,
        ],
        None,
    )?) as ArrayRef;
    let fwd_edges_list = Arc::new(ListArray::new(
        Arc::new(Field::new(
            "item",
            fwd_edge_struct.data_type().clone(),
            false,
        )),
        OffsetBuffer::new(vec![0i32, valid_edge_count as i32].into()),
        fwd_edge_struct,
        None,
    )) as ArrayRef;

    // Reverse offsets list
    let rev_off_arr = Arc::new(UInt32Array::from(rev_offsets)) as ArrayRef;
    let rev_off_list = Arc::new(ListArray::new(
        Arc::new(Field::new("item", DataType::UInt32, false)),
        OffsetBuffer::new(vec![0i32, (n + 1) as i32].into()),
        rev_off_arr,
        None,
    )) as ArrayRef;

    // Reverse edges struct list
    let rev_edge_fields = match schema.field(4).data_type() {
        DataType::List(inner) => match inner.data_type() {
            DataType::Struct(f) => f.clone(),
            _ => unreachable!(),
        },
        _ => unreachable!(),
    };
    let rev_edge_struct = Arc::new(StructArray::try_new(
        rev_edge_fields,
        vec![
            Arc::new(UInt32Array::from(rev_sources)) as ArrayRef,
            Arc::new(UInt32Array::from(rev_edge_idxs)) as ArrayRef,
        ],
        None,
    )?) as ArrayRef;
    let rev_edges_list = Arc::new(ListArray::new(
        Arc::new(Field::new(
            "item",
            rev_edge_struct.data_type().clone(),
            false,
        )),
        OffsetBuffer::new(vec![0i32, valid_edge_count as i32].into()),
        rev_edge_struct,
        None,
    )) as ArrayRef;

    let batch = RecordBatch::try_new(
        Arc::clone(&schema),
        vec![
            symbols_list,
            fwd_off_list,
            fwd_edges_list,
            rev_off_list,
            rev_edges_list,
        ],
    )?;

    let opts = IpcWriteOptions::try_new(64, false, arrow_ipc::MetadataVersion::V5)?;
    let file = File::create(path)?;
    let mut writer = FileWriter::try_new_with_options(file, &schema, opts)?;
    writer.write(&batch)?;
    writer.finish()?;
    let inner_file = writer.into_inner()?;
    inner_file.sync_all()?;
    Ok(())
}

/// Zero-copy memory-mapped CSR graph backed by `hot_index/graph_csr.arrow`.
#[derive(Debug)]
pub struct MmapCsrGraph {
    _file: MmapArrowFile,
    snapshot_tx_id: TxId,
    // Kept as decoded zero-copy Arrow arrays referencing the mmap buffer directly
    sym_objects: FixedSizeBinaryArray,
    sym_kinds: UInt32Array,
    sym_domains: UInt32Array,
    fwd_offsets: UInt32Array,
    fwd_targets: UInt32Array,
    fwd_predicates: UInt32Array,
    fwd_claim_syms: UInt32Array,
    fwd_confidences: UInt16Array,
    fwd_valid_from: Int64Array,
    fwd_valid_until: Int64Array,
    fwd_status: UInt8Array,
    rev_offsets: UInt32Array,
    rev_sources: UInt32Array,
    rev_edge_idxs: UInt32Array,
    obj_to_sym: HashMap<ObjectId, SymbolId>,
    claim_to_edge_idx: HashMap<ObjectId, u32>,
}

impl MmapCsrGraph {
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        let file = MmapArrowFile::open(path)?;
        let batches = file.read_batches_zero_copy()?;
        let batch = batches
            .first()
            .ok_or_else(|| StoreError::InvalidData("graph_csr.arrow contains 0 batches".into()))?;
        let snapshot_tx_id = batch
            .schema()
            .metadata()
            .get("snapshot_tx_id")
            .and_then(|s| s.parse::<u64>().ok())
            .map(TxId)
            .unwrap_or(TxId(0));

        let sym_struct = batch.column(0).as_list::<i32>().values().as_struct();
        let sym_objects = sym_struct
            .column(1)
            .as_fixed_size_binary()
            .clone();
        let sym_kinds = sym_struct.column(2).as_primitive::<UInt32Type>().clone();
        let sym_domains = sym_struct.column(3).as_primitive::<UInt32Type>().clone();

        let fwd_offsets = batch
            .column(1)
            .as_list::<i32>()
            .values()
            .as_primitive::<UInt32Type>()
            .clone();
        let fwd_struct = batch.column(2).as_list::<i32>().values().as_struct();
        let fwd_targets = fwd_struct.column(0).as_primitive::<UInt32Type>().clone();
        let fwd_predicates = fwd_struct.column(1).as_primitive::<UInt32Type>().clone();
        let fwd_claim_syms = fwd_struct.column(2).as_primitive::<UInt32Type>().clone();
        let fwd_confidences = fwd_struct.column(3).as_primitive::<UInt16Type>().clone();
        let fwd_valid_from = fwd_struct.column(4).as_primitive::<Int64Type>().clone();
        let fwd_valid_until = fwd_struct.column(5).as_primitive::<Int64Type>().clone();
        let fwd_status = fwd_struct.column(6).as_primitive::<UInt8Type>().clone();

        let rev_offsets = batch
            .column(3)
            .as_list::<i32>()
            .values()
            .as_primitive::<UInt32Type>()
            .clone();
        let rev_struct = batch.column(4).as_list::<i32>().values().as_struct();
        let rev_sources = rev_struct.column(0).as_primitive::<UInt32Type>().clone();
        let rev_edge_idxs = rev_struct.column(1).as_primitive::<UInt32Type>().clone();

        let n = sym_objects.len();
        let mut obj_to_sym = HashMap::with_capacity(n);
        for i in 0..n {
            if let Ok(oid) = ObjectId::from_slice(sym_objects.value(i)) {
                obj_to_sym.insert(oid, SymbolId(i as u32));
            }
        }

        let e = fwd_claim_syms.len();
        let mut claim_to_edge_idx = HashMap::with_capacity(e);
        for idx in 0..e {
            let csym = fwd_claim_syms.value(idx) as usize;
            if csym < n {
                if let Ok(cid) = ObjectId::from_slice(sym_objects.value(csym)) {
                    claim_to_edge_idx.insert(cid, idx as u32);
                }
            }
        }

        Ok(Self {
            _file: file,
            snapshot_tx_id,
            sym_objects,
            sym_kinds,
            sym_domains,
            fwd_offsets,
            fwd_targets,
            fwd_predicates,
            fwd_claim_syms,
            fwd_confidences,
            fwd_valid_from,
            fwd_valid_until,
            fwd_status,
            rev_offsets,
            rev_sources,
            rev_edge_idxs,
            obj_to_sym,
            claim_to_edge_idx,
        })
    }

    pub fn snapshot_tx_id(&self) -> TxId {
        self.snapshot_tx_id
    }

    pub fn symbol_count(&self) -> usize {
        self.sym_objects.len()
    }

    pub fn edge_count(&self) -> usize {
        self.fwd_targets.len()
    }

    pub fn get_symbol(&self, id: ObjectId) -> Option<SymbolId> {
        self.obj_to_sym.get(&id).copied()
    }

    pub fn resolve_object(&self, sym: SymbolId) -> Option<ObjectId> {
        let i = sym.0 as usize;
        if i >= self.sym_objects.len() {
            return None;
        }
        ObjectId::from_slice(self.sym_objects.value(i)).ok()
    }

    pub fn node_kind(&self, sym: SymbolId) -> Option<SymbolId> {
        let i = sym.0 as usize;
        (i < self.sym_kinds.len()).then(|| SymbolId(self.sym_kinds.value(i)))
    }

    pub fn node_domain(&self, sym: SymbolId) -> Option<SymbolId> {
        let i = sym.0 as usize;
        (i < self.sym_domains.len()).then(|| SymbolId(self.sym_domains.value(i)))
    }

    pub fn edge_index_for_claim(&self, claim_id: ObjectId) -> Option<u32> {
        self.claim_to_edge_idx.get(&claim_id).copied()
    }

    pub fn forward_range(&self, u: SymbolId) -> std::ops::Range<usize> {
        let i = u.0 as usize;
        if i + 1 >= self.fwd_offsets.len() {
            return 0..0;
        }
        let start = self.fwd_offsets.value(i) as usize;
        let end = self.fwd_offsets.value(i + 1) as usize;
        start..end
    }

    pub fn reverse_range(&self, v: SymbolId) -> std::ops::Range<usize> {
        let i = v.0 as usize;
        if i + 1 >= self.rev_offsets.len() {
            return 0..0;
        }
        let start = self.rev_offsets.value(i) as usize;
        let end = self.rev_offsets.value(i + 1) as usize;
        start..end
    }

    pub fn edge_at(&self, source: SymbolId, edge_idx: usize) -> GraphEdge {
        let vf = (!self.fwd_valid_from.is_null(edge_idx)).then(|| self.fwd_valid_from.value(edge_idx));
        let vu =
            (!self.fwd_valid_until.is_null(edge_idx)).then(|| self.fwd_valid_until.value(edge_idx));
        GraphEdge {
            source,
            target: SymbolId(self.fwd_targets.value(edge_idx)),
            predicate: SymbolId(self.fwd_predicates.value(edge_idx)),
            claim_sym: SymbolId(self.fwd_claim_syms.value(edge_idx)),
            confidence_bps: self.fwd_confidences.value(edge_idx),
            validity: Validity {
                valid_from: vf,
                valid_until: vu,
            },
            status: ClaimStatus::from_u8(self.fwd_status.value(edge_idx))
                .unwrap_or(ClaimStatus::Reviewed),
        }
    }

    pub fn reverse_entry(&self, rev_pos: usize) -> (SymbolId, u32) {
        (
            SymbolId(self.rev_sources.value(rev_pos)),
            self.rev_edge_idxs.value(rev_pos),
        )
    }
}
