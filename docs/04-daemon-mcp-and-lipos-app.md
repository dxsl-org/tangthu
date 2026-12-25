# 04 — `tangthu-daemon` (IPC / MCP), Tường lửa Đa Agent & `tangthu-app` trên Lipos

## 1. `tangthu-daemon`: Một tiến trình chủ quản duy nhất theo User

Giống mô hình đã kiểm chứng trên `dxsl-org/haily` (`Quyết định 59`, `ADR-0002`), chỉ có **duy nhất 1 tiến trình nền `tangthu-daemon`** theo user OS được phép ghi `ontology/ledger.sqlite`, quản lý compaction `hot_index/*.arrow`, nạp mô hình ONNX `multilingual-e5-base` và giữ `OntologyReasoner` trong RAM.

### Ba giao diện truy cập của `tangthu-daemon`
1. **Local IPC tốc độ cao (Named Pipe trên Windows / Unix Domain Socket trên Linux & macOS):**
   - Phục vụ `tangthu-app` (Lipos) và **Haily** (`haily-daemon`) với độ trễ `< 0.5 ms`, không mở cổng mạng TCP (ranh giới tin cậy là cùng user OS).
   - Cung cấp cả dịch vụ tiện ích **`tangthu.embed(texts)`** để `haily-daemon` (cho `sensor_choices`) có thể dùng chung 1 mô hình ONNX `e5-base` duy nhất thay vì nạp 2 bản vào RAM.
2. **MCP Server chuẩn mở (`tangthu mcp` — JSON-RPC 2025-06-18 qua stdio):**
   - Cho phép mọi AI Agent bên ngoài (**Claude Code, Cursor, Codex, Antigravity, OpenCode, Cellos Hypha**) cắm thẳng vào Tàng thư như bộ nhớ dài hạn và từ điển khái niệm chung.
   - Bộ tool MCP tiêu chuẩn:
     - `tangthu_search`: Tìm kiếm lai (FTS5 tiếng Việt + Vector ngữ nghĩa + Suy diễn đồ thị PPR/Ontology).
     - `tangthu_get_context`: Trả về `SubgraphContextBundle` (gồm khái niệm khớp, phân cấp `is_a`, `not_meaning`, mâu thuẫn `contradictions` và cây giải thích `ProofLattice`).
     - `tangthu_read_note`: Đọc ghi chú Markdown hoặc đoạn trích Thư viện PDF theo quyền Domain.
     - `tangthu_propose_claim` / `tangthu_propose_concept`: Đề xuất tri thức mới vào **Candidate Inbox (`status = Draft`)** — tuyệt đối không tự ghi đè ghi chú tay của chủ nhân!
3. **CLI (`tangthu`):** `serve`, `mcp`, `status`, `search`, `compact`, `backup`, `migrate-from-haily`.

---

## 2. Tường lửa Quyền Đa Agent (`Per-Agent Domain ACL` & `Candidate Inbox`)

Khi nhiều AI Agent cùng cắm vào một Bộ não thứ 2, bảo mật được cưỡng chế tại `tangthu-daemon` theo 3 lớp:
1. **Phân vùng theo `Domain`:** Mỗi `AgentPrincipal` (ví dụ `agent:haily`, `agent:claude-code`, `agent:cursor`) có bảng `DomainAcl` cấu hình trực tiếp trên `tangthu-app`:
   - `read_domains`: Agent ở repo dự án công ty chỉ thấy `["general", "work.project_a"]`, hoàn toàn mù trước `["personal", "finance", "health"]`.
   - `propose_domains`: Chỉ được gửi đề xuất `Draft` vào các domain cho phép.
2. **Chống Prompt Injection ở cổng ghi:** Áp dụng bộ lọc nội dung (`screen`) cho mọi `Draft` Claim / `SKILL.md` do AI đề xuất trước khi vào Inbox.
3. **Deep-Link Chéo Ứng Dụng (`tangthu://object/<id>`):** Khi người dùng bấm vào thẻ trích dẫn `[n]` trên Haily, Haily gửi RPC `tangthu.focus_object(id)` tới `tangthu-daemon` → `tangthu-daemon` đánh thức hoặc focus cửa sổ `tangthu-app` (Lipos) nhảy thẳng tới đúng Ghi chú, Khái niệm hoặc Mệnh đề đó.

---

## 3. `tangthu-app`: Ứng dụng Desktop Native trên [**Lipos**](https://github.com/dxsl-org/lipos) (`dxsl-org/lipos`)

`tangthu-app` chỉ link `tangthu-types`, `lipos` (`dxsl-org/lipos`, đã hoàn tất đủ 21 pha P0–P2) và client IPC mỏng — **0 WebView2, 0 Electron/Chromium**, mục tiêu:
- Khởi động nguội `< 50 ms`, tiêu thụ `~25–40 MB RAM`.
- Hỗ trợ mượt Windows 11 (frameless + Win11 snap), macOS (Intel & Apple Silicon), Linux (X11 & Wayland) và gõ tiếng Việt IME (Telex/VNI).

### 5 Không gian làm việc (Workspaces) cốt lõi của `tangthu-app`
1. **Ghi chú & Bộ não thứ 2 (Markdown Studio):**
   - Trình soạn thảo/đọc GFM Markdown tăng dần (`lipos-text` + `rustybuzz` + highlight `syntect`), gõ `[[` bật popup tự hoàn tất Khái niệm/Ghi chú/Thực thể, thanh bên phải hiển thị **Backlinks ($O(1)$ từ Reverse CSR)** và **Mệnh đề suy diễn liên quan**.
2. **Đồ thị & Suy diễn Ontology (Graph & Reasoner Explorer):**
   - Trực quan hóa đồ thị lân cận quanh nút đang chọn, cho phép bấm vào một cạnh suy diễn để xem **Cây giải thích `ProofLattice`** (suy từ chứng cứ gốc nào, khoảng thời gian hiệu lực `Validity`, độ tin cậy), và xem cảnh báo mâu thuẫn (`ContradictionFinding`) / thiếu slot (`MissingSlotFinding`).
3. **Từ điển Khái niệm & Lĩnh vực (`Concepts & Domains`):**
   - Quản lý cây Domain, phiên bản Khái niệm theo thời gian (`gloss`, `not_meaning`, `disjoint_with`, `required_slots`), import/export YAML.
4. **Thư viện Tài liệu & PDF (`Library`):**
   - Quản lý thư mục tài liệu/PDF, xem trang PDF bằng texture RGBA trực tiếp trên Lipos (Phase 15 `lipos` live textures), theo dõi tiến độ đánh chỉ mục `doc_vectors.arrow`.
5. **Hộp thư Duyệt AI & Phân quyền Agent (`Inbox & Agents`):**
   - Duyệt/Từ chối/Sửa các `Draft` Claims, Khái niệm và `SKILL.md` do Haily hoặc Claude Code/Cursor đề xuất; giải quyết tranh chấp (`Dispute`); bật/tắt quyền truy cập từng Domain cho từng Agent.
