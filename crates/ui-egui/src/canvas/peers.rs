//! Other people's pointers and selections in a shared drawing.

use cadcraft_doc::Space;
use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, pos2, vec2};

use super::draw::{Look, draw_highlight};
use super::{CanvasState, Xf};
use crate::theme::Tokens;
use crate::{CadApp, PeerCursor};

const LOOK: Look = Look { width: 2.0, dashed: false };

/// Draws those on the tab shown, over the drawing.
pub(super) fn draw(app: &mut CadApp, p: &Painter, xf: &Xf, t: &Tokens) {
    if app.peer_cursors.is_empty() {
        return;
    }
    let Ok(st) = app.session.state() else { return };
    let doc = st.uid;
    let layout = match &st.space {
        Space::Model => "",
        Space::Paper(name) => name.as_str(),
    };
    let here: Vec<&PeerCursor> = app.peer_cursors.iter().filter(|c| c.doc == doc && c.layout == layout).collect();
    if let CanvasState { list: Some(list), list_gen, prim_index, .. } = &mut app.canvas {
        for peer in here.iter().filter(|c| !c.selected.is_empty()) {
            draw_highlight(p, xf, list, &prim_index.prims(*list_gen, list, &peer.selected), peer.color.unwrap_or(t.accent), LOOK);
        }
    }
    for peer in here {
        let at = xf.to_screen(peer.at);
        if xf.rect.contains(at) {
            pointer(p, at, peer.color.unwrap_or(t.accent), &peer.name);
        }
    }
}

fn pointer(p: &Painter, at: Pos2, color: Color32, name: &str) {
    let arrow = [at, at + vec2(0.0, 16.0), at + vec2(11.0, 11.0)];
    p.add(Shape::convex_polygon(arrow.to_vec(), color, Stroke::new(1.0, Color32::WHITE)));
    if name.is_empty() {
        return;
    }
    let ink = ink_on(color);
    let galley = p.layout_no_wrap(name.to_string(), egui::FontId::proportional(11.0), ink);
    let tag = Rect::from_min_size(pos2(at.x + 12.0, at.y + 14.0), galley.size() + vec2(8.0, 4.0));
    p.rect_filled(tag, 3.0, color);
    p.galley(tag.min + vec2(4.0, 2.0), galley, ink);
}

/// Black or white, whichever reads better on `color`.
fn ink_on(color: Color32) -> Color32 {
    let light = 0.299 * f32::from(color.r()) + 0.587 * f32::from(color.g()) + 0.114 * f32::from(color.b());
    if light > 150.0 { Color32::BLACK } else { Color32::WHITE }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_reads_on_light_and_dark_colours() {
        assert_eq!(ink_on(Color32::from_rgb(250, 220, 90)), Color32::BLACK);
        assert_eq!(ink_on(Color32::from_rgb(20, 60, 160)), Color32::WHITE);
    }
}
