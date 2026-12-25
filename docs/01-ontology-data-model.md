# 01 — Mô hình Dữ liệu Ontology Thuần Dữ liệu (Pure Data-Driven Bitemporal Hypergraph)

## 1. Động lực thiết kế: Thoát khỏi "Schema cứng theo nghiệp vụ"

Trong các hệ thống KMS truyền thống (bao gồm thế hệ đầu của `haily-kms`), mỗi khái niệm nghiệp vụ đều bị đóng cứng thành một bảng SQL riêng (`kms_facts`, `kms_entities`, `kms_concepts`, `kms_pages`, `kms_skills`, rồi chuẩn bị thêm `kms_rules`, `kms_frames`, `kms_operators`). Hậu quả:
- Mỗi lần thêm một loại đối tượng tri thức mới đều phải viết SQL migration, sửa enum/struct Rust, và viết thêm một `ForgetCleaner` riêng.
- Các thuộc tính bán cấu trúc của Khái niệm/Luật phải nhồi thành chuỗi JSON trong cột `TEXT` (`contrast_pairs`, `required_slots`, `boundary_criteria`), khiến DB không truy vấn hay suy diễn trực tiếp được.

**Tàng thư (`tangthu`)** áp dụng mô hình **Ontology Thuần Dữ liệu (Self-Describing Bitemporal Hypergraph)** kết hợp tinh hoa của **Datomic EAVT**, **RDF-star (Reified Statements)** và **Property Hypergraph / Frames**:
- Toàn bộ kho dữ liệu — kể cả **bản thân lược đồ Meta-Ontology** (`Type`, `Concept`, `Domain`, `Predicate`, `Slot`, `Frame`, `Rule`) — được biểu diễn bằng cùng **4 khái niệm nguyên tử** trong **đúng 5 bảng SQLite cố định vĩnh viễn**.

---

## 2. Không gian Định danh Thống nhất (`ObjectId` & `SymbolId`)

- **`ObjectId(u128)` (UUIDv7):** Dùng chung cho cả **`Node`** lẫn **`Claim`**.
  - Vì `Claim` cũng là một `ObjectId`, bất kỳ mệnh đề nào cũng có thể làm `subject_id` hoặc `object_ref` cho một mệnh đề khác (**mệnh đề nói về mệnh đề**):
    - *Phản bác:* `(claim_99, meta:disputes, claim_42)`
    - *Bổ sung chứng cứ:* `(claim_100, meta:supported_by, doc_pdf_page_7)`
    - *Xác nhận của chủ nhân:* `(claim_101, meta:confirmed_by, owner_principal)`
- **`SymbolId(u32)`:** Chỉ số nguyên dày đặc do `SymbolInterner` cấp phát khi biên dịch sang Arrow CSR và nạp vào RAM (`tangthu-ontology`), giữ kích thước mỗi mệnh đề trong RAM chỉ ~16 byte.

---

## 3. Lược đồ 5 Bảng Nguyên Tử Bất Biến (`ontology/ledger.sqlite`)

```sql
-- 1. Nhật ký giao dịch bất biến (Nguồn gốc, Quyền, Ngữ cảnh)
CREATE TABLE tx_log (
    tx_id           INTEGER PRIMARY KEY AUTOINCREMENT,
    timestamp_ms    INTEGER NOT NULL,
    actor_principal TEXT    NOT NULL,   -- "owner_ui" | "agent:haily" | "agent:claude-code" | "sync:fs"
    source_uri      TEXT    NOT NULL,   -- "file://notes/arch.md" | "haily://conversation/<uuid>/message/<id>"
    domain_id       BLOB    NOT NULL,   -- ObjectId (16 bytes) của Domain sở hữu giao dịch
    note            TEXT
);
CREATE INDEX idx_tx_source ON tx_log(source_uri);

-- 2. Mọi Thực thể, Khái niệm, Kiểu Meta, Tài liệu, Skill, Frame, Rule
CREATE TABLE nodes (
    id              BLOB    PRIMARY KEY, -- 16-byte ObjectId (UUIDv7 hoặc Meta ID 0x01..0xFF)
    kind_id         BLOB    NOT NULL,    -- ObjectId của Meta-Type (chính nó cũng là 1 dòng trong `nodes`!)
    domain_id       BLOB    NOT NULL,    -- ObjectId của Domain (ví dụ `general`, `work.project_a`, `law.labor`)
    slug            TEXT,                -- Tên định danh đọc được (unique trong domain khi live)
    created_tx      INTEGER NOT NULL REFERENCES tx_log(tx_id),
    archived_tx     INTEGER REFERENCES tx_log(tx_id)
);
CREATE UNIQUE INDEX idx_nodes_domain_slug ON nodes(domain_id, slug) WHERE slug IS NOT NULL AND archived_tx IS NULL;
CREATE INDEX idx_nodes_kind ON nodes(kind_id) WHERE archived_tx IS NULL;

-- 3. Mọi Mệnh đề khẳng định (Bitemporal & Reified — Append-Only)
CREATE TABLE claims (
    claim_id        BLOB    PRIMARY KEY, -- 16-byte ObjectId (dùng chung không gian ID với `nodes`)
    subject_id      BLOB    NOT NULL,    -- ObjectId của Node hoặc một Claim khác
    predicate_id    BLOB    NOT NULL,    -- ObjectId của Predicate (ví dụ `meta:sub_concept_of`, `gloss`, `has_salary`)
    value_kind      INTEGER NOT NULL,    -- 1=Ref(ObjectId), 2=Int(i64), 3=Float(f64), 4=Bool, 5=TextHash(32B)
    value_blob      BLOB,                -- 16B ObjectId hoặc 32B SHA-256 vào `text_fts`
    value_i64       INTEGER,
    value_f64       REAL,
    valid_from_ms   INTEGER,             -- NULL = vô hạn về quá khứ
    valid_until_ms  INTEGER,             -- NULL = còn hiệu lực đến hiện tại
    asserted_tx     INTEGER NOT NULL REFERENCES tx_log(tx_id),
    retracted_tx    INTEGER REFERENCES tx_log(tx_id),
    confidence_bps  INTEGER NOT NULL CHECK (confidence_bps BETWEEN 0 AND 10000),
    status          INTEGER NOT NULL     -- 0=Draft (Candidate Inbox), 1=Reviewed, 2=Retracted
);
CREATE INDEX idx_claims_spo ON claims(subject_id, predicate_id) WHERE retracted_tx IS NULL;
CREATE INDEX idx_claims_pos ON claims(predicate_id, value_blob) WHERE retracted_tx IS NULL AND value_kind = 1;
CREATE INDEX idx_claims_tx  ON claims(asserted_tx);

-- 4. Liên kết vai trò bậc N (Hyperedges / Semantic Frames / Operators cho Cortex)
CREATE TABLE role_bindings (
    claim_id        BLOB    NOT NULL REFERENCES claims(claim_id),
    role_id         BLOB    NOT NULL,    -- ObjectId của Role/Slot (ví dụ `role:agent`, `role:condition`, `role:penalty`)
    target_id       BLOB    NOT NULL,    -- ObjectId đích
    ordinal         INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (claim_id, role_id, target_id, ordinal)
);
CREATE INDEX idx_roles_target ON role_bindings(target_id, role_id);

-- 5. Kho văn bản khử trùng lặp nội dung & FTS5 tiếng Việt (không chứa vector BLOB!)
CREATE TABLE text_blobs (
    sha256          BLOB    PRIMARY KEY, -- 32-byte digest
    raw_text        TEXT    NOT NULL,
    folded_text     TEXT    NOT NULL     -- bỏ dấu + đ -> d phục vụ tìm kiếm tiếng Việt
);
CREATE VIRTUAL TABLE text_fts USING fts5(
    raw_text,
    folded_text,
    content='text_blobs',
    content_rowid='rowid',
    tokenize='unicode61'
);
```

---

## 4. Minh họa biểu diễn mọi loại Tri thức bằng đúng 5 bảng trên

### 4.1 Từ điển Khái niệm có phiên bản (`Concept Dictionary`)
Khái niệm `"công_nghệ"` ở domain `core`:
- `Node(id = concept_cong_nghe, kind = meta:Concept, domain = core, slug = "cong-nghe")`
- Các `Claim` gắn vào `concept_cong_nghe` (mang `valid_from_ms .. valid_until_ms` để hỗ trợ truy vấn `(concept_id, version)` theo mốc thời gian cho Cortex):
  - `(concept_cong_nghe, prop:label, "Công nghệ")`
  - `(concept_cong_nghe, prop:gloss, "Năng lực tạo ra và cải tiến sản phẩm/quy trình...")`
  - `(concept_cong_nghe, prop:not_meaning, "Không đồng nghĩa với đồ điện tử hay chỉ ngành CNTT")`
  - `(concept_cong_nghe, meta:disjoint_with, concept_do_dien_tu)` → Thay thế cột JSON `contrast_pairs`!
  - `(concept_cong_nghe, meta:required_slot, slot_quy_trinh)` → Thay thế cột JSON `required_slots`!
  - `(concept_cong_nghe, meta:sub_concept_of, concept_nang_luc)`

### 4.2 Quan hệ bậc $N$ (Frame / Quy tắc Pháp lý / Cortex Operators)
Ví dụ mệnh đề: *"Điều 15 quy định Hợp đồng A có mức phạt 5% nếu trễ hạn quá 7 ngày"*:
- 1 `Claim` đóng vai trò Frame: `(claim_f1, hop_dong_a, meta:has_frame, frame_che_tai)`
- Các `role_bindings` gắn với `claim_f1`:
  - `(claim_f1, role:legal_basis, dieu_15)`
  - `(claim_f1, role:penalty_rate, val_5_percent)`
  - `(claim_f1, role:trigger_condition, dieu_kien_tre_7_ngay)`

### 4.3 Luật suy diễn (`Rule`) lưu dưới dạng dữ liệu
- Luật chuỗi bậc 2 (`chain_rule`): `(rule_1, meta:chain_rule, pred_bac)` với `role_bindings`: `step_1 = pred_cha`, `step_2 = pred_anh`.
- Mọi bản ghi `Markdown Note` (`meta:Document`), `Skill` (`meta:Skill` với nội dung chuẩn `SKILL.md`), `Library PDF` đều là `Node` mang thuộc tính `prop:file_path` và `prop:content_sha256`.

### 4.4 Quy ước lưu quy tắc Cortex (AST nguyên khối + Chỉ mục Metadata)
- Cây biểu thức đệ quy của quy tắc quy phạm Cortex (`when`/`value`, `ge`, `scaled`, `shifted`, `overrides`, `reading_group_id`) **không được rã nhỏ** thành từng dòng EAVT trong `claims` và `role_bindings`.
- Mỗi lát cắt quy tắc (YAML/JSON chuẩn hóa) được giữ nguyên khối bất biến ở **Lớp 0** hoặc trong `text_blobs` định địa chỉ theo SHA-256; còn `ledger.sqlite` (`nodes`, `claims`, `role_bindings`) chỉ đánh chỉ mục **metadata và đồ thị quan hệ**: liên kết `support_set` → đơn vị văn bản luật đã ghim, đồ thị phụ thuộc `head` ↔ `input`, khoảng hiệu lực `valid_from_ms..valid_until_ms`, đồ thị sửa đổi luật (`lawgraph`), và nhãn phân tách trạng thái cổng biên dịch (`compiled_unreviewed` khi `status = 0 Draft` vs `compiled_verified` khi `status = 1 Reviewed`). Chi tiết xem [06-tri-architecture-haily-cortex-tangthu.md](06-tri-architecture-haily-cortex-tangthu.md).

---

## 5. Thu hồi Tri thức Phổ quát (`Universal Forget`) & Tường lửa Đa Agent

1. **Universal Forget theo `source_uri`:**
   - Khi Haily (hoặc người dùng) yêu cầu quên toàn bộ tri thức sinh ra từ `haily://conversation/<uuid>`:
   - Một giao dịch duy nhất tìm mọi `tx_id` trong `tx_log` khớp `source_uri LIKE 'haily://conversation/<uuid>%'`, cập nhật `retracted_tx = <new_tx>` trên mọi `claims` tương ứng và đánh dấu tombstone trên `DeltaGraph` / `hot_index`. **Không cần viết `ForgetCleaner` riêng cho từng loại bảng.**
2. **Candidate Quarantine (Chống AI ghi bừa vào Bộ não thứ 2):**
   - Mọi `Claim` do Agent bên ngoài đề xuất mặc định có `status = Draft (0)` và chỉ hiển thị trong **Hộp thư Duyệt (Candidate Inbox)** của `tangthu-app`.
   - Chỉ khi chủ nhân duyệt trên `tangthu-app` (hoặc cấp rõ quyền `direct_review_write` cho một domain cát-lập cụ thể), trạng thái mới chuyển sang `Reviewed (1)` và được đưa vào đồ thị suy diễn chính thức.
