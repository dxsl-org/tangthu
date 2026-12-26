# Tàng thư (`tangthu`)

[![License: MPL-2.0](https://img.shields.io/badge/license-MPL--2.0-brightgreen.svg)](LICENSE)

[Tiếng Việt](./README_VN.md)

**Tàng thư** ([`dxsl-org/tangthu`](https://github.com/dxsl-org/tangthu)) is a standalone **local-first second brain** and **pure data-driven ontology engine**, written in Rust (`MPL-2.0`) with a native desktop GUI built on [**Lipos**](https://github.com/dxsl-org/lipos) (`dxsl-org/lipos` — zero WebView2, zero Electron/Chromium).

Tàng thư serves two roles at once:
1. **Standalone Human Second Brain & Note-Taking App (`tangthu-app`):** Instant cold start (`~25–40 MB RAM`), plain Markdown files (`notes/**/*.md` with YAML frontmatter and `[[wikilinks]]`), a PDF/document library (`library/`), a bitemporal Concept & Domain dictionary, and an interactive entity graph with `ProofLattice` derivation traces — working **100% offline without an LLM**.
2. **Open Knowledge Base & Ontology Reasoning Engine for AI Agents (`tangthu` / `tangthu-daemon`):** Serves **Haily** (`dxsl-org/haily`) and any AI coding/agent client (Claude Code, Cursor, Codex, Antigravity) over local Named Pipe / Unix Domain Socket IPC, **MCP (`tangthu mcp`, protocol `2025-06-18`)**, and CLI — protected by a per-agent **Domain ACL** firewall and a human-reviewed **Candidate Inbox**.

---

## 4-Tier Architecture & Hard Invariants

```text
[Tier 0 — Human-Owned Files]  notes/**/*.md & library/* (100% plain files, Git/Syncthing friendly)
                                      │
[Tier 1 — ACID Ground Truth]  ontology/ledger.sqlite (Exactly 5 atomic tables + Vietnamese FTS5)
                                      │
[Tier 2 — Zero-Copy Mmap]     hot_index/{graph_csr,doc_vectors,concept_vectors}.arrow (Feather v2)
                                      │
[Tier 3 — In-RAM Reasoner]    Stage 1: u32 CSR + Personalized PageRank (< 2 ms) + RRF
                              Stage 2: `ascent` OWL 2 RL Meta-Rules + `ProofLattice` (< 5 ms / 100k claims)
                              Stage 3: `datafrog` Dynamic Rule Compiler + Virtual Predicates (`*fts_match`, `*vec_similar`)
```

- **Exactly 5 immutable SQLite tables:** `tx_log`, `nodes`, `claims`, `role_bindings`, `text_blobs` (plus the `text_fts` virtual table) — no hard-coded business tables (`concepts`, `persons`, `rules`, `skills`, etc.) and no vector BLOBs in SQLite.
- **100% derived zero-copy indices:** Everything under `hot_index/*.arrow` can be deleted and rebuilt at any time from `notes/`, `library/`, and `ontology/ledger.sqlite`.
- **Single-owner RAM authority:** Only `tangthu-daemon` opens `ledger.sqlite` for writes, compacts `*.arrow`, and holds the ONNX `intfloat/multilingual-e5-base` embedder in RAM.

---

## Workspace Structure

| Crate | Responsibility |
|---|---|
| `crates/tangthu-types` | `#![forbid(unsafe_code)]` leaf crate: `ObjectId(u128)` (UUIDv7), `SymbolId(u32)`, `TxId(u64)`, `Validity`, `ClaimValue`, `CortexGateStatus`, `DomainAcl`, 4-byte LE IPC framing, and JSON-RPC 2.0 DTOs. |
| `crates/tangthu-ontology` | Meta-ontology (`0x01..0x57`), stack-allocated zero-malloc `ProofLattice`, Stage 1 CSR PPR/RRF, Stage 2 `ascent!` OWL 2 RL meta-rules, Stage 3 clean-room Datalog compiler (`ast`, Tarjan SCC `stratifier`, `magic_sets`, `datafrog` `executor`). |
| `crates/tangthu-store` | Bidirectional Markdown vault sync (SHA-256 idempotent), 5-table ACID ledger + `Universal Forget`, Arrow Feather v2 `mmap` (sole isolated `unsafe` boundary in `mmap_io.rs`), `DeltaGraph`, `fastembed` (`--features embeddings`), PDF/Library chunker, YAML concepts, `SKILL.md`, Cortex rule slices, and read-only `migrate-from-haily`. |
| `crates/tangthu-daemon` | Ships both `tangthu` and `tangthu-daemon` binaries: Named Pipe/UDS IPC server, `DomainAcl`, prompt-injection screening (`screen`), `Candidate Inbox`, optional Cortex Thinking Engine companion integration, MCP `2025-06-18` stdio server (8 tools), and a CLI that transparently proxies over IPC when the daemon is running. |
| `crates/tangthu-app` | Native desktop application on **Lipos** with 5 workspaces, `Ctrl+K` Omni-Palette, `[[` wikilink autocomplete, click-to-recenter graph canvas, and `tangthu://object/<id>` deep-links. |

---

## Quick Install (Windows x86_64)

Download `tangthu-0.1.0-windows-x86_64.zip` and `SHA256SUMS.txt` from [GitHub Releases](https://github.com/dxsl-org/tangthu/releases), extract the archive, and run:

```powershell
.\install-user.ps1
```

This installs `tangthu-app.exe`, `tangthu-daemon.exe`, and `tangthu.exe` into `%LOCALAPPDATA%\TangThu\`, initializes `%LOCALAPPDATA%\tangthu\vault`, adds a Start Menu shortcut, and registers `%LOCALAPPDATA%\TangThu` on your user `PATH`.

---

## Build & Test

On Windows, run Cargo through the Idle-priority wrapper (`.\scripts\cargo-ecore.ps1`); on Linux/macOS, replace `.\scripts\cargo-ecore.ps1` with `cargo`:

```powershell
# License audit, strict clippy, workspace tests, and performance gates
.\scripts\cargo-ecore.ps1 deny check licenses bans sources
.\scripts\cargo-ecore.ps1 clippy --workspace --all-targets --all-features '--' '-Dwarnings'
.\scripts\cargo-ecore.ps1 test --workspace
.\scripts\cargo-ecore.ps1 test --package tangthu-store --release --test perf_gates

# Release build (with ONNX intfloat/multilingual-e5-base embeddings for daemon/CLI)
.\scripts\cargo-ecore.ps1 build --release --package tangthu-daemon --features embeddings
.\scripts\cargo-ecore.ps1 build --release --package tangthu-app
```

---

## CLI Reference (`tangthu`)

```powershell
$VAULT = "$env:LOCALAPPDATA\tangthu\vault"   # Linux/macOS: ~/.local/share/tangthu/vault

# 1. Start the single-owner background daemon (IPC + notes/library watcher + idle compaction)
.\target\release\tangthu.exe --vault $VAULT serve

# 2. Launch the native Lipos desktop app (auto-wakes tangthu-daemon if needed)
.\target\release\tangthu-app.exe --vault $VAULT

# 3. Inspect status, run hybrid search, compact Arrow indices, and create a lean backup
.\target\release\tangthu.exe --vault $VAULT status
.\target\release\tangthu.exe --vault $VAULT search "arrow mmap architecture" --top-k 10
.\target\release\tangthu.exe --vault $VAULT compact
.\target\release\tangthu.exe --vault $VAULT backup ./tangthu-backup

# 4. Export / Import the Concept & Domain dictionary as YAML
.\target\release\tangthu.exe --vault $VAULT export-concepts --output concepts.yaml
.\target\release\tangthu.exe --vault $VAULT import-concepts concepts.yaml

# 5. One-time migration from haily.db (strictly READ-ONLY on haily.db, copies 768-dim e5-base vectors directly)
.\target\release\tangthu.exe --vault $VAULT migrate-from-haily --haily-db "$env:LOCALAPPDATA\haily\haily.db" --dry-run
.\target\release\tangthu.exe --vault $VAULT migrate-from-haily --haily-db "$env:LOCALAPPDATA\haily\haily.db"

# 6. Optional Cortex Thinking Engine companion & per-user installation
.\target\release\tangthu.exe cortex status
.\target\release\tangthu.exe cortex install
.\target\release\tangthu.exe install-user
```

---

## MCP (`2025-06-18`) Setup for AI Agents

`tangthu mcp` automatically proxies requests over Named Pipe/UDS when `tangthu serve` is running and enforces `DomainAcl` based on `--agent`:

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

> Change `--agent` to `cursor`, `antigravity`, or `codex` to configure dedicated `read_domains` / `propose_domains` policies in the **Inbox & Agents** workspace of `tangthu-app`.
> Available MCP tools (8): `tangthu_search`, `tangthu_get_context`, `tangthu_read_note`, `tangthu_propose_claim`, `tangthu_propose_concept`, `tangthu_propose_skill`, `tangthu_propose_rule_slice`, `tangthu_consult_cortex`.

---

## `tangthu-app` (Lipos) Shortcuts & Features

- **`Ctrl+K` / `Esc`:** Toggle the *Omni-Palette* quick switcher (jump directly to any Note, Concept, Entity, or PDF).
- **`Ctrl+S` / `Ctrl+N` (Notes workspace):** Atomic `.md` save (preserving YAML frontmatter `tags` and `concepts`) / create a new note.
- **Type `[[` in the editor:** Open Concept/Note wikilink autocomplete and maintain `PROP_LINKS_TO` edges + $O(1)$ Backlinks automatically.
- **Graph & Reasoner workspace:** Click any node on the canvas to recenter the ego-graph, inspect `ProofLattice` derivation traces on inferred edges, and save/run Stage 3 Datalog rules.
- **Cross-app deep-links from Haily:** Clicking a `[n]` citation card or `tangthu://object/<id>` link in Haily routes `tangthu.focus_object` to `tangthu-daemon`, focusing `tangthu-app` (or auto-spawning it if closed) directly on that object.

---

## Integration with Haily (`dxsl-org/haily`)

In Haily → **Settings → General → Tàng thư (Ontology Second Brain)**:
- Set **Knowledge backend (`kms.backend`)** to `Tàng thư (tangthu)`.
- Set **Vault path (`tangthu.vault`)** to `%LOCALAPPDATA%\tangthu\vault` (or `~/.local/share/tangthu/vault` on Linux/macOS).
- Enable **Shared ONNX embedder (`tangthu.shared_embedder = true`)** to avoid loading a second `multilingual-e5-base` instance into RAM.
- Enable **Mirror writes (`tangthu.mirror_writes = true`)** to deliver `kms_remember`, `kms_concept_define`, `kms_forget`, `soft_delete`, and Hermit `Skill`/`Lesson` updates through `tangthu_outbox` with *at-least-once / idempotent* semantics.

---

## Architecture Documentation

Detailed design documents (currently written in Vietnamese):

- [01 — Pure Data-Driven Ontology Data Model](docs/01-ontology-data-model.md)
- [02 — 3-Layer Storage & Apache Arrow Feather v2 (`mmap`)](docs/02-storage-and-arrow-mmap.md)
- [03 — 3-Stage In-RAM Ontology Reasoner (`CSR` → `ascent` → `datafrog`)](docs/03-staged-ontology-reasoner.md)
- [04 — `tangthu-daemon` (IPC/MCP), Multi-Agent Firewall & `tangthu-app` on Lipos](docs/04-daemon-mcp-and-lipos-app.md)
- [05 — Haily Integration & `haily.db` Architecture Impact](docs/05-haily-integration-and-db-impact.md)
- [06 — Tri-Architecture: Role Split & Coordination across Tàng thư ↔ Haily ↔ Cortex](docs/06-tri-architecture-haily-cortex-tangthu.md)

---

## License

All source code in **Tàng thư** (`tangthu-types`, `tangthu-ontology`, `tangthu-store`, `tangthu-daemon`, `tangthu-app`) is licensed under the **Mozilla Public License Version 2.0 (`MPL-2.0`)** — see [LICENSE](LICENSE) for details.

`tangthu-app` builds on the native [**Lipos**](https://github.com/dxsl-org/lipos) GUI toolkit.

Copyright (c) 2026 DXSL.
