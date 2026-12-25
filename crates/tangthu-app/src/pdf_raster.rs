//! RGBA/BGRA live texture rasterizer for Workspace 3 (PDF & Document Library) using
//! `lipos::Bitmap::from_bgra` rendered directly onto Lipos's `Image` widget.

use lipos::prelude::*;

thread_local! {
    static PAGE_BITMAP: Signal<Option<Bitmap>> = Signal::new(Some(render_page_preview(
        "Tàng thư Library",
        1,
        1,
        "Chọn tài liệu PDF hoặc Markdown trong library/ để xem bản xem trước trang.",
    )));
}

pub fn page_texture() -> Signal<Option<Bitmap>> {
    PAGE_BITMAP.with(Signal::clone)
}

pub fn update_page_preview(title: &str, page_no: usize, total_pages: usize, excerpt: &str) {
    let bmp = render_page_preview(title, page_no, total_pages, excerpt);
    PAGE_BITMAP.with(|sig| sig.set(Some(bmp)));
}

/// Generates a clean paper-page BGRA preview bitmap (460 x 220) depicting header rule,
/// page indicator, and text-line density bars derived deterministically from `excerpt`.
pub fn render_page_preview(
    title: &str,
    page_no: usize,
    total_pages: usize,
    excerpt: &str,
) -> Bitmap {
    let w = 460u32;
    let h = 220u32;
    let mut px = vec![0u8; (w * h * 4) as usize];

    // Fill warm paper background (BGRA)
    let (pixels, _) = px.as_chunks_mut::<4>();
    for chunk in pixels {
        chunk[0] = 247; // B
        chunk[1] = 250; // G
        chunk[2] = 253; // R
        chunk[3] = 255; // A
    }

    let mut fill_rect = |x0: u32, y0: u32, rw: u32, rh: u32, bgra: [u8; 4]| {
        let x1 = (x0 + rw).min(w);
        let y1 = (y0 + rh).min(h);
        for y in y0..y1 {
            for x in x0..x1 {
                let off = ((y * w + x) * 4) as usize;
                px[off..off + 4].copy_from_slice(&bgra);
            }
        }
    };

    // Border & top header accent bar
    fill_rect(0, 0, w, 2, [210, 215, 224, 255]);
    fill_rect(0, h - 2, w, 2, [210, 215, 224, 255]);
    fill_rect(0, 0, 2, h, [210, 215, 224, 255]);
    fill_rect(w - 2, 0, 2, h, [210, 215, 224, 255]);
    fill_rect(18, 16, (title.chars().count().min(48) as u32) * 7 + 40, 10, [235, 99, 37, 255]);
    fill_rect(18, 34, w - 36, 1, [205, 213, 225, 255]);

    // Render proportional text-line bands representing page content layout
    let mut y = 48u32;
    for line in excerpt.lines().take(12) {
        if y + 10 >= h - 18 {
            break;
        }
        let len_px = ((line.chars().count().min(72) as u32) * 5).clamp(24, w - 44);
        let shade = if line.trim_start().starts_with('#') {
            [180, 90, 45, 255]
        } else {
            [140, 130, 120, 255]
        };
        fill_rect(22, y, len_px, 5, shade);
        y += 12;
    }

    // Bottom page progress bar
    let ratio = (page_no.max(1) as f32 / total_pages.max(1) as f32).clamp(0.05, 1.0);
    let bar_w = ((w - 36) as f32 * ratio) as u32;
    fill_rect(18, h - 14, w - 36, 4, [226, 232, 240, 255]);
    fill_rect(18, h - 14, bar_w, 4, [235, 99, 37, 255]);

    Bitmap::from_bgra(w, h, px).expect("bitmap size matches BGRA buffer")
}
