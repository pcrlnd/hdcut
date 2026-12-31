//! Rows made of indivisible groups that wrap as a whole. The lines are worked out before the panel
//! is shown, from the widths of the last pass, so the panel has its exact height in the same frame.

use eframe::egui::{self, Align, Frame, Id, Layout, Panel, Rect, Sense, Ui, UiBuilder, pos2, vec2};

/// Room a separator takes between two items, besides the spacing at both sides of it.
const SEPARATOR: f32 = 6.0;
/// Items may be as wide as they like while they are measured.
const UNBOUNDED: f32 = 10_000.0;

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Item {
    /// What to draw; also names the measured width.
    pub key: usize,
    /// A separator goes before it when something is in front of it on its line.
    pub sep: bool,
    /// Stays on the line of the item before it, unless they are too wide for any line together.
    pub joined: bool,
}

fn gap(item: Item, spacing: f32) -> f32 {
    if item.sep { 2.0 * spacing + SEPARATOR } else { spacing }
}

/// Breaks the items (with their widths, in order) into lines: a group goes on the current line
/// while it fits, otherwise it starts a new one. A group wider than `avail` is split into its
/// items, and an item wider than `avail` has a line of its own.
fn flow(items: &[(Item, f32)], avail: f32, spacing: f32) -> Vec<Vec<usize>> {
    let mut lines: Vec<Vec<usize>> = Vec::new();
    let mut used = 0.0_f32;
    let mut start = 0;
    while start < items.len() {
        let mut end = start + 1;
        let mut width = items[start].1;
        while end < items.len() && items[end].0.joined {
            width += gap(items[end].0, spacing) + items[end].1;
            end += 1;
        }
        if width > avail {
            (end, width) = (start + 1, items[start].1);
        }
        let before = gap(items[start].0, spacing);
        match lines.last_mut() {
            Some(line) if used + before + width <= avail => {
                line.extend(start..end);
                used += before + width;
            }
            _ => {
                lines.push((start..end).collect());
                used = width;
            }
        }
        start = end;
    }
    lines
}

/// The pass showed something with an outdated size: it is done again, or if egui has no pass
/// left for that, the next frame is.
pub(super) fn redo(ctx: &egui::Context) {
    ctx.request_discard("a size changed");
    if !ctx.will_discard() {
        ctx.request_repaint();
    }
}

/// How a row panel looks.
pub(super) struct Style {
    pub frame: Frame,
    pub separator_line: bool,
    pub row_h: f32,
    /// Between items.
    pub spacing: f32,
}

/// Shows `panel` as high as its lines need. `draw` is given the item's `key` and the width of a
/// line, and draws the item from left to right.
pub(super) fn panel(ui: &mut Ui, panel: Panel, id: &str, style: Style, items: &[Item], mut draw: impl FnMut(&mut Ui, usize, f32)) -> egui::Response {
    let Style { frame, separator_line, row_h, spacing } = style;
    let id = Id::unique(("rows", id));
    let mut widths: Vec<(usize, f32)> = ui.data(|d| d.get_temp(id)).unwrap_or_default();
    let width_of = |widths: &[(usize, f32)], key| widths.iter().find(|w| w.0 == key).map_or(0.0, |w| w.1);
    let stroke = ui.visuals().widgets.noninteractive.bg_stroke;
    let line_room = if separator_line { stroke.width.round() } else { 0.0 };
    let margins = frame.total_margin().sum();
    let avail = ui.available_width() - margins.x;
    let sized: Vec<(Item, f32)> = items.iter().map(|&i| (i, width_of(&widths, i.key))).collect();
    let lines = flow(&sized, avail, spacing);
    let between = ui.spacing().item_spacing.y;
    let n = lines.len().max(1) as f32;
    let height = n * row_h + (n - 1.0) * between;
    let shown = panel.resizable(false).show_separator_line(separator_line).frame(frame).exact_size(height + margins.y + line_room);
    let mut changed = false;
    let response = shown.show(ui, |ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
        for (row, line) in lines.iter().enumerate() {
            let y = rect.top() + row as f32 * (row_h + between);
            let mut x = rect.left();
            for (k, &i) in line.iter().enumerate() {
                let item = items[i];
                if k > 0 {
                    if item.sep {
                        ui.painter().vline(x + spacing + SEPARATOR / 2.0, y..=y + row_h, stroke);
                    }
                    x += gap(item, spacing);
                }
                let max = Rect::from_min_size(pos2(x, y), vec2(UNBOUNDED, row_h));
                let mut child = ui.new_child(UiBuilder::new().id_salt(("row_item", item.key)).max_rect(max).layout(Layout::left_to_right(Align::Center)));
                child.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                child.spacing_mut().item_spacing.x = spacing;
                draw(&mut child, item.key, avail);
                let width = (child.min_rect().right() - x).max(0.0);
                if (width - width_of(&widths, item.key)).abs() > 0.5 {
                    changed = true;
                    widths.retain(|w| w.0 != item.key);
                    widths.push((item.key, width));
                }
                x += width;
            }
        }
    });
    if changed {
        ui.data_mut(|d| d.insert_temp(id, widths));
        redo(ui.ctx());
    }
    response.response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(sep: bool, joined: bool) -> Item {
        Item { key: 0, sep, joined }
    }

    #[test]
    fn groups_wrap_as_a_whole() {
        let items = [(item(false, false), 100.0), (item(true, false), 50.0), (item(false, true), 50.0)];
        // 100 + 14 + 104 = 218.
        assert_eq!(flow(&items, 218.0, 4.0), vec![vec![0, 1, 2]]);
        assert_eq!(flow(&items, 217.0, 4.0), vec![vec![0], vec![1, 2]]);
    }

    #[test]
    fn only_a_group_too_wide_for_a_line_is_split() {
        let items = [(item(false, false), 40.0), (item(true, false), 80.0), (item(false, true), 80.0)];
        assert_eq!(flow(&items, 164.0, 4.0), vec![vec![0], vec![1, 2]]);
        assert_eq!(flow(&items, 163.0, 4.0), vec![vec![0, 1], vec![2]]);
    }

    #[test]
    fn an_item_wider_than_the_window_has_its_own_line() {
        let items = [(item(false, false), 40.0), (item(false, false), 500.0), (item(false, false), 40.0)];
        assert_eq!(flow(&items, 300.0, 4.0), vec![vec![0], vec![1], vec![2]]);
        assert!(flow(&[], 300.0, 4.0).is_empty());
    }

    #[test]
    fn the_height_is_right_in_every_shown_pass() {
        // Three groups: [0], [1 2 3], [4].
        let sizes = [90.0, 110.0, 130.0, 100.0, 220.0];
        let items: Vec<Item> = (0..5).map(|key| Item { key, sep: key == 1 || key == 4, joined: key == 2 || key == 3 }).collect();
        let ctx = egui::Context::default();
        for width in (400..=1400).rev().step_by(7).chain((400..=1400).step_by(7)) {
            let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(width as f32, 600.0))), ..Default::default() };
            let (mut height, mut drawn, mut row_h) = (0.0, Vec::new(), 0.0);
            let mut out = ctx.run_ui(raw, |ui| {
                drawn.clear();
                row_h = ui.spacing().interact_size.y + 6.0;
                let frame = Frame::side_top_panel(ui.style()).inner_margin(egui::Margin::symmetric(8, 4));
                let style = Style { frame, separator_line: true, row_h, spacing: 4.0 };
                let response = panel(ui, Panel::top("test"), "test", style, &items, |ui, key, _| {
                    drawn.push(ui.allocate_exact_size(vec2(sizes[key], 18.0), Sense::hover()).0);
                });
                height = response.rect.height();
                // What is left of the window starts right below the panel.
                assert!((ui.available_rect_before_wrap().top() - response.rect.bottom()).abs() < 0.5);
            });
            out.textures_delta.clear();
            assert_eq!(drawn.len(), 5);
            let top = drawn.iter().map(|r| r.top()).fold(f32::MAX, f32::min);
            let bottom = drawn.iter().map(|r| r.bottom()).fold(0.0, f32::max);
            // 4 px margin at both sides, the separator line, and the items centred in their lines.
            let content = bottom - top + (row_h - 18.0);
            assert!((height - (content + 8.0 + 1.0)).abs() < 0.5, "width {width}: panel {height}, content {content}");
            assert!(drawn.iter().all(|r| r.right() <= width as f32), "width {width}: {drawn:?}");
            assert!(drawn[1].top() == drawn[2].top() && drawn[2].top() == drawn[3].top(), "width {width}: {drawn:?}");
        }
    }
}
