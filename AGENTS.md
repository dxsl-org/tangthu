# Tàng thư (`tangthu`) — Codebase & Architecture Guide for AI Agents

## 1. Build & Test Rules (Windows Dev Machine)

**Mọi lệnh Cargo (`check`, `clippy`, `test`, `build`) BẮT BUỘC chạy qua `.\scripts\cargo-ecore.ps1`, không chạy `cargo` trần.**
- Wrapper đặt mức ưu tiên tiến trình `Idle` và ghim `CARGO_TARGET_DIR` về `D:\tangthu\target`.

```powershell
.\scripts\cargo-ecore.ps1 check --workspace
.\scripts\cargo-ecore.ps1 clippy --workspace --all-targets -- -D warnings
.\scripts\cargo-ecore.ps1 test --workspace
```

---

## 2. Hard Architectural Invariants (Non-Negotiable)

1. **Pure Data-Driven Ontology (Không bao giờ tạo bảng SQL nghiệp vụ cứng):**
   - `ontology/ledger.sqlite` chỉ chứa **đúng 5 bảng nguyên tử bất biến**: `tx_log`, `nodes`, `claims`, `role_bindings`, `text_fts`.
   - Tuyệt đối không tạo bảng cứng kiểu `concepts`, `persons`, `legal_rules`, `frames`, `skills`. Mọi kiểu thực thể, khái niệm, slot, luật và frame đều là dữ liệu (`nodes` + `claims` + `role_bindings`).
2. **Derived Zero-Copy Indices (`Arrow Feather v2`):**
   - `hot_index/graph_csr.arrow` và `hot_index/doc_vectors.arrow` là chỉ mục dẫn xuất 100%, có thể xóa và dựng lại bất kỳ lúc nào từ `notes/`, `library/` và `ledger.sqlite`.
   - Không lưu vector BLOB nặng vào `ledger.sqlite`. Sao lưu chỉ chép `notes/`, `library/` và `ontology/ledger.sqlite`.
3. **Clean-Room Permissive Licensing (`Apache-2.0 OR MIT`):**
   - Toàn bộ crate lõi (`tangthu-types`, `tangthu-ontology`, `tangthu-store`, `tangthu-daemon`) giữ giấy phép `Apache-2.0 OR MIT` và `#![forbid(unsafe_code)]` (trừ duy nhất module `mmap` được cô lập và kiểm duyệt riêng trong `tangthu-store` khi bổ sung `memmap2`).
   - **Cấm tuyệt đối** chép mã nguồn từ `cozodb/cozo` (MPL-2.0) hay dự án GPL. Chỉ áp dụng các thuật toán khoa học máy tính công khai (Virtual Predicates, Validity Pushdown, Tarjan SCC Stratification, Magic Sets) cài đặt clean-room trên `ascent` (`MIT`), `datafrog` (`MIT OR Apache-2.0`), và `arrow-ipc` (`Apache-2.0`).
   - Nghĩa vụ MPL-2.0 mức file của `lipos-raster`/`lipos-text` và OFL font chỉ áp dụng cho binary GUI `tangthu-app`.
4. **Single-Owner RAM Authority:**
   - Duy nhất `tangthu-daemon` mở quyền ghi `ledger.sqlite`, cập nhật `*.arrow`, và giữ bản `OntologyReasoner` + ONNX `multilingual-e5-base` trong RAM.
   - `tangthu-app` (Lipos), **Haily**, và các MCP Client không mở trực tiếp `ledger.sqlite` để ghi mà giao tiếp qua IPC/stdio với `tangthu-daemon`.
5. **Tách bạch ranh giới với Haily (`D:\haily`):**
   - `tangthu` không bao giờ depend vào bất kỳ crate nào của Haily (`haily-*`). Liên kết nguồn gốc từ Haily đi qua `ProvenanceUri` (`haily://conversation/<uuid>/message/<id>`), không dùng SQLite Foreign Key xuyên hệ thống.
