# 02 — Kiến trúc Lưu trữ 3 Lớp & Apache Arrow Feather v2 (`mmap`)

## 1. Tại sao tách 3 lớp vật lý?

Số đo thực tế trên `haily.db` ([ADR-0003](file:///D:/haily/docs/decisions/0003-split-vault-index-db.md)) chứng minh rằng việc nhét chung văn bản ghi chú, sổ cái quan hệ, và hàng trăm MB vector `f32` vào một file SQLite duy nhất gây ra 3 hệ lụy:
1. File DB phình lên 1,6 GB và thư mục backup phình lên > 20 GB (90% là chỉ mục dựng lại được).
2. Duyệt đồ thị nhiều bước trên B-Tree 4 KB của SQLite gây pointer-chasing chậm hơn mảng CSR trong RAM 50×–200×.
3. Nạp lại đồ thị HNSW và hàng trăm nghìn vector khi mở app tốn nhiều giây và ngốn > 1 GB RAM.

**Tàng thư** giải quyết triệt để bằng kiến trúc lưu trữ 3 lớp phân tách rõ **Dữ liệu gốc của con người / Sổ cái ACID / Chỉ mục Zero-Copy dẫn xuất**:

```text
<VaultRoot>/
├── notes/                     # [Lớp 0] File .md thật (YAML frontmatter + [[wikilinks]])
├── library/                   # [Lớp 0] Tài liệu gốc (PDF, Markdown, text)
├── ontology/
│   └── ledger.sqlite          # [Lớp 1] SQLite WAL 5 bảng nguyên tử + FTS5 (vài chục MB, backup chính)
└── hot_index/                 # [Lớp 2] 100% Derived Cache (xóa đi tự dựng lại, KHÔNG cần backup)
    ├── graph_csr.arrow        #   Arrow Feather v2 uncompressed `mmap`: Đồ thị CSR 2 chiều
    ├── doc_vectors.arrow      #   Arrow Feather v2 uncompressed `mmap`: Vector chunks 64-byte aligned
    └── concept_vectors.arrow  #   Arrow Feather v2 uncompressed `mmap`: Vector khái niệm/thực thể cốt lõi
```

---

## 2. Lớp 0 — Markdown Vault & Library (Đồng bộ 2 chiều)

- Mọi ghi chú người dùng tạo trong `tangthu-app` được ghi thành file `.md` thật trong `notes/` qua cơ chế ghi nguyên tử (`write temp → fsync → rename`).
- Frontmatter YAML gắn `id: <UUIDv7>`, `domain: <slug>`, `tags: [...]`, `concepts: [...]`. Nếu người dùng tạo file `.md` mới bằng editor ngoài (VS Code, Vim, Obsidian) chưa có `id`, watcher nền của `tangthu-daemon` tự gán `Node` theo đường dẫn tương đối và chỉ ghi `id` khi người dùng chỉnh sửa qua Tàng thư.
- Liên kết `[[khái niệm]]` / `[[ghi chú]]` được parser trích xuất thành các `Claim` `(doc_node, meta:links_to, target_node)` với `source_uri = "file://notes/<relpath>"`.

---

## 3. Lớp 1 — Sổ cái ACID `ontology/ledger.sqlite`

- Chế độ `PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;`.
- Chỉ chứa đúng 5 bảng đã đặc tả ở [01-ontology-data-model.md](01-ontology-data-model.md).
- **Tuyệt đối không lưu cột `embedding BLOB` trong SQLite.**
- **Sao lưu GFS:** Một bản sao `VACUUM INTO` của `ledger.sqlite` chỉ vài chục MB, chạy dưới 1 giây và giữ trọn 100% lịch sử Ontology, Khái niệm, Đồ thị và Provenance.

---

## 4. Lớp 2 — Apache Arrow Feather v2 (`arrow-ipc` + `memmap2`)

Sử dụng duy nhất 2 crate lá nhẹ của hệ sinh thái Apache Arrow là `arrow-array` và `arrow-ipc` (tuyệt đối **không kéo** `polars` hay `datafusion`), ghi ở chế độ **không nén (uncompressed IPC File Format / Feather v2)** với căn chỉnh bộ nhớ 64-byte để `memmap2` map thẳng các buffer từ đĩa vào không gian địa chỉ ảo mà **không tốn 1 phép copy hay deserialize nào**.

### 4.1 Schema `hot_index/graph_csr.arrow` (Đồ thị CSR hai chiều)

Gồm 3 RecordBatch chuẩn:
1. **Batch `symbol_table`:**
   - `symbol_id: UInt32` (dày đặc `0..N-1`)
   - `object_id: FixedSizeBinary(16)` (UUIDv7 gốc)
   - `kind_sym: UInt32`, `domain_sym: UInt32`
2. **Batch `forward_csr` (Duyệt xuôi $u \to v$):**
   - `offsets: UInt32` (độ dài $N+1$; các cạnh ra của nút `u` nằm tại `offsets[u]..offsets[u+1]`)
   - `targets: UInt32`
   - `predicates: UInt32`
   - `claim_syms: UInt32`
   - `confidence_bps: UInt16`
   - `valid_from_ms: Int64` (nullable), `valid_until_ms: Int64` (nullable)
   - `status: UInt8`
3. **Batch `reverse_csr` (Duyệt ngược $v \leftarrow u$ cho Backlinks $O(1)$):**
   - `rev_offsets: UInt32` (độ dài $N+1$)
   - `rev_sources: UInt32`
   - `rev_edge_idx: UInt32` (trỏ thẳng vào vị trí tương ứng của `forward_csr` để không nhân đôi metadata)

### 4.2 Schema `hot_index/doc_vectors.arrow` (Vector tài liệu lớn)
- `chunk_id: FixedSizeBinary(16)`
- `owner_sym: UInt32`
- `domain_sym: UInt32`
- `embedding: FixedSizeList(Float32, 768)` (mô hình `multilingual-e5-base`, L2-normalized)
- Nhờ `mmap`, kể cả khi kho tài liệu có `300.000` đoạn PDF (~900 MB), **thời gian khởi động `tangthu-daemon` là `< 1 ms`** và RAM tiêu thụ cố định gần như bằng 0 (OS tự quản lý page cache khi quét SIMD dot-product hoặc kết hợp chỉ mục HNSW trên `mmap`).

---

## 5. Bộ đệm ghi thời gian thực (`DeltaGraph`) & Compaction nguyên tử

Vì Feather v2 là định dạng bất biến (write-once), mọi thao tác ghi mới sau mốc `snapshot_tx_id` đi qua luồng 2 bước:
1. **Ghi bền vững ngay:** Ghi ACID vào `ontology/ledger.sqlite` (nhận `tx_id` mới).
2. **Cập nhật tức thì vào `DeltaGraph` trong RAM:**
   - `retracted_edges: RoaringBitmap` (đánh dấu các cạnh cũ trong `graph_csr.arrow` đã bị rút lại).
   - `added_edges: Vec<CompactEdge>` (các cạnh mới kể từ `snapshot_tx_id`).
   - Mọi phép đọc đều hợp nhất trong suốt `(mmap CSR - retracted_edges) ∪ added_edges`.
3. **Gộp nền lúc rảnh (Idle Compaction):** Khi `added_edges.len() + retracted_edges.len()` vượt ngưỡng (ví dụ 2.000 thay đổi hoặc sau 5 phút rảnh), worker nền tạo file `graph_csr.arrow.tmp`, `fsync`, rồi `rename` nguyên tử và hoán đổi con trỏ `Arc<MmapGraph>` qua `RwLock` không chặn người đọc.

---

## 6. Mốc cô lập `unsafe` duy nhất

Toàn bộ workspace `tangthu` bật `#![forbid(unsafe_code)]`, ngoại trừ duy nhất 1 module cô lập `tangthu-store/src/mmap_io.rs` (`#[allow(unsafe_code)]`) bọc lời gọi `memmap2::Mmap::map(&file)` trên các file `.arrow` chỉ-đọc, bất biến (vì compaction luôn viết file mới rồi `rename` nguyên tử chứ không bao giờ `truncate` hay ghi đè file đang `mmap` — bảo đảm an toàn không bao giờ gây `SIGBUS` trên Linux/macOS hay khóa lỗi trên Windows).
