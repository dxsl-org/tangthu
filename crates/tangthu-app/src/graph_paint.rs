//! Custom `lipos::widgets::Drawing` radial neighborhood graph painter for Workspace 1
//! (Graph & ProofLattice Explorer) with theme-aware Light/Dark styling, smooth `stroke_line`
//! connectors, HarfBuzz-shaped Vietnamese node & predicate labels, and click-to-recenter
//! hit-testing (`Drawing::on_event`).

use lipos::prelude::widget::*;
use std::cell::RefCell;
use tangthu_types::ObjectId;

#[derive(Clone, Debug)]
pub struct PaintGraphNode {
    pub id: ObjectId,
    pub label: String,
    pub is_center: bool,
    pub has_contradiction: bool,
}

#[derive(Clone, Debug)]
pub struct PaintGraphEdge {
    pub from_idx: usize,
    pub to_idx: usize,
    pub predicate_label: String,
    pub inferred: bool,
}

#[derive(Clone, Debug, Default)]
pub struct GraphCanvasModel {
    pub nodes: Vec<PaintGraphNode>,
    pub edges: Vec<PaintGraphEdge>,
}

type NodeClickCb = Box<dyn Fn(ObjectId)>;

thread_local! {
    static GRAPH_MODEL: RefCell<GraphCanvasModel> = RefCell::new(GraphCanvasModel::default());
    static GRAPH_HIT_BOXES: RefCell<Vec<(Rect, ObjectId)>> = const { RefCell::new(Vec::new()) };
    static GRAPH_CLICK_CB: RefCell<Option<NodeClickCb>> = const { RefCell::new(None) };
}

pub fn set_graph_model(model: GraphCanvasModel) {
    GRAPH_MODEL.with(|cell| {
        *cell.borrow_mut() = model;
    });
}

/// Registers the UI callback invoked when the user clicks a node pill directly on the graph canvas.
pub fn set_graph_click_callback(cb: impl Fn(ObjectId) + 'static) {
    GRAPH_CLICK_CB.with(|cell| {
        *cell.borrow_mut() = Some(Box::new(cb));
    });
}

/// Hit-tests `pos` against the last painted node pill rectangles (top-most first).
pub fn hit_test_node(pos: Point) -> Option<ObjectId> {
    GRAPH_HIT_BOXES.with(|boxes| {
        boxes
            .borrow()
            .iter()
            .rev()
            .find_map(|&(rect, oid)| rect.contains(pos).then_some(oid))
    })
}

/// Returns the Lipos `Drawing::on_event` closure handling click-to-navigate on graph nodes.
pub fn graph_event_handler() -> impl FnMut(&Event, Rect, &EventCx<'_>) -> bool + 'static {
    move |event, bounds, cx| match event {
        Event::MousePress { pos, .. } if bounds.contains(*pos) => {
            if let Some(oid) = hit_test_node(*pos) {
                GRAPH_CLICK_CB.with(|cell| {
                    if let Some(cb) = cell.borrow().as_ref() {
                        cb(oid);
                    }
                });
                cx.repaint(bounds);
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

fn truncate_pill_label(label: &str, max_chars: usize) -> String {
    if label.chars().count() <= max_chars {
        label.to_string()
    } else {
        let mut s: String = label.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

/// Returns the Lipos `Drawing` paint closure rendering the active ontology neighborhood.
pub fn graph_painter() -> impl Fn(&mut RenderCtx<'_>, Rect) + 'static {
    move |cx, r| {
        let bg_color = cx.theme.surface();
        let border_color = cx.theme.border();
        let fg_color = cx.theme.text_primary();
        let accent_color = cx.theme.accent();

        cx.canvas
            .fill_round_rect(r, Radii::all(8.0), &Paint::from(bg_color));
        cx.canvas
            .stroke_round_rect(r, Radii::all(8.0), 1.0, &Paint::from(border_color));

        GRAPH_HIT_BOXES.with(|boxes| boxes.borrow_mut().clear());

        GRAPH_MODEL.with(|cell| {
            let model = cell.borrow();
            if model.nodes.is_empty() {
                cx.draw_text_at_size(
                    Point::new(r.x + 16.0, r.y + r.h * 0.5 - 8.0),
                    "Chọn một Ghi chú hoặc Khái niệm để khám phá đồ thị lân cận & vết ProofLattice.",
                    fg_color.with_alpha(160),
                    12.0,
                );
                return;
            }
            let cx_mid = r.x + r.w * 0.5;
            let cy_mid = r.y + r.h * 0.5;
            let radius = (r.w.min(r.h) * 0.37).max(48.0);

            let mut positions = Vec::with_capacity(model.nodes.len());
            let outer_count = model.nodes.len().saturating_sub(1).max(1);
            let mut outer_idx = 0usize;
            for node in &model.nodes {
                if node.is_center {
                    positions.push((cx_mid, cy_mid));
                } else {
                    let angle =
                        (outer_idx as f32) * std::f32::consts::TAU / (outer_count as f32)
                            - std::f32::consts::FRAC_PI_2;
                    let x = cx_mid + radius * angle.cos();
                    let y = cy_mid + radius * angle.sin();
                    positions.push((x, y));
                    outer_idx += 1;
                }
            }

            // Draw edges (solid crisp `stroke_line` for base claims, dashed violet for inferred claims)
            for edge in &model.edges {
                let (Some(&(x1, y1)), Some(&(x2, y2))) =
                    (positions.get(edge.from_idx), positions.get(edge.to_idx))
                else {
                    continue;
                };
                let edge_color = if edge.inferred {
                    Color::rgb(139, 92, 246)
                } else {
                    border_color
                };
                if edge.inferred {
                    draw_dashed_line(
                        cx.canvas,
                        Point::new(x1, y1),
                        Point::new(x2, y2),
                        2.0,
                        edge_color,
                    );
                } else {
                    cx.canvas
                        .stroke_line(Point::new(x1, y1), Point::new(x2, y2), 1.5, edge_color);
                }

                // Draw subtle predicate label at edge midpoint
                if !edge.predicate_label.is_empty() {
                    let short_pred = truncate_pill_label(&edge.predicate_label, 14);
                    let mx = (x1 + x2) * 0.5;
                    let my = (y1 + y2) * 0.5;
                    let pill_w = (short_pred.chars().count() as f32 * 5.8 + 10.0).max(36.0);
                    let pill = Rect::new(mx - pill_w * 0.5, my - 8.0, pill_w, 16.0);
                    cx.canvas.fill_round_rect(
                        pill,
                        Radii::all(6.0),
                        &Paint::from(bg_color.with_alpha(230)),
                    );
                    cx.draw_text_at_size(
                        Point::new(pill.x + 5.0, pill.y + 2.0),
                        &short_pred,
                        if edge.inferred {
                            Color::rgb(139, 92, 246)
                        } else {
                            fg_color.with_alpha(190)
                        },
                        10.0,
                    );
                }
            }

            // Draw nodes with shaped Vietnamese text labels centered inside each pill & record hit boxes
            for (node, &(x, y)) in model.nodes.iter().zip(positions.iter()) {
                let text = truncate_pill_label(&node.label, 20);
                let text_w = cx.measure(&text).clamp(36.0, 170.0);
                let w = if node.is_center {
                    (text_w + 28.0).max(112.0)
                } else {
                    (text_w + 22.0).max(76.0)
                };
                let h = if node.is_center { 32.0 } else { 28.0 };
                let rect = Rect::new(x - w * 0.5, y - h * 0.5, w, h);

                GRAPH_HIT_BOXES.with(|boxes| boxes.borrow_mut().push((rect, node.id)));

                let (fill_color, stroke_color, text_color) = if node.has_contradiction {
                    (Color::rgb(220, 38, 38), Color::rgb(153, 27, 27), Color::WHITE)
                } else if node.is_center {
                    (accent_color, fg_color.with_alpha(90), Color::WHITE)
                } else {
                    (bg_color, border_color, fg_color)
                };

                cx.canvas
                    .fill_round_rect(rect, Radii::all(h * 0.5), &Paint::from(fill_color));
                cx.canvas.stroke_round_rect(
                    rect,
                    Radii::all(h * 0.5),
                    if node.is_center { 1.6 } else { 1.2 },
                    &Paint::from(stroke_color),
                );
                let tx = rect.x + ((rect.w - text_w) * 0.5).max(8.0);
                let ty = rect.y + (rect.h - 14.0) * 0.5;
                cx.draw_text_at_size(Point::new(tx, ty), &text, text_color, 12.0);
            }
        });
    }
}

fn draw_dashed_line(
    canvas: &mut dyn lipos::render::Canvas,
    a: Point,
    b: Point,
    width: f32,
    color: Color,
) {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let dist = (dx * dx + dy * dy).sqrt().max(1.0);
    let dash = 7.0f32;
    let gap = 5.0f32;
    let step = dash + gap;
    let mut d = 0.0f32;
    while d < dist {
        let t0 = d / dist;
        let t1 = ((d + dash).min(dist)) / dist;
        canvas.stroke_line(
            Point::new(a.x + dx * t0, a.y + dy * t0),
            Point::new(a.x + dx * t1, a.y + dy * t1),
            width,
            color,
        );
        d += step;
    }
}
