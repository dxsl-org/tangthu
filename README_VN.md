# Tàng thư (`tangthu`)

[![License: MPL-2.0](https://img.shields.io/badge/license-MPL--2.0-brightgreen.svg)](LICENSE)

[English](./README.md)

**Tàng thư** ([`dxsl-org/tangthu`](https://github.com/dxsl-org/tangthu)) là hệ quản trị tri thức cục bộ (*Local-First Second Brain*) và **Động cơ Ontology thuần dữ liệu** độc lập, xây dựng bằng Rust (`MPL-2.0`) và giao diện desktop native [**Lipos**](https://github.com/dxsl-org/lipos) (`dxsl-org/lipos`, 0 WebView2, 0 Electron/Chromium).

Tàng thư phục vụ đồng thời 2 vai trò:
1. **Ứng dụng Ghi chú & Bộ não thứ 2 độc lập cho con người (`tangthu-app`):** Khởi động tức thì, chỉ tốn `~25–40 MB RAM`, lưu ghi chú bằng file Markdown thật (`notes/**/*.md` + YAML frontmatter + `[[wikilinks]]`), Thư viện PDF/tài liệu (`library/`), Từ điển Khái niệm & Lĩnh vực bitemporal, Đồ thị thực thể kèm vết chứng minh `ProofLattice` — hoạt động **100% offline không cần LLM**.
2. **Kho Tri thức & Não Suy Diễn chuẩn mở cho mọi AI Agent (`tangthu` / `tangthu-daemon`):** Phục vụ **Haily** (`dxsl-org/haily`) và bất kỳ AI Agent nào (Claude Code, Cursor, Codex, Antigravity) qua Local Named-Pipe/Unix Socket IPC, **MCP Server (`tangthu mcp`, chuẩn `2025-06-18`)** và CLI, với tường lửa phân quyền theo Lĩnh vực (*Per-Agent Domain ACL*) và hộp thư duyệt tri thức (*Candidate Inbox*).

---

## Kiến trúc 4 tầng & 5 Bất biến Cứng

```text
[Lớp 0 — Con người sở hữu]    notes/**/*.md & library/* (File mở 100%, Git/Syncthing friendly)
                                      │
[Lớp 1 — Sự thật gốc ACID]    ontology/ledger.sqlite (Đúng 5 bảng nguyên tử + FTS5 tiếng Việt)
                                      │
[Lớp 2 — Zero-Copy Mmap]      hot_index/{graph_csr,doc_vectors,concept_vectors}.arrow (Feather v2)
                                      │
[Lớp 3 — Não Suy Diễn RAM]    Nấc 1: CSR u32 + Personalized PageRank (< 2 ms) + RRF
                              Nấc 2: `ascent` OWL 2 RL Meta-Rules + `ProofLattice` (< 5 ms / 100k claims)
                              Nấc 3: `datafrog` Dynamic Rule Compiler + Virtual Predicates (`*fts_match`, `*vec_similar`)
```

- **Đúng 5 bảng SQLite bất biến:** `tx_log`, `nodes`, `claims`, `role_bindings`, `text_blobs` (+ bảng ảo `text_fts`) — tuyệt đối không có bảng nghiệp vụ cứng hay BLOB vector trong SQLite.
- **Chỉ mục dẫn xuất 100%:** Toàn bộ `hot_index/*.arrow` có thể xóa và dựng lại bất kỳ lúc nào từ `notes/`, `library/` và `ontology/ledger.sqlite`.
- **Single-Owner RAM Authority:** Duy nhất `tangthu-daemon` ghi `ledger.sqlite`, nén `*.arrow` và giữ ONNX `intfloat/multilingual-e5-base` trong RAM.

---

## Cấu trúc Workspace

| Crate | Vai trò |
|---|---|
| `crates/tangthu-types` | Crate lá `#![forbid(unsafe_code)]`: `ObjectId(u128)` (UUIDv7), `SymbolId(u32)`, `TxId(u64)`, `Validity`, `ClaimValue`, `CortexGateStatus`, `DomainAcl`, khung IPC 4-byte LE & DTO JSON-RPC 2.0. |
| `crates/tangthu-ontology` | Meta-Ontology (`0x01..0x57`), `ProofLattice` zero-malloc trên stack, Nấc 1 CSR PPR/RRF, Nấc 2 `ascent!` OWL 2 RL, Nấc 3 trình biên dịch Datalog (`ast`, Tarjan SCC `stratifier`, `magic_sets`, `datafrog` `executor`). |
| `crates/tangthu-store` | Đồng bộ 2 chiều Markdown Vault (chống lặp SHA-256), sổ cái 5 bảng + `Universal Forget`, Arrow Feather v2 `mmap` (cô lập `unsafe` duy nhất trong `mmap_io.rs`), `DeltaGraph`, `fastembed` (`--features embeddings`), PDF/Library chunker, YAML Concepts, `SKILL.md`, Cortex Rule Slices & `migrate-from-haily`. |
| `crates/tangthu-daemon` | Cung cấp 2 binary `tangthu` & `tangthu-daemon`: Named Pipe/UDS IPC server, `DomainAcl`, bộ lọc chống prompt-injection `screen`, `Candidate Inbox`, tích hợp tùy chọn Cortex Thinking Engine, MCP `2025-06-18` stdio (8 tools) và CLI tự chuyển tiếp qua IPC khi daemon đang chạy. |
| `crates/tangthu-app` | Ứng dụng Desktop native trên **Lipos** với 5 không gian làm việc, `Ctrl+K` Omni-Palette, `[[` wikilink autocomplete, click trực tiếp nút trên canvas đồ thị và deep-link `tangthu://object/<id>`. |

---

## Cài đặt nhanh (Windows x86_64)

Tải `tangthu-0.1.0-windows-x86_64.zip` và `SHA256SUMS.txt` tại [GitHub Releases](https://github.com/dxsl-org/tangthu/releases), giải nén và chạy:

```powershell
.\install-user.ps1
```

Script sẽ cài `tangthu-app.exe`, `tangthu-daemon.exe`, `tangthu.exe` vào `%LOCALAPPDATA%\TangThu\`, khởi tạo `%LOCALAPPDATA%\tangthu\vault`, tạo lối tắt Start Menu và thêm `%LOCALAPPDATA%\TangThu` vào `PATH` của người dùng.

---

## Biên dịch & Kiểm thử (Windows)

Mọi lệnh Cargo chạy qua wrapper ưu tiên Idle:

```powershell
# Kiểm tra giấy phép, clippy nghiêm ngặt & toàn bộ test
.\scripts\cargo-ecore.ps1 deny check licenses bans sources
.\scripts\cargo-ecore.ps1 clippy --workspace --all-targets --all-features '--' '-Dwarnings'
.\scripts\cargo-ecore.ps1 test --workspace
.\scripts\cargo-ecore.ps1 test --package tangthu-store --release --test perf_gates

# Biên dịch bản Release (kèm ONNX intfloat/multilingual-e5-base cho daemon/CLI)
.\scripts\cargo-ecore.ps1 build --release --package tangthu-daemon --features embeddings
.\scripts\cargo-ecore.ps1 build --release --package tangthu-app
```

---

## Tham chiếu CLI (`tangthu`)

```powershell
$VAULT = "$env:LOCALAPPDATA\tangthu\vault"   # Linux/macOS: ~/.local/share/tangthu/vault

# 1. Chạy tiến trình nền duy nhất (IPC + watcher notes/library + idle compaction)
.\target\release\tangthu.exe --vault $VAULT serve

# 2. Mở ứng dụng Desktop Lipos (tự đánh thức tangthu-daemon nếu chưa chạy)
.\target\release\tangthu-app.exe --vault $VAULT

# 3. Kiểm tra trạng thái, tìm kiếm lai, nén chỉ mục & sao lưu gọn
.\target\release\tangthu.exe --vault $VAULT status
.\target\release\tangthu.exe --vault $VAULT search "kiến trúc arrow" --top-k 10
.\target\release\tangthu.exe --vault $VAULT compact
.\target\release\tangthu.exe --vault $VAULT backup ./tangthu-backup

# 4. Xuất / Nhập Từ điển Khái niệm & Lĩnh vực dạng YAML
.\target\release\tangthu.exe --vault $VAULT export-concepts --output concepts.yaml
.\target\release\tangthu.exe --vault $VAULT import-concepts concepts.yaml

# 5. Di trú 1 lần từ haily.db (mở haily.db strictly READ-ONLY, chép thẳng vector e5-base 768 chiều)
.\target\release\tangthu.exe --vault $VAULT migrate-from-haily --haily-db "$env:LOCALAPPDATA\haily\haily.db" --dry-run
.\target\release\tangthu.exe --vault $VAULT migrate-from-haily --haily-db "$env:LOCALAPPDATA\haily\haily.db"

# 6. Tích hợp tùy chọn Cortex Thinking Engine & cài đặt cho người dùng
.\target\release\tangthu.exe cortex status
.\target\release\tangthu.exe cortex install
.\target\release\tangthu.exe install-user
```

---

## Kết nối MCP (`2025-06-18`) cho AI Agents

`tangthu mcp` tự động proxy qua Named Pipe/UDS khi `tangthu serve` đang chạy, và cưỡng chế `DomainAcl` theo tên `--agent`:

### Claude Code / Cursor / Antigravity (`mcpServers`)

```json
{
  "mcpServers": {
    "tangthu": {
      "command": "tangthu",
      "args": [
        "--vault",
        "<path-to-tangthu-vault>",
        "mcp",
        "--agent",
        "claude-code"
      ]
    }
  }
}
```

> Đổi `--agent` sang `cursor`, `antigravity`, hoặc `codex` để gán chính sách `read_domains` / `propose_domains` riêng trên Tab **Hộp thư AI & ACL** của `tangthu-app`.
> Danh mục 8 MCP tools: `tangthu_search`, `tangthu_get_context`, `tangthu_read_note`, `tangthu_propose_claim`, `tangthu_propose_concept`, `tangthu_propose_skill`, `tangthu_propose_rule_slice`, `tangthu_consult_cortex`.

---

## Phím tắt & Tính năng `tangthu-app` (Lipos)

- **`Ctrl+K` / `Esc`:** Bật/tắt thanh tìm kiếm nhanh *Omni-Palette* (nhảy thẳng tới Ghi chú, Khái niệm, Thực thể hoặc PDF).
- **`Ctrl+S` / `Ctrl+N` (Tab Ghi chú):** Lưu nguyên tử file `.md` (bảo toàn frontmatter `tags` & `concepts`) / tạo ghi chú mới.
- **Gõ `[[` trong trình soạn thảo:** Bật gợi ý tự hoàn tất Khái niệm/Ghi chú và tự nối cạnh `PROP_LINKS_TO` + Backlinks $O(1)$.
- **Tab Đồ thị & Suy diễn:** Click trực tiếp vào bất kỳ nút nào trên canvas để chuyển tâm đồ thị, bấm cạnh suy diễn để xem `ProofLattice`, lưu & chạy luật Datalog Nấc 3.
- **Deep-link từ Haily:** Khi bấm vào thẻ trích dẫn `[n]` hoặc liên kết `tangthu://object/<id>` trên Haily, `tangthu-daemon` sẽ chuyển tiêu điểm cửa sổ `tangthu-app` (hoặc tự đánh thức `tangthu-app.exe` nếu đang đóng) tới đúng đối tượng đó.

---

## Kết nối với Haily (`dxsl-org/haily`)

Trong Haily → **Cài đặt → Chung → Tàng thư (Ontology Second Brain)**:
- Chọn **Kho tri thức (`kms.backend`)**: `Tàng thư (tangthu)`
- Chọn **Thư mục Vault (`tangthu.vault`)**: `%LOCALAPPDATA%\tangthu\vault` (hoặc `~/.local/share/tangthu/vault` trên Linux/macOS)
- Bật **Dùng chung mô hình nhúng ONNX (`tangthu.shared_embedder = true`)** để tránh nạp bản `multilingual-e5-base` thứ hai vào RAM.
- Bật **Phản chiếu tri thức (`tangthu.mirror_writes = true`)** để đồng bộ `kms_remember`, `kms_concept_define`, `kms_forget`, `soft_delete` và Hermit `Skill`/`Lesson` qua bảng `tangthu_outbox` bảo đảm *at-least-once / idempotent*.

---

## Tài liệu Kiến trúc

- [01 — Mô hình Dữ liệu Ontology Thuần Dữ liệu](docs/01-ontology-data-model.md)
- [02 — Kiến trúc Lưu trữ 3 Lớp & Arrow Feather v2 (`mmap`)](docs/02-storage-and-arrow-mmap.md)
- [03 — Não Suy Diễn Ontology 3 Nấc (`CSR` → `ascent` → `datafrog`)](docs/03-staged-ontology-reasoner.md)
- [04 — `tangthu-daemon` (IPC/MCP), Tường lửa Agent & `tangthu-app` trên Lipos](docs/04-daemon-mcp-and-lipos-app.md)
- [05 — Tích hợp Haily & Tác động lên Kiến trúc DB của Haily (`haily.db`)](docs/05-haily-integration-and-db-impact.md)
- [06 — Kiến trúc 3 cực: Phân vai & Phối hợp Tàng thư ↔ Haily ↔ Cortex](docs/06-tri-architecture-haily-cortex-tangthu.md)

---

## Giấy phép (License)

Toàn bộ mã nguồn của **Tàng thư** (`tangthu-types`, `tangthu-ontology`, `tangthu-store`, `tangthu-daemon`, `tangthu-app`) được phát hành dưới giấy phép **Mozilla Public License Version 2.0 (`MPL-2.0`)** — xem chi tiết tại [LICENSE](LICENSE).

`tangthu-app` sử dụng bộ dựng giao diện native **Lipos** (<https://github.com/dxsl-org/lipos>).

Copyright (c) 2026 DXSL.
