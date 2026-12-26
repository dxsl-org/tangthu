//! `tangthu-app`: Standalone native Lipos desktop Second Brain & Ontology Studio
//! (0 WebView2, 0 Chromium, `#![forbid(unsafe_code)]`, links only `tangthu-types` + Lipos).

#![forbid(unsafe_code)]
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bridge;
mod graph_paint;
mod pdf_raster;
mod ui_logic;

include!(concat!(env!("OUT_DIR"), "/lipos.rs"));

use lipos::prelude::*;
use lipos::widgets::{Markdown, MarkdownSource, ScrollArea};
use std::path::PathBuf;
use tangthu_types::ObjectId;

/// Registers a system fallback font (Segoe UI / Noto / PingFang) so Vietnamese diacritics
/// and CJK glyphs render sharply on every OS.
fn register_vietnamese_fallback(app: &mut App) {
    const FALLBACKS: &[&str] = &[
        "C:\\Windows\\Fonts\\segoeui.ttf",
        "C:\\Windows\\Fonts\\arial.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/System/Library/Fonts/SFNS.ttf",
    ];
    for path in FALLBACKS {
        if let Ok(bytes) = std::fs::read(path) {
            if let Some(id) = app.register_font("vi-fallback", &bytes) {
                app.add_fallback_font(id);
                break;
            }
        }
    }
}

/// Builds the complete `TangthuShell` widget tree with the live Markdown preview mounted in `slot;`.
pub fn build_shell() -> (TangthuShell, MarkdownSource) {
    let ui = TangthuShell::new();
    let md_source = MarkdownSource::new(
        "# Chào mừng đến với Tàng thư\n\nGõ **Markdown**, dùng `[[khái niệm]]` để liên kết và nhấn **Ctrl+K** để tìm nhanh.",
    );
    let md_preview =
        ScrollArea::new(Markdown::from_source(&md_source).highlighter(ui_logic::highlight_code));
    ui.set_children([md_preview.into_node()]);
    (ui, md_source)
}

fn parse_cli_args() -> (PathBuf, Option<ObjectId>) {
    let mut args = std::env::args().skip(1);
    let mut vault = tangthu_types::ipc::default_vault_dir();
    let mut focus = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--vault" => {
                if let Some(v) = args.next() {
                    vault = PathBuf::from(v);
                }
            }
            "--focus" => {
                if let Some(uri) = args.next() {
                    focus =
                        ObjectId::from_tangthu_uri(&uri).or_else(|| ObjectId::from_hex(&uri).ok());
                }
            }
            other if other.starts_with("tangthu://object/") => {
                focus = ObjectId::from_tangthu_uri(other);
            }
            _ => {}
        }
    }
    (vault, focus)
}

fn main() {
    let (vault_root, initial_focus) = parse_cli_args();

    let res = lipos_winit::run_app(
        "Tàng thư — Ontology Second Brain",
        (1280, 800),
        move |renderer| {
            let (ui, md_source) = build_shell();
            let palette = ui.dark_mode.map(|&dark| {
                if dark {
                    SystemPalette::Dark
                } else {
                    SystemPalette::Light
                }
            });
            let mut app = App::new(ui.clone(), renderer);
            app.set_design(lipos_designs::native_design());
            app.follow_palette(palette);
            register_vietnamese_fallback(&mut app);
            bridge::wire_ipc_bridge(&mut app, &ui, md_source, vault_root, initial_focus);
            app
        },
    );

    if let Err(err) = res {
        eprintln!("tangthu-app error: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::{apply_filtered_notes, wire_ui_callbacks, RpcCommand};
    use crate::graph_paint::{
        hit_test_node, set_graph_model, GraphCanvasModel, PaintGraphEdge, PaintGraphNode,
    };
    use lipos::prelude::widget::Point;
    use lipos::testing::Harness;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::mpsc;
    use tangthu_types::rpc::NoteSummaryDto;

    #[test]
    fn headless_lipos_harness_renders_all_5_workspaces_and_handles_wikilink_and_palette() {
        let (ui, md_source) = build_shell();
        let (cmd_tx, cmd_rx) = mpsc::channel::<RpcCommand>();
        let notes_cache = Rc::new(RefCell::new(vec![
            NoteSummaryDto {
                id: ObjectId::new_v7(),
                slug: "kien-truc".to_string(),
                title: "Kiến trúc Tàng thư".to_string(),
                domain: "work".to_string(),
                rel_path: "kien-truc.md".to_string(),
                backlink_count: 2,
            },
            NoteSummaryDto {
                id: ObjectId::new_v7(),
                slug: "nhat-ky".to_string(),
                title: "Nhật ký cá nhân".to_string(),
                domain: "personal".to_string(),
                rel_path: "nhat-ky.md".to_string(),
                backlink_count: 0,
            },
        ]));
        let lib_cache = Rc::new(RefCell::new(Vec::new()));
        let note_id = Rc::new(RefCell::new(None));
        let graph_id = Rc::new(RefCell::new(None));
        let slugs = Rc::new(RefCell::new(vec![
            "cong-nghe".to_string(),
            "kien-truc".to_string(),
        ]));
        wire_ui_callbacks(
            &ui,
            md_source,
            cmd_tx,
            Rc::clone(&notes_cache),
            lib_cache,
            note_id,
            graph_id,
            slugs,
        );

        // Verify live note filtering
        apply_filtered_notes(&ui, &notes_cache.borrow(), "work");
        assert_eq!(ui.notes.value().len(), 1);
        apply_filtered_notes(&ui, &notes_cache.borrow(), "");
        assert_eq!(ui.notes.value().len(), 2);

        let center_oid = ObjectId::new_v7();
        let neighbor_oid = ObjectId::new_v7();
        set_graph_model(GraphCanvasModel {
            nodes: vec![
                PaintGraphNode {
                    id: center_oid,
                    label: "Công nghệ".to_string(),
                    is_center: true,
                    has_contradiction: false,
                },
                PaintGraphNode {
                    id: neighbor_oid,
                    label: "Năng lực".to_string(),
                    is_center: false,
                    has_contradiction: false,
                },
            ],
            edges: vec![PaintGraphEdge {
                from_idx: 0,
                to_idx: 1,
                predicate_label: "sub_concept_of".to_string(),
                inferred: true,
            }],
        });

        let mut harness = Harness::new(ui.clone(), (1280, 800));
        let frame_tab0 = harness.frame();
        assert_eq!(frame_tab0.len(), 1280 * 800 * 4);

        // Switch across all 5 workspaces and confirm each renders distinct frames cleanly
        for tab in 1..5 {
            ui.active_tab.set(tab);
            let frame = harness.frame();
            assert_eq!(frame.len(), 1280 * 800 * 4);
            assert_ne!(frame, frame_tab0, "tab {tab} should render distinct UI");
        }

        // Verify dark mode toggle + graph canvas Vietnamese text rendering + click hit-testing
        ui.active_tab.set(1);
        ui.dark_mode.set(true);
        let frame_dark = harness.frame();
        assert_eq!(frame_dark.len(), 1280 * 800 * 4);
        // After painting Tab 1, hit-testing must detect at least one painted node pill
        let mut hit_any = false;
        for y in (100..360).step_by(20) {
            for x in (100..900).step_by(30) {
                if hit_test_node(Point::new(x as f32, y as f32)).is_some() {
                    hit_any = true;
                    break;
                }
            }
            if hit_any {
                break;
            }
        }
        assert!(
            hit_any,
            "graph canvas should register clickable node pill hit boxes"
        );

        // Toggle Ctrl+K Omni-Palette state
        ui.dark_mode.set(false);
        ui.active_tab.set(0);
        ui.palette_open.set(true);
        let frame_palette = harness.frame();
        assert_ne!(frame_palette, frame_tab0);

        // Test `[[` wikilink prefix detection & insertion logic
        assert_eq!(ui_logic::active_wikilink_prefix("Xem [[cong"), Some("cong"));
        assert_eq!(
            ui_logic::apply_wikilink_completion("Xem [[cong", "cong-nghe"),
            "Xem [[cong-nghe]]"
        );
        assert_eq!(
            ui_logic::active_wikilink_prefix("Đã đóng [[cong-nghe]]"),
            None
        );

        // Verify PDF page RGBA rasterization produces expected BGRA texture size
        let bmp = pdf_raster::render_page_preview("Luật Lao động", 2, 10, "# Điều 15\nMức phạt 5%");
        assert_eq!(bmp.width(), 460);
        assert_eq!(bmp.height(), 220);

        // Verify domain CSV parsing for ACL editor
        assert_eq!(
            ui_logic::parse_domain_csv("general, work.project_a; law"),
            vec!["general", "work.project_a", "law"]
        );
        let _ = cmd_rx;
    }
}
