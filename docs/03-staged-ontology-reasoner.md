# 03 — Não Suy Diễn Ontology 3 Nấc trong RAM (`CSR` → `ascent` → `datafrog`)

## 1. Triết lý: Làm chủ hoàn toàn, không phụ thuộc DB ngoại lai, phát triển tăng dần

Thay vì phụ thuộc vào `CozoDB` (upstream `cozodb/cozo` đã ngừng bảo trì từ cuối 2024, giấy phép MPL-2.0, dùng `DataValue` bọc heap tốn RAM và khó mang vết giải thích qua chu trình), **Tàng thư** xây dựng bộ máy suy diễn Ontology thuần Rust (`MPL-2.0`, 100% bản quyền gốc DXSL) trong crate `tangthu-ontology`, hoạt động trên chỉ số nguyên `SymbolId(u32)` dày đặc.

- Quy mô điển hình trong RAM: `100.000` Nodes + `500.000` Claims × 16 bytes ≈ **8–25 MB RAM** (thay vì 100–150 MB trên `DataValue`).
- Toàn bộ ẩn sau 1 trait duy nhất [`OntologyReasoner`](../crates/tangthu-ontology/src/lib.rs) để từng nấc có thể nâng cấp dần mà không ảnh hưởng tới `tangthu-daemon`, Haily hay `tangthu-app`.

---

## 2. Lộ trình tiến hóa 3 Nấc

### Nấc 1 (MVP v0.1): Đồ thị CSR `u32`, Personalized PageRank & Tìm kiếm Lai
- Nạp đồ thị từ `graph_csr.arrow` (`mmap`) + `DeltaGraph` và chỉ mục vector khái niệm (`concept_vectors.arrow` — vài nghìn vector chỉ ~10 MB).
- **Personalized PageRank (PPR) / Spreading Activation (~100 dòng Rust thuần):**
  - Khởi tạo phân bố năng lượng trên các nút hạt giống (từ kết quả FTS5 tiếng Việt + Vector ngữ nghĩa + các Khái niệm khớp trong câu hỏi).
  - Chạy 15–20 vòng lặp Power Iteration trực tiếp trên mảng `u32` CSR có trọng số theo `confidence_bps` và `domain_acl` → thời gian thực thi **`< 2 ms`** cho 500.000 cạnh.
- Kết hợp xếp hạng lai **RRF (FTS5 + Vector SIMD + PPR Graph Salience)** (kế thừa kinh nghiệm `S0/S1/S2` từ `haily-kms/src/graph_sim/`).

### Nấc 2 (v0.2): Suy diễn Ontology Chuẩn bằng `ascent` (`MIT`) + `ProofLattice`
Giải quyết **95% nhu cầu suy diễn Ontology bằng dữ liệu thuần** mà không cần biên dịch lại Rust mỗi khi thêm khái niệm/lĩnh vực mới, nhờ **~20 Meta-Rules theo chuẩn OWL 2 RL + Frame Dictionary**:

1. **Tầng Dữ liệu cơ sở (Base Facts sau khi lọc thời gian `as_of`):**
   - `base_edge(u32, u32, u32, ProofLattice)` (subject, predicate, object, proof)
   - `sub_concept(u32, u32)`, `sub_pred(u32, u32)`, `disjoint(u32, u32)`, `inverse(u32, u32)`, `transitive(u32)`, `symmetric(u32)`, `chain_rule(u32, u32, u32)`, `required_slot(u32, u32)`.
2. **Các Meta-Rules cốt lõi trong `ascent!`:**
   ```rust
   // Bao đóng bắc cầu phân cấp khái niệm & quan hệ
   sub_concept(a, c) <-- sub_concept(a, b), sub_concept(b, c);
   instance_of(x, c2, p) <-- instance_of(x, c1, p), sub_concept(c1, c2);

   // Kế thừa quan hệ, nghịch đảo, đối xứng, bắc cầu
   edge(x, p2, y, pr) <-- edge(x, p1, y, pr), sub_pred(p1, p2);
   edge(y, q, x, pr)  <-- edge(x, p, y, pr), inverse(p, q);
   edge(y, p, x, pr)  <-- edge(x, p, y, pr), symmetric(p);
   edge(x, p, z, pr3) <-- transitive(p), edge(x, p, y, pr1), edge(y, p, z, pr2),
                          if let Some(pr3) = pr1.compose(pr2);

   // Luật chuỗi bậc 2 hoàn toàn định nghĩa bằng DỮ LIỆU (chain_rule trong ledger.sqlite!)
   edge(x, p3, z, pr3) <-- chain_rule(p1, p2, p3), edge(x, p1, y, pr1), edge(y, p2, z, pr2),
                           if let Some(pr3) = pr1.compose(pr2);

   // Phát hiện mâu thuẫn khái niệm (`contrast_pairs` / `disjoint_with`)
   contradiction(x, c1, c2, pr3) <-- disjoint(c1, c2), instance_of(x, c1, pr1), instance_of(x, c2, pr2),
                                     if let Some(pr3) = pr1.compose(pr2);

   // Kiểm tra thiếu thuộc tính bắt buộc bằng Phủ định Phân tầng (Stratified Negation)
   has_slot(x, s) <-- edge(x, s, _, _);
   missing_slot(x, c, s) <-- instance_of(x, c, _), required_slot(c, s), !has_slot(x, s);
   ```
3. **Điểm vượt trội của `ProofLattice`:**
   - Tự động giao khoảng thời gian hiệu lực (`Validity::intersects`), tính độ tin cậy bảo thủ (`min`), và lưu tối đa `MAX_PROOF_SUPPORT = 8` chứng cứ gốc (`support_claims`) để hiển thị cây giải thích *"Tại sao Tàng thư suy ra kết luận này?"* trên giao diện Lipos và trả cho Cortex/Haily.
   - Bảo đảm hội tụ điểm bất động (fixpoint) ngay cả khi đồ thị có chu trình.

### Nấc 3 (v0.3): Trình biên dịch Luật Đồ thị Động trên `datafrog` (`MIT OR Apache-2.0`)
Khi người dùng nâng cao hoặc các module cần nạp các **luật đồ thị logic nhiều vế tổng quát** (`Rule` / `Frame` / bộ lọc ứng viên cho Cortex có dạng $H(\bar{x}) \leftarrow B_1 \land B_2 \land \dots \land \neg N_k$) lưu dưới dạng dữ liệu AST trong `ledger.sqlite`:
1. **Parser & Type-Binder (~200 dòng):** Chuyển AST luật thành tập nguyên tử trên `SymbolId(u32)`.
2. **Stratifier bằng Tarjan SCC (~80 dòng):** Kiểm tra tính hợp lệ của phủ định phân tầng (từ chối luật có chu trình đi qua phép phủ định) và sắp xếp các tầng đánh giá.
3. **Magic Sets Rewriter (~150 dòng):** Biến đổi luật theo nút mục tiêu đang truy vấn để chỉ suy diễn cục bộ quanh tập hạt giống thay vì toàn bộ kho tri thức.
4. **Datafrog Executor (~250 dòng):** Chạy vòng lặp `datafrog::Iteration` (`from_join`, `from_antijoin`) trên các bảng `Relation<(u32, u32)>` đã sắp xếp.

> **Ranh giới bắt buộc với Cortex (xem [06-tri-architecture-haily-cortex-tangthu.md](06-tri-architecture-haily-cortex-tangthu.md)):**
> Nấc 3 `datafrog` là động cơ Datalog **2 trị, thế giới đóng** trên `SymbolId(u32)`. Nó phục vụ truy vấn đồ thị tổng quát, liên kết khung ngữ nghĩa, lọc tập ứng viên quy tắc và kết hợp vị từ ảo (`*vec_similar`, `*fts_match`) — **tuyệt đối không thay thế hạt nhân suy luận quy phạm 3 trị tách trường hợp của Cortex** (vốn cần `IntDomain`, phép cắt `ge`, giá trị ký hiệu `scaled`/`shifted`, phân biệt `PARTIAL`/`UNRESOLVED`/`OUT_OF_SCOPE`, `overrides`, `reading_group_id` và định vị `blockers` trên đường găng), và **không** lan truyền `confidence_bps` vào kết luận quy phạm của Cortex.

---

## 3. Nguyên tắc Clean-Room & 3 Ý tưởng Học thuật Kế thừa

Để bảo toàn **100% bản quyền gốc clean-room thuộc DXSL (`MPL-2.0`, không vướng GPL hay mã ngoại lai)**, tuyệt đối không sao chép mã nguồn từ `cozodb/cozo` hay bất kỳ dự án thứ ba nào. Chỉ áp dụng độc lập 3 kỹ thuật khoa học máy tính công khai đã được chứng minh hiệu quả:
1. **Virtual Predicates (Vị từ ảo trong thân luật):** Cho phép luật Nấc 3 gọi nguồn sinh ngoài `*vec_similar(query_vec, top_k)` hoặc `*fts_match(query_str, top_k)` như một quan hệ đầu vào, nối thẳng tìm kiếm ngữ nghĩa với suy diễn đồ thị.
2. **Bitemporal Validity Pushdown:** Lọc lát cắt thời gian hiệu lực `(as_of_time_ms, as_of_tx)` ngay khi rút dữ liệu cơ sở vào `u32` relation trước vòng lặp fixpoint để bộ giải Datalog chạy trên đồ thị phẳng cực nhanh.
3. **Tarjan SCC Stratification & Magic Sets:** Chuẩn lý thuyết Datalog để vừa an toàn phủ định vừa không nổ bộ nhớ khi kho tri thức lớn dần.
