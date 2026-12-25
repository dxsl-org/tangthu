# 05 — Tích hợp Haily (`D:\haily`) & Phân tích Tác động lên `haily.db`

## 1. Kiến trúc mới của Tàng thư tác động thế nào lên `haily.db`?

Khi toàn bộ tri thức chung được tách từ `D:\haily` sang `D:\tangthu\`, kiến trúc DB của Haily có **3 thay đổi tích cực mang tính bước ngoặt**:

### Thay đổi 1: `haily.db` giảm ~90% dung lượng và chấm dứt vĩnh viễn bài toán [ADR-0003](file:///D:/haily/docs/decisions/0003-split-vault-index-db.md)
- Theo số đo thực tế trong `ADR-0003`: trên tổng `1.592 MB` của `haily.db`, tới **`1.437 MB` (~90%)** là dữ liệu chỉ mục KMS (`kms_chunks` vector BLOB 520 MB + text 261 MB + 2 bảng FTS 246 MB + corpus/jobs ~30 MB), kéo theo thư mục `backups\` lên tới **22 GB**.
- Sau khi tách sang Tàng thư, `haily.db` chỉ còn **~120–150 MB** dữ liệu vận hành thuần túy của Agent và `backups\` chỉ còn ~2–3 GB mà **không cần cơ chế `ATTACH haily-index.db`** (vốn mang rủi ro giao dịch không nguyên tử giữa 2 file WAL khi crash).

### Thay đổi 2: SQLite trở lại vai trò hoàn hảo cho `haily.db` — Haily KHÔNG cần đổi DB
- Toàn bộ các bảng còn lại trong `haily.db` đều là dữ liệu **OLTP vận hành theo chuỗi thời gian / phiên chạy** (cần ACID tuyệt đối giữa tin nhắn, vòng runtime, nhật ký hoàn tác và kiểm soát bảo mật), không có bài toán duyệt đồ thị đệ quy sâu hay lưu hàng trăm nghìn vector tài liệu:

| Nhóm bảng | Số phận | Lý do kiến trúc |
|---|---|---|
| `kms_domains*`, `kms_concepts*`, `kms_facts*`, `kms_entities*`, `kms_entity_edges`, `kms_pages`, `kms_chunks*`, `kms_corpora*`, `kms_episodes*`, `kms_dream_*`, `kms_skills*` (~35 bảng) | **Chuyển sang `D:\tangthu`** | Là tri thức chung (Ontology, Khái niệm, Ghi chú, Thư viện, Kỹ năng) dùng chung cho con người và mọi AI Agent. |
| `conversations`, `sessions`, `messages`, `message_labels`, `messages_fts_fold`, `agent_transcript*`, `conversation_*` | **Ở lại `haily.db`** | Dữ liệu hội thoại riêng của Haily. |
| `runtime_*`, `payload_refs`, `action_journal`, `journal_checkpoint`, `agent_jobs`, `turn_inbox`, `edit_proposals`, `shell_sessions` | **Ở lại `haily.db`** | Cần ACID chặt với bảo mật/undo/checkpoint và giữ kín `runtime-sealed:` payloads ([payload_refs.rs](file:///D:/haily/crates/haily-db/src/queries/payload_refs.rs)). |
| `web_routes`, `browser_traces`, `automation_*`, `reminders`, `calendar_events`, `tasks`, `experiments`, `usage_events`, `routing_decisions` | **Ở lại `haily.db`** | Dữ liệu vận hành công cụ & trình duyệt riêng của Haily Agent. |
| `sensor_choices` ([sensor_choices.rs](file:///D:/haily/crates/haily-db/src/queries/sensor_choices.rs)) | **Ở lại `haily.db`** | Học thói quen bấm duyệt Approval của chủ nhân gắn chặt `message_id` (≤ 2.000 dòng, cực nhỏ). Tuy nhiên Haily có thể gọi RPC `tangthu.embed()` để **không cần nạp bản ONNX `e5-base` thứ hai vào RAM**. |
| `experiences`, `learning_ledger`, `learning_jobs` (Hermit thô) | **Ở lại `haily.db`** | Nhật ký thực nghiệm thô trỏ tới `runtime-sealed:` payloads. Chỉ khi Hermit đúc kết được `Lesson` / `Skill` có giá trị chung thì mới **publish** sang Tàng thư kèm URI `haily://experience/<root_id>`. |

### Thay đổi 3: Thay Foreign Key xuyên miền bằng `tangthu_outbox` (Eventual Consistency an toàn 100%)
- Bỏ khóa ngoại trực tiếp kiểu `kms_group_domains` nối `conversation_groups` với `kms_domains`; thay bằng bảng nhẹ `group_domain_pins(group_id, domain_slug)` trong `haily.db`.
- Thêm đúng **1 bảng `tangthu_outbox(id, kind, payload_json, created_at, delivered_at)`** trong `haily.db`:
  - Khi người dùng xóa/quên một cuộc trò chuyện (`conversation::soft_delete`) hoặc gửi phản hồi sửa sai, Haily ghi một lệnh `forget_source_prefix("haily://conversation/<uuid>")` vào `tangthu_outbox` **ngay trong cùng transaction `soft_delete` của `haily.db`**.
  - Worker nền của Haily đẩy outbox sang `tangthu-daemon` theo ngữ nghĩa *at-least-once / idempotent* — nên ngay cả khi `tangthu-daemon` đang tắt lúc user xóa chat, yêu cầu quên vẫn được thực thi đầy đủ ngay khi Tàng thư chạy lại.

---

## 2. Kiến trúc mới của Tàng thư giúp ích NGƯỢC LẠI cho Haily thế nào?

1. **Giảm mạnh RAM và thời gian khởi động của `haily-daemon`:**
   - Trút bỏ toàn bộ `KmsHandle` nặng (HNSW RAM, `ChunkIndexes` LRU, `PdfExtractor`, Vault corpus watcher, `ConceptCache` rebuild, và bản ONNX thứ hai). `haily-daemon` trở nên siêu gọn đúng vai trò bộ điều phối Agent.
2. **Nâng cấp chất lượng ngữ cảnh (`Context Assembly`) cho mọi lượt chat Haily:**
   - Thay vì chỉ ghép chuỗi từ khóa bề mặt + top-K RRF phẳng, mỗi lượt chat của Haily gửi 1 RPC `< 2 ms` sang `tangthu-daemon` và nhận về **`SubgraphContextBundle` đã suy diễn**: tự động kéo theo khái niệm cha/con (`sub_concept_of`), cảnh báo hiểu nhầm (`not_meaning`), phát hiện mâu thuẫn (`contradictions`) và vết chứng minh `ProofLattice`.
3. **Bỏ hẳn cửa sổ phụ WebView2 `KMS_WINDOW` (`src-tauri/src/secondary.rs`):**
   - Xóa ~3.500 dòng Svelte KMS, > 100 RPC whitelist trong `secondary.rs`, và giảm tải đáng kể cho lộ trình port `haily-lipos` ([port-plan.md](file:///D:/haily/docs/lipos-gui/port-plan.md) nhóm `1c` không còn phải port các màn hình KMS sang `haily-lipos` nữa!).
   - Bấm vào trích dẫn `[n]` trên Haily sẽ gửi `tangthu.focus_object(id)` bật thẳng cửa sổ Lipos của Tàng thư tới đúng trang/khái niệm.

---

## 3. Chiến lược Di trú 1 Lần (`tangthu migrate-from-haily`)

Để người dùng không mất 1 byte dữ liệu hay phải tính lại hàng giờ vector embedding:
1. Mở `haily.db` ở chế độ **chỉ đọc (`SQLITE_OPEN_READ_ONLY`)** (tuyệt đối không phá hỏng DB cũ).
2. Chuyển đổi `kms_domains`, `kms_concepts` (+ mọi version & `valid_from/until`), `kms_facts` (+ `source_refs` → `ProvenanceUri`), `kms_entities`/`edges`, `kms_pages` (xuất thành file `.md` thật trong `notes/`), `kms_skills` sang 5 bảng nguyên tử của `ontology/ledger.sqlite`.
3. Chép thẳng các vector `multilingual-e5-base` 768 chiều đã tính sẵn trong `kms_facts.embedding` và `kms_chunks.embedding` sang `hot_index/concept_vectors.arrow` và `hot_index/doc_vectors.arrow` (0 phút tính lại embedding!).
4. Sau khi đối soát số đếm và kiểm tra truy vấn khớp 100%, chuyển cấu hình Haily sang chế độ `kms.backend = "tangthu"` trước khi dọn bảng cũ ở một bản phát hành sau.
