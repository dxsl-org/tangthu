# 06 — Kiến trúc 3 cực: Phân vai & Phối hợp Tàng thư ↔ Haily ↔ Cortex

- **Trạng thái:** Đã chốt (2026-12-25)
- **Tài liệu đối ứng:**
  - Phía Cortex: [ADR 0004 — Kiến trúc 3 cực & Tách Cortex thành dự án độc lập](file:///D:/cortex/docs/decisions/0004-tri-architecture-and-standalone-cortex.md)
  - Phía Haily: [ADR-0004 — Kiến trúc 3 cực Haily ↔ Cortex ↔ Tàng thư](file:///D:/haily/docs/decisions/0004-tri-architecture-haily-cortex-tangthu.md)

---

## 1. Bối cảnh & Quyết định tách thành 3 dự án độc lập

1. **Tách KMS khỏi Haily thành `D:\tangthu`:** Toàn bộ tri thức dùng chung (ghi chú Markdown, thư viện PDF, từ điển khái niệm, đồ thị thực thể, vector tìm kiếm và suy diễn ontology) tách khỏi `haily.db` sang mô hình 5 bảng SQLite nguyên tử + Arrow Feather v2 (`mmap`) + bộ suy diễn 3 nấc ([05-haily-integration-and-db-impact.md](05-haily-integration-and-db-impact.md)).
2. **Tách `cortex` thành một dự án độc lập sau khi hoàn tất PoC Python (`D:\LLM\cortex`):**
   - Trước đây [ADR 0002](file:///D:/cortex/docs/decisions/0002-thinking-engine-integration-with-cus.md) và [ADR 0003](file:///D:/cortex/docs/decisions/0003-three-step-roadmap-and-open-source-cus.md) giả định Thinking Engine (`cortex`) sẽ được port thẳng vào bên trong `D:\haily/` (mô hình 2 cực).
   - Khi `tangthu` tách riêng và lộ rõ vai trò hạt nhân suy luận quy phạm + cổng biên dịch, hệ thống chuyển sang **kiến trúc 3 cực độc lập**: **`tangthu` ↔ `haily` ↔ `cortex`**.
   - Trong giai đoạn hoàn tất PoC Python hiện tại, `D:\LLM\cortex` vẫn giữ nguyên kho YAML cục bộ (`thinking/kms/rules/`, `vocabulary.yaml`, `feedback/`) làm hợp đồng Lớp 0 để bảo vệ cổng biên dịch đang đóng băng; việc tách thành dự án/repo độc lập và nối thẳng với Tàng thư diễn ra sau khi xong PoC Python.

---

## 2. Bảng phân vai 3 cực

| Dự án | Vai trò trung tâm | Sở hữu chính | TUYỆT ĐỐI KHÔNG làm |
|---|---|---|---|
| **`tangthu`** (Tàng thư) | Nền tảng tri thức, Ontology, Bộ nhớ dài hạn, Embedding & Giao diện duyệt người dùng | Lưu trữ 3 lớp (Lớp 0 `notes/` + `library/` + lát cắt quy tắc; Lớp 1 `ontology/ledger.sqlite` 5 bảng + FTS5 VN; Lớp 2 `hot_index/*.arrow` `mmap`); Từ điển Khái niệm có phiên bản (`Concept`, `gloss`, `not_meaning`, `disjoint_with`, `required_slot`, `valid_from_ms..valid_until_ms`); tìm kiếm lai (FTS5 + Vector + PPR); Nấc 2 `ascent` OWL 2 RL + `ProofLattice`; Nấc 3 `datafrog` cho luật đồ thị tổng quát & lọc ứng viên; `Candidate Inbox` (`Draft → Reviewed`) trên `tangthu-app` (Lipos); `DomainAcl`; `Universal Forget` theo `source_uri`; dịch vụ `tangthu.embed()` (`multilingual-e5-base`). | **Không** thực thi quy tắc quy phạm 3 trị tách trường hợp của Cortex; **không** lan truyền `ProofLattice.confidence_bps` vào kết luận quy tắc Cortex (`D-05`, `D-33`); **không** băm nát cây AST biểu thức quy tắc (`when`/`value`) thành các dòng EAVT rời rạc trong `claims`/`role_bindings`. |
| **`cortex`** (Dự án riêng sau PoC Python) | Động cơ tư duy & suy luận quy phạm 3 trị tất định | Hạt nhân diễn giải trừu tượng 3 trị kèm tách trường hợp (`P`: `IntDomain`, phép cắt `ge`, `scaled`/`shifted`, `PARTIAL`/`UNRESOLVED`/`OUT_OF_SCOPE`, `overrides`, `reading_group_id`, `presuppositions`); sinh cây chứng minh (`SC1–SC4`) & định vị biến thiếu trên đường găng (`blockers`); cổng biên dịch tĩnh (`assurance`: 7 phép kiểm, phủ 2 chiều, đột biến, Z3 lúc Ngủ); tầng quyết định (`decide`: expectimax/cây quyết định khi đã có sở cứ); dây chuyền biên soạn lúc Ngủ (`naming` → `drafting` & `consensus` → `feedback` hồi quy). | **Không** tự quản lý vòng lặp hội thoại, tool OS/shell, hay runtime agent (`haily`); **không** dựng lại kho ghi chú Markdown, kho PDF, vector index hay giao diện duyệt người dùng (`tangthu`). |
| **`haily`** | Runtime Agent & Bộ điều phối cứng (*Engine-led*) | `haily-daemon`, `haily.db` OLTP thuần túy (hội thoại, lượt chạy, checkpoint/undo, approvals, `sensor_choices`, `group_domain_pins`, `tangthu_outbox`); **điều phối cứng Engine-led** (không giao miền đã có lõi cho LLM tự gọi ReAct tool tùy ý); cảm biến mô hình quyết định `L2` (`decide::Service`); gọi LLM sinh chữ bị ràng buộc theo cây chứng minh của Cortex; đồng bộ `tangthu_outbox` bảo đảm *at-least-once / idempotent* (`soft_delete` → `Universal Forget`). | **Không** giữ kho KMS/vault/vector chunks (`haily-kms`, `ATTACH haily-index.db`, cửa sổ WebView2 `KMS_WINDOW`); **không** chứa mã nguồn hạt nhân suy luận quy phạm bên trong sau khi `cortex` tách thành dự án riêng. |

---

## 3. Ba ranh giới cứng giữa Tàng thư và Cortex

### Ranh giới 1: Nấc 3 (`datafrog`) của Tàng thư ≠ Hạt nhân 3 trị của Cortex
- `datafrog` (Nấc 3) và `ascent` (Nấc 2) trong `tangthu-ontology` là máy Datalog **2 trị, thế giới đóng** trên `SymbolId(u32)` (`from_join`, `from_antijoin`), tối ưu cho đồ thị tri thức tổng quát, liên kết khung ngữ nghĩa, lọc ứng viên quy tắc/khái niệm và kết hợp vị từ ảo (`*vec_similar`, `*fts_match`).
- Hạt nhân của Cortex cần **3 trị kèm tách trường hợp** (`IntDomain`, cắt miền `ge`, giá trị ký hiệu `scaled`/`shifted`, tách rạch ròi `PARTIAL` vs `UNRESOLVED` vs `OUT_OF_SCOPE`, chuỗi ghi đè `overrides`, `reading_group_id`, tiền đề và tập `blockers` tối thiểu). Datalog 2 trị không biểu diễn trung thực được ngữ nghĩa này.
- Ngoài ra, `ProofLattice` của Tàng thư tính `min(confidence_bps)` dọc đường suy diễn; trong khi Cortex cấm tuyệt đối việc pha điểm tin cậy/xác suất vào quá trình áp quy tắc (`D-05`, `D-33`: số lượt đồng thuận `M19` chỉ là tần suất đọc, không phải xác suất).

### Ranh giới 2: Lưu AST quy tắc nguyên khối (Lớp 0 / `text_blobs`) + Chỉ mục Metadata (Lớp 1)
- Cây biểu thức quy tắc (`when`/`value` đệ quy) **không bị rã** thành từng hàng `claims` + `role_bindings` trong `ledger.sqlite`.
- Quy tắc đã chuẩn hóa (YAML/JSON slice) được lưu thành khối bất biến ở **Lớp 0** hoặc trong `text_blobs` định địa chỉ bằng SHA-256.
- `ledger.sqlite` chỉ đánh chỉ mục metadata và đồ thị liên kết: `support_set` → điều khoản nguồn luật ghim hash, đồ thị phụ thuộc `head` ↔ `input`, khoảng hiệu lực bitemporal (`valid_from_ms..valid_until_ms`), cạnh sửa đổi luật (`lawgraph`), và lịch sử duyệt qua `tx_log`.

### Ranh giới 3: Tách rạch ròi trạng thái cổng biên dịch và trạng thái duyệt (`D-30`, `D-37`)
- Trong [01-ontology-data-model.md](01-ontology-data-model.md), `claims.status` có 3 giá trị (`0=Draft, 1=Reviewed, 2=Retracted`). Để giữ bất biến `D-30` (quy tắc chưa được chuyên gia duyệt chỉ được hỏi và xuất kịch bản nháp, không được kết luận "tất yếu") và `D-37` (AI/sổ phản hồi không tự ghi vào kho đã duyệt), mỗi ứng viên quy tắc/từ vựng Cortex trong Tàng thư mang thêm nhãn trạng thái cổng biên dịch:
  1. **`draft_failed_gate`**: trượt kiểm cục bộ hoặc cổng biên dịch Cortex — bị chặn, không đưa vào dùng.
  2. **`compiled_unreviewed`** (`claims.status = 0 Draft` trong Candidate Inbox): đã qua 7 phép kiểm cổng biên dịch, đang chờ chuyên gia duyệt — chỉ được dùng để dò hỏi và sinh kịch bản nháp.
  3. **`compiled_verified`** (`claims.status = 1 Reviewed`, ghi dấu `tx_log` của chuyên gia): đã kiểm định — được phép ra kết luận tất yếu ở Luồng Thức.
  4. **`retracted`** (`claims.status = 2 Retracted`): bị thu hồi hoặc hết hiệu lực do sửa đổi luật.

---

## 4. Hai luồng phối hợp vận hành 3 bên

### Luồng A — Lúc Thức (Online Runtime Turn)

```text
Người dùng ──(lời kể / câu hỏi)──▶ [ Haily: Engine-led Orchestrator ]
                                       │
   1. IPC (< 2 ms, DomainAcl, as_of)   ├──▶ [ tangthu-daemon ]
      ◀── SubgraphContextBundle ───────┤    (Khái niệm, not_meaning, mâu thuẫn,
          (nháp/đã duyệt tách rõ)      │     văn bản luật ghim, tham chiếu slice)
                                       │
   2. Miền có lõi: gọi bắt buộc        ├──▶ [ Cortex Kernel (3 trị, độc lập) ]
      ◀── blockers (đường găng) ───────┤    (chỉ compiled_verified cho "tất yếu";
   3. Vòng Pull L2 (cảm biến Haily     │     compiled_unreviewed theo D-30)
      + tangthu.embed() → obs span) ───┤
      ──▶ nạp vào Cortex tới fixpoint ─┤
      ◀── Answer (D-10′ + cây CM) ─────┘
                                       │
   4. LLM sinh chữ bám cây chứng minh ─┴──▶ Trả lời người dùng (+ deep-link tangthu://)
   5. Nếu xóa chat / phản hồi sai ────▶ Haily ghi `tangthu_outbox` (cùng tx `haily.db`)
                                         ──▶ `tangthu`: Universal Forget hoặc Draft Inbox
```

1. **Haily** nhận lời kể, gọi `tangthu-daemon` (`tangthu_get_context` qua Named Pipe/UDS, giới hạn bởi `DomainAcl` và mốc thời gian `as_of_time_ms`) để lấy khái niệm chuẩn hóa, cảnh báo hiểu nhầm (`not_meaning`), phát hiện mâu thuẫn/thiếu slot từ Nấc 2 `ascent`, văn bản luật đã ghim và danh sách lát cắt quy tắc đủ điều kiện.
2. Với miền đã có lõi quy phạm, **Haily** bắt buộc đi qua **Cortex** (tầng Engine-led, không cho LLM bỏ qua).
3. **Vòng Pull `L2`:** **Cortex** trả về tập `blockers` trên đường găng; **Haily** chạy cảm biến mô hình quyết định `L2` (có thể dùng lại `tangthu.embed()` để tránh nạp 2 lần ONNX) trích xuất quan sát kèm `exact_span` và 4 chỉ mục (hoặc `UNKNOWN`) rồi nạp lại vào **Cortex** tới điểm bất động.
4. **Cortex** trả về kết cấu câu trả lời theo 4 trạng thái `D-10′`, cây chứng minh trỏ đúng điểm/khoản, hoặc tối đa 3 câu hỏi mục tiêu.
5. **Haily** dùng LLM sinh chữ bị khóa theo cây chứng minh để diễn đạt, gắn deep-link `tangthu://object/<id>` tới đối tượng nguồn.
6. Khi người dùng xóa cuộc trò chuyện hoặc báo sai: **Haily** ghi nguyên tử vào `tangthu_outbox` trong `haily.db`; worker nền đẩy sang **Tàng thư** lệnh `forget_source_prefix` hoặc phiếu phản hồi vào **Candidate Inbox** (không bao giờ sửa thẳng quy tắc đã duyệt).

### Luồng B — Lúc Ngủ (Offline Compilation, Consensus & Human Review)

```text
Văn bản luật / Sửa đổi / Bản án (Lớp 0 `library/` + `valid_from/until` + `lawgraph`)
   │
   ▼
[ Cortex Sleep Pipeline ] (đọc văn bản ghim & Concept Dictionary từ Tàng thư)
   │  naming (khóa từ vựng) → drafting K lượt & consensus → assurance gate → feedback check
   ▼
[ tangthu Candidate Inbox ] (`status = Draft`, `gate_status = compiled_unreviewed`)
   │  (kèm lát cắt YAML/JSON SHA-256, `support_set`, ca phân biệt `consensus`)
   ▼
[ Chuyên gia / Chủ nhân duyệt trên `tangthu-app` (Lipos) ]
   │  xem Proof trace + ca phân biệt + Dispute
   ▼
`status = Reviewed` (`compiled_verified` trong `ledger.sqlite` + `tx_log`) ──▶ Sẵn sàng cho Luồng A
```

---

## 5. Lộ trình đồng bộ

1. **Đã tách `cortex` sang dự án độc lập `D:\cortex` (`2026-12-25`):** PoC Python của `cortex` đã hoàn tất (`852 passed, 7 skipped`), gỡ phụ thuộc `../cus` và mở kho độc lập tại [D:\cortex\README.md](file:///D:/cortex/README.md) (tài liệu kiến trúc [01-tri-architecture-and-roadmap.md](file:///D:/cortex/docs/01-tri-architecture-and-roadmap.md)). Trong lúc chờ port sang Rust, `D:\cortex` giữ kho YAML `thinking/kms/rules/`, `vocabulary.yaml`, `feedback/` làm hợp đồng Lớp 0.
2. **Tàng thư (Pha 01–07):** Thực thi theo kế hoạch; Nấc 3 (`datafrog`) tập trung vào luật đồ thị tổng quát, liên kết khung và lọc ứng viên mà không chạm vào miền suy luận 3 trị của Cortex.
3. **Bước kế tiếp tại `D:\cortex`:** Port hạt nhân 3 trị + cổng biên dịch sang Rust workspace và nối IPC/library với `haily` ↔ `cortex` ↔ `tangthu` theo đúng 3 ranh giới ở Mục 3.
