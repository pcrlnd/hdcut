//! The bottom area: an overview of the whole recording and the zoomable timeline with its ruler,
//! video lane and waveform. What is removed stays where it is, marked. Only what is visible is
//! drawn.

use super::colors::Palette;
use super::view::{self, Step, View};
use super::{CutApp, Document, time};
use crate::audio_cut::stretches;
use crate::edit::{Origin, SelectionMode};
use crate::i18n::{tr, trf};
use crate::icons;
use crate::index::{AudioTrack, FrameKind, Index};
use crate::plan::FrameFate;
use eframe::egui::{self, Align2, Color32, CursorIcon, FontId, Painter, PointerButton, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

const OVERVIEW_H: f32 = 18.0;
const GAP: f32 = 3.0;
const RULER_H: f32 = 18.0;
/// Greatest height of the video lane while the waveform is shown; the waveform takes what is left.
const VIDEO_MAX_H: f32 = 100.0;
/// Points within which the edge of a part is grabbed.
const REACH: f64 = 5.0;
/// From this zoom on every frame is a cell of its own, and then carries its type letter.
const CELLS_PPF: f64 = 4.0;
const LETTERS_PPF: f64 = 11.0;
/// Least width of a mark of re-encoded frames, so that it shows at every zoom.
const MARK_W: f32 = 3.0;
/// From this width on every audio packet is a cell of its own in the waveform.
const PACKETS_PX: f32 = 7.0;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Drag {
    /// The part under the pointer is gone: nothing happens until the button is released.
    Dead,
    Scrub,
    Pan,
    /// The edge of part `part`.
    Edge { part: usize, start: bool },
    /// Selecting a range that began at this frame.
    Range(u32),
    /// The window frame of the overview, held this many frames right of its left edge.
    Overview(f64),
}

pub struct Timeline {
    view: View,
    width: f64,
    /// The whole recording is shown, also after a resize.
    fitted: bool,
    last_pos: Option<u32>,
    drag: Option<Drag>,
    /// The frame the context menu is about.
    menu_frame: u32,
}

impl Default for Timeline {
    fn default() -> Self {
        Self { view: View::default(), width: 1.0, fitted: true, last_pos: None, drag: None, menu_frame: 0 }
    }
}

impl Timeline {
    /// Whether the timeline has been drawn (screenshots set the zoom after that).
    #[cfg(debug_assertions)]
    pub fn laid_out(&self) -> bool {
        self.width > 1.0
    }

    /// Zooms around the position when it is visible, else around the middle.
    pub fn zoom(&mut self, factor: f64, pos: u32, len: u32) {
        let x = if self.view.shows(pos, self.width) { self.view.x(pos as f64 + 0.5) } else { self.width / 2.0 };
        self.view = self.view.zoomed(factor, x, self.width, len);
        self.fitted = self.view == View::fit(self.width, len);
    }

    pub fn fit(&mut self) {
        self.fitted = true;
    }

    /// Shows about `frames` frames around `pos` (for screenshots).
    #[cfg(debug_assertions)]
    pub fn show_frames(&mut self, frames: f64, pos: u32, len: u32) {
        self.view = View { first: 0.0, ppf: self.width / frames.max(1.0) }.centered(pos as f64, self.width, len);
        self.fitted = false;
        self.last_pos = Some(pos);
    }

    /// Takes the new width and keeps the position in sight when it moved.
    fn update(&mut self, width: f64, len: u32, pos: u32, playing: bool) {
        self.width = width;
        self.view = if self.fitted { View::fit(width, len) } else { self.view.clamped(width, len) };
        if self.last_pos != Some(pos) && self.drag.is_none() && !self.fitted {
            let visible = self.view.visible(width);
            let x = self.view.x(pos as f64 + 0.5);
            let edge = if playing { width * 0.95 } else { width };
            if x < 0.0 || x > edge {
                // A step over the edge pages; a jump far away centres.
                let first = if playing || (x > width && x < width * 1.5) {
                    pos as f64 - visible * 0.1
                } else if x < 0.0 && x > -width * 0.5 {
                    pos as f64 - visible * 0.9
                } else {
                    pos as f64 - visible * 0.5
                };
                self.view = View { first, ..self.view }.clamped(width, len);
            }
        }
        self.last_pos = Some(pos);
    }
}

/// The rectangles of the area.
struct Areas {
    overview: Rect,
    ruler: Rect,
    video: Rect,
    wave: Option<Rect>,
}

impl Areas {
    fn new(rect: Rect, waveform: bool) -> Areas {
        let overview = Rect::from_min_size(rect.min, vec2(rect.width(), OVERVIEW_H));
        let ruler = Rect::from_min_size(pos2(rect.left(), overview.bottom() + GAP), vec2(rect.width(), RULER_H));
        let rest = (rect.bottom() - ruler.bottom()).max(0.0);
        let wave_h = if waveform && rest >= 66.0 { (rest * 0.42).floor().max(rest - VIDEO_MAX_H) } else { 0.0 };
        let video = Rect::from_min_size(ruler.left_bottom(), vec2(rect.width(), rest - wave_h));
        let wave = (wave_h > 0.0).then(|| Rect::from_min_max(video.left_bottom(), rect.right_bottom()));
        Areas { overview, ruler, video, wave }
    }

    /// The video lane and the waveform together.
    fn lanes(&self) -> Rect {
        Rect::from_min_max(self.video.min, self.wave.map_or(self.video.max, |w| w.max))
    }
}

fn screen_x(rect: Rect, view: &View, frame: f64) -> f32 {
    // Far off values would lose precision as f32.
    (rect.left() as f64 + view.x(frame).clamp(-1e5, 1e5)) as f32
}

/// The frame under `x`, within the video.
fn frame_under(rect: Rect, view: &View, x: f32, len: u32) -> u32 {
    (view.frame((x - rect.left()) as f64).floor().max(0.0) as u32).min(len.saturating_sub(1))
}

/// The boundary between two frames nearest to `x`.
fn boundary_under(rect: Rect, view: &View, x: f32, len: u32) -> u32 {
    (view.frame((x - rect.left()) as f64).round().max(0.0) as u32).min(len)
}

/// The window of the view in the overview.
fn overview_frame(overview: Rect, view: &View, width: f64, len: u32) -> Rect {
    let scale = overview.width() as f64 / len.max(1) as f64;
    let x0 = overview.left() + (view.first * scale) as f32;
    let w = ((view.visible(width) * scale) as f32).max(8.0).min(overview.width());
    let x0 = x0.min(overview.right() - w);
    Rect::from_min_size(pos2(x0, overview.top()), vec2(w, overview.height()))
}

impl Timeline {
    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// An edge drag names a part by its place in the list, so it ends when the list changes.
    pub fn drop_edge(&mut self) {
        if matches!(self.drag, Some(Drag::Edge { .. })) {
            self.drag = Some(Drag::Dead);
        }
    }
}

impl CutApp {
    pub(super) fn timeline_ui(&mut self, ui: &mut Ui) {
        let rect = ui.available_rect_before_wrap();
        let response = ui.allocate_rect(rect, Sense::click_and_drag());
        let Some((len, sound)) = self.doc.as_ref().map(|d| (d.index.len(), !d.media.audio.is_empty())) else { return };
        let areas = Areas::new(rect, self.cfg.show_waveform && sound);
        let playing = self.is_playing();
        self.timeline.update(rect.width() as f64, len, self.pos, playing);
        self.timeline_input(ui, &response, &areas, len);

        let Some(doc) = &self.doc else { return };
        let palette = Palette::new(ui.visuals());
        let painter = ui.painter_at(rect);
        let view = self.timeline.view;
        self.draw_overview(&painter, &areas, doc, &palette);
        draw_ruler(&painter, areas.ruler, &view, doc, &palette);
        self.draw_lanes(&painter, &areas, doc, &palette);
        self.draw_marks(&painter, &areas, doc, &palette);
        self.timeline_hover(response, &areas, len);
    }

    fn timeline_input(&mut self, ui: &mut Ui, response: &egui::Response, areas: &Areas, len: u32) {
        let width = response.rect.width() as f64;
        let (pointer, primary, middle, modifiers, scroll, zoom) = ui.input(|i| {
            (
                i.pointer.latest_pos(),
                i.pointer.primary_down(),
                i.pointer.button_down(PointerButton::Middle),
                i.modifiers,
                i.smooth_scroll_delta,
                i.zoom_delta(),
            )
        });
        let lanes = areas.lanes();

        // Wheel: zoom at the pointer, Shift+wheel pans.
        if let Some(p) = pointer.filter(|_| response.contains_pointer()) {
            let mut view = self.timeline.view;
            if scroll.x != 0.0 {
                view = View { first: view.first - scroll.x as f64 / view.ppf, ..view }.clamped(width, len);
                self.timeline.fitted = false;
            }
            let factor = (scroll.y as f64 * 0.0045).exp() * zoom as f64;
            if factor != 1.0 {
                let x = if areas.overview.contains(p) { view.x(view.first + view.visible(width) / 2.0) } else { (p.x - lanes.left()) as f64 };
                view = view.zoomed(factor, x, width, len);
                self.timeline.fitted = view == View::fit(width, len);
            }
            self.timeline.view = view;
        }

        let view = self.timeline.view;
        let hovered_edge = pointer.filter(|p| lanes.contains(*p)).and_then(|p| {
            let doc = self.doc.as_ref()?;
            view::edge_at(doc.cuts.parts(), &view, (p.x - lanes.left()) as f64, REACH)
        });

        // A tap whose press and release arrive in the same frame.
        if self.timeline.drag.is_none()
            && response.clicked()
            && let Some(p) = pointer.filter(|p| lanes.contains(*p) || areas.ruler.contains(*p))
        {
            self.seek(frame_under(lanes, &view, p.x, len));
        }

        // A button goes down.
        if self.timeline.drag.is_none()
            && response.is_pointer_button_down_on()
            && let Some(p) = pointer
        {
            if middle {
                self.timeline.drag = Some(Drag::Pan);
            } else if primary {
                self.timeline.drag = Some(if areas.overview.contains(p) {
                    let frame = overview_frame(areas.overview, &view, width, len);
                    let at = ((p.x - areas.overview.left()) / areas.overview.width()) as f64 * len as f64;
                    let grab = if frame.expand(3.0).contains(p) { at - view.first } else { view.visible(width) / 2.0 };
                    Drag::Overview(grab)
                } else if areas.ruler.contains(p) && modifiers.shift {
                    Drag::Range(frame_under(areas.ruler, &view, p.x, len))
                } else if let Some((part, start)) = hovered_edge {
                    self.selected_part = Some(part);
                    self.stop_play();
                    if let Some(doc) = &mut self.doc {
                        doc.history.break_group();
                    }
                    if let Some(p) = self.doc.as_ref().and_then(|d| d.cuts.parts().get(part).copied()) {
                        self.seek(if start { p.start } else { p.end });
                    }
                    Drag::Edge { part, start }
                } else {
                    let frame = frame_under(lanes, &view, p.x, len);
                    self.selected_part = self.doc.as_ref().and_then(|d| d.cuts.part_at(frame));
                    Drag::Scrub
                });
            }
        }

        // It is held or released.
        if let Some(drag) = self.timeline.drag {
            let held = if drag == Drag::Pan { middle } else { primary };
            if let Some(p) = pointer.filter(|_| held) {
                match drag {
                    Drag::Dead => {}
                    Drag::Scrub => {
                        let frame = frame_under(lanes, &view, p.x, len);
                        if frame != self.pos {
                            self.seek(frame);
                        }
                    }
                    Drag::Pan => {
                        let dx = ui.input(|i| i.pointer.delta().x) as f64;
                        if dx != 0.0 {
                            self.timeline.view = View { first: view.first - dx / view.ppf, ..view }.clamped(width, len);
                            self.timeline.fitted = false;
                        }
                        ui.set_cursor_icon(CursorIcon::Grabbing);
                    }
                    Drag::Edge { part, start } => {
                        ui.set_cursor_icon(CursorIcon::ResizeHorizontal);
                        let mut frame = boundary_under(lanes, &view, p.x, len);
                        if modifiers.alt && let Some(doc) = &self.doc {
                            frame = view::nearest_key(&doc.keys, frame, len);
                        }
                        // Holding still must not count as an edit.
                        let moved = ui.input(|i| i.pointer.press_origin()).is_some_and(|o| o.distance(p) > 2.0);
                        if moved && let Some(at) = self.move_edge(part, start, frame, true) {
                            self.seek(at);
                        }
                    }
                    Drag::Range(from) => {
                        let to = frame_under(areas.ruler, &view, p.x, len);
                        self.set_marks(from.min(to)..from.max(to) + 1);
                        if to != self.pos {
                            self.seek(to);
                        }
                    }
                    Drag::Overview(grab) => {
                        let at = ((p.x - areas.overview.left()) / areas.overview.width()) as f64 * len as f64;
                        self.timeline.view = View { first: at - grab, ..view }.clamped(width, len);
                        self.timeline.fitted = self.timeline.view == View::fit(width, len);
                    }
                }
            } else {
                if matches!(drag, Drag::Edge { .. })
                    && let Some(doc) = &mut self.doc
                {
                    doc.history.break_group();
                }
                self.timeline.drag = None;
                // The view stays where it is after a drag.
                self.timeline.last_pos = Some(self.pos);
            }
        } else if hovered_edge.is_some() && response.hovered() {
            ui.set_cursor_icon(CursorIcon::ResizeHorizontal);
        }

        if response.secondary_clicked()
            && let Some(p) = pointer
        {
            self.timeline.menu_frame = if areas.overview.contains(p) {
                (((p.x - areas.overview.left()) / areas.overview.width()).max(0.0) * len as f32) as u32
            } else {
                frame_under(lanes, &view, p.x, len)
            }
            .min(len.saturating_sub(1));
            if let Some(i) = self.doc.as_ref().and_then(|d| d.cuts.part_at(self.timeline.menu_frame)) {
                self.selected_part = Some(i);
            }
        }
        response.context_menu(|ui| self.timeline_menu(ui));
    }

    fn timeline_menu(&mut self, ui: &mut Ui) {
        let frame = self.timeline.menu_frame;
        let keeps = self.keeps();
        let Some(doc) = &self.doc else { return };
        let len = doc.index.len();
        let Some(i) = doc.cuts.part_at(frame) else {
            if ui.button(tr("Set start here (I)")).clicked() {
                self.set_mark_start(frame);
                ui.close();
            }
            if ui.button(tr("Set end here (O)")).clicked() {
                self.set_mark_end(frame);
                ui.close();
            }
            if keeps && ui.add_enabled(self.selection.is_some(), egui::Button::new(tr("Keep the marked range"))).clicked() {
                self.restore();
                ui.close();
            }
            if ui.add_enabled(self.selection.is_some(), egui::Button::new(tr("Remove the marked range"))).clicked() {
                self.remove_marked();
                ui.close();
            }
            return;
        };
        let part = doc.cuts.parts()[i];
        let start_key = view::nearest_key(&doc.keys, part.start, len);
        let end_key = view::nearest_key(&doc.keys, part.end, len);
        // Marks can lie inside a kept part.
        if keeps && self.selection.is_some() {
            if ui.button(tr("Remove the marked range")).clicked() {
                self.remove_marked();
                ui.close();
            }
            ui.separator();
        }
        let mut on = part.on;
        let label = if keeps { tr("Keep this part at export") } else { tr("Remove this part at export") };
        if ui.checkbox(&mut on, label).changed() {
            self.toggle_part(i);
            ui.close();
        }
        let delete = if keeps { tr("Delete from the list") } else { tr("Restore") };
        if ui.button(delete).clicked() {
            self.delete_part(i);
            ui.close();
        }
        ui.separator();
        if ui.button(tr("Go to the start")).clicked() {
            self.seek(part.start);
            ui.close();
        }
        if ui.button(tr("Go to the end")).clicked() {
            self.seek(part.end);
            ui.close();
        }
        ui.separator();
        if ui.button(tr("Snap the start to the nearest I frame")).clicked() {
            self.move_edge(i, true, start_key, false);
            ui.close();
        }
        if ui.button(tr("Snap the end to the nearest I frame")).clicked() {
            self.move_edge(i, false, end_key, false);
            ui.close();
        }
    }

    fn timeline_hover(&self, response: egui::Response, areas: &Areas, len: u32) {
        let Some(doc) = &self.doc else { return };
        if self.timeline.drag.is_some() {
            return;
        }
        let Some(p) = response.hover_pos() else { return };
        let view = self.timeline.view;
        let in_overview = areas.overview.contains(p);
        let frame = if in_overview {
            ((((p.x - areas.overview.left()) / areas.overview.width()).max(0.0) * len as f32) as u32).min(len - 1)
        } else {
            frame_under(areas.ruler, &view, p.x, len)
        };
        response.on_hover_ui_at_pointer(|ui| {
            // Short lines: never wrapped, whatever width the tooltip had before.
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
            ui.label(egui::RichText::new(time::format(doc.index.time(frame))).strong());
            if in_overview {
                return;
            }
            ui.label(trf!("Frame {number}", number = frame));
            let kind = match doc.index.frames.get(frame as usize).map(|f| f.kind) {
                Some(FrameKind::I) => tr("I frame"),
                Some(FrameKind::P) => tr("P frame"),
                _ => tr("B frame"),
            };
            let fate = match doc.plan.fate(frame) {
                FrameFate::Copied => tr("Copied"),
                FrameFate::Reencoded => tr("Re-encoded"),
                FrameFate::Removed => tr("Removed"),
            };
            ui.label(kind);
            ui.label(fate);
        });
    }

    fn draw_overview(&self, painter: &Painter, areas: &Areas, doc: &Document, palette: &Palette) {
        let rect = areas.overview;
        let len = doc.index.len();
        let all = View::fit(rect.width() as f64, len);
        painter.rect_filled(rect, 3.0, palette.copied_fill);
        let span = |a: u32, b: u32, least: f32| {
            let (x0, x1) = (screen_x(rect, &all, a as f64), screen_x(rect, &all, b as f64));
            let w = (x1 - x0).max(least);
            Rect::from_min_size(pos2(x0.min(rect.right() - w), rect.top()), vec2(w, rect.height()))
        };
        for removed in doc.cuts.removed(len) {
            let r = span(removed.start, removed.end, 1.5);
            painter.rect_filled(r, 0.0, palette.removed.gamma_multiply(0.75));
            hatch(painter, r, palette.removed_fill, 6.0);
        }
        for r in doc.plan.reencoded_ranges() {
            let mut mark = span(r.start, r.end, 2.0);
            mark.set_top(rect.bottom() - 7.0);
            painter.rect_filled(mark, 0.0, palette.encoded);
        }
        let window = overview_frame(rect, &self.timeline.view, self.timeline.width, len);
        painter.rect(window, 2.0, palette.selection_fill, Stroke::new(1.5, palette.selection), StrokeKind::Inside);
        let x = screen_x(rect, &all, self.pos as f64 + 0.5);
        painter.vline(x, rect.y_range(), Stroke::new(1.5, palette.position));
    }

    fn draw_lanes(&self, painter: &Painter, areas: &Areas, doc: &Document, palette: &Palette) {
        let view = self.timeline.view;
        let video = areas.video;
        let lanes = areas.lanes();
        let len = doc.index.len();
        let width = video.width() as f64;
        painter.rect_filled(lanes, 0.0, palette.lane);
        if video.height() < 8.0 {
            return;
        }
        let end_x = screen_x(video, &view, len as f64).min(video.right());
        let painter = painter.with_clip_rect(lanes);
        let first = view.first.floor().max(0.0) as u32;
        let last = ((view.first + view.visible(width)).ceil() as u32).min(len);
        let cells = view.ppf >= CELLS_PPF;
        let cell_area = video.shrink2(vec2(0.0, 2.0));
        if cells {
            let gap = if view.ppf >= 7.0 { 1.0 } else { 0.5 };
            for n in first..last {
                let x = screen_x(video, &view, n as f64);
                let cell = Rect::from_min_max(pos2(x, cell_area.top()), pos2(x + view.ppf as f32 - gap, cell_area.bottom()));
                painter.rect_filled(cell, 1.0, palette.kind_fill(doc.index.frames[n as usize].kind));
                let fate = match doc.plan.fate(n) {
                    FrameFate::Copied => continue,
                    FrameFate::Reencoded => palette.encoded_fill,
                    FrameFate::Removed => palette.removed_fill,
                };
                painter.rect_filled(cell, 1.0, fate);
            }
        } else {
            let kept = Rect::from_min_max(pos2(video.left(), cell_area.top()), pos2(end_x, cell_area.bottom()));
            painter.rect_filled(kept, 0.0, palette.copied_fill);
            // Key frame ticks, only while they stay apart.
            if view.ppf * len as f64 / doc.keys.len().max(1) as f64 >= 5.0 {
                let from = doc.keys.partition_point(|&k| k < first);
                for &k in doc.keys[from..].iter().take_while(|&&k| k < last) {
                    let x = screen_x(video, &view, k as f64);
                    let y = cell_area.bottom() - 8.0;
                    painter.vline(x, y..=cell_area.bottom(), Stroke::new(1.0, palette.weak));
                }
            }
        }

        // The audio packets of the stream the waveform is of.
        let audio = areas.wave.and_then(|wave| {
            let stream = self.player.stream.min(doc.media.audio.len().checked_sub(1)?);
            let track = doc.index.audio_track(doc.media.audio[stream].stream_index)?;
            Some((wave, audio_cells(wave, &view, doc, track)?))
        });
        let stripes = palette.removed.gamma_multiply(if cells { 0.28 } else { 0.45 });
        if let Some((wave, packets)) = &audio {
            draw_audio_cells(&painter, *wave, packets, palette);
        }

        if let (Some(wave), Some(overview)) = (areas.wave, self.waveform()) {
            let mid = wave.center().y;
            let half = wave.height() / 2.0 - 2.0;
            let dur = doc.index.frame_duration();
            let at = |f: f64| {
                let n = f.floor().clamp(0.0, (len - 1) as f64);
                doc.index.time(n as u32) + (f - n).clamp(0.0, 1.0) * dur
            };
            let mut x = wave.left();
            while x < end_x {
                let f = view.frame((x - wave.left()) as f64);
                if let Some((low, high)) = overview.peak(at(f), at(f + 1.0 / view.ppf)) {
                    let top = mid - high.clamp(-1.0, 1.0) * half;
                    let bottom = (mid - low.clamp(-1.0, 1.0) * half).max(top + 1.0);
                    painter.vline(x + 0.5, top..=bottom, Stroke::new(1.0, palette.wave));
                }
                x += 1.0;
            }
        }
        if let Some((wave, packets)) = &audio {
            hatch_audio_cells(&painter, *wave, packets, stripes);
        }
        if let Some(wave) = areas.wave {
            painter.hline(lanes.x_range(), wave.top(), Stroke::new(1.0, palette.line));
        }

        // Parts, only those in sight.
        let keeps = doc.cuts.mode() == SelectionMode::Keep;
        let small = FontId::proportional(11.5);
        // With audio cells, the waveform shows itself what is removed, to the packet.
        let cover = if audio.is_some() { video } else { lanes };
        // Keep mode: what is removed lies between the parts.
        if keeps {
            for r in doc.cuts.removed(len).iter().filter(|r| r.end >= first && r.start <= last) {
                let x0 = screen_x(video, &view, r.start as f64);
                let x1 = screen_x(video, &view, r.end as f64).max(x0 + 1.5);
                let shown = Rect::from_min_max(pos2(x0, lanes.top()), pos2(x1, lanes.bottom())).intersect(cover);
                painter.rect_filled(shown, 0.0, palette.removed_fill);
                hatch(&painter, shown, stripes, 10.0);
                pill(&painter, shown, video.top() + 11.0, tr("Removed"), small.clone(), palette.removed, palette.lane);
            }
        }
        let parts = doc.cuts.parts();
        let from = parts.partition_point(|p| p.end < first);
        for (i, part) in parts.iter().enumerate().skip(from).take_while(|(_, p)| p.start <= last) {
            let x0 = screen_x(video, &view, part.start as f64);
            let x1 = screen_x(video, &view, part.end as f64).max(x0 + 1.5);
            let area = Rect::from_min_max(pos2(x0, lanes.top()), pos2(x1, lanes.bottom()));
            let shown = area.intersect(lanes);
            let selected = self.selected_part == Some(i);
            if part.on {
                if !keeps {
                    let covered = area.intersect(cover);
                    painter.rect_filled(covered, 0.0, palette.removed_fill);
                    hatch(&painter, covered, stripes, 10.0);
                }
                let edge = if keeps { palette.kept } else { palette.removed };
                for x in [x0, x1] {
                    painter.vline(x, lanes.y_range(), Stroke::new(if selected { 3.0 } else { 1.5 }, edge));
                    let y = video.center().y;
                    painter.rect_filled(Rect::from_center_size(pos2(x, y), vec2(5.0, 16.0)), 2.0, edge);
                }
            } else {
                dashed(&painter, shown.shrink(1.0), Stroke::new(if selected { 2.0 } else { 1.0 }, palette.weak));
            }
            let (label, color) = match (part.on, keeps) {
                (true, false) => (tr("Removed"), palette.removed),
                (true, true) => (tr("Kept"), palette.kept),
                (false, false) => (tr("Kept"), palette.weak),
                // The removed range below has its label.
                (false, true) => continue,
            };
            let mut name = match doc.cuts.number(i) {
                Some(n) => format!("{n}. {label}"),
                None => label.to_owned(),
            };
            if part.origin == Origin::Detected {
                name = format!("{} {name}", if icons::icons_shown() { super::toolbar::glyph::SCAN_SEARCH } else { "*" });
            }
            pill(&painter, shown, video.top() + 11.0, &name, small.clone(), color, palette.lane);
        }

        // Re-encoded frames: at least a few points wide, on top of the parts.
        let ranges = doc.plan.reencoded_ranges();
        let from = ranges.partition_point(|r| r.end < first);
        for r in ranges[from..].iter().take_while(|r| r.start <= last) {
            let mut x0 = screen_x(video, &view, r.start as f64);
            let mut x1 = screen_x(video, &view, r.end as f64);
            if x1 - x0 < MARK_W {
                let c = (x0 + x1) / 2.0;
                (x0, x1) = (c - MARK_W / 2.0, c + MARK_W / 2.0);
            }
            let area = Rect::from_min_max(pos2(x0, cell_area.top()), pos2(x1, cell_area.bottom()));
            if !cells {
                painter.rect_filled(area, 0.0, palette.encoded_fill);
            }
            let strip = Rect::from_min_max(pos2(x0, cell_area.bottom() - 6.0), area.max);
            painter.rect_filled(strip, 0.0, palette.encoded);
            if video.height() >= 36.0 {
                pill_if_fits(&painter, area.intersect(video), cell_area.bottom() - 15.0, tr("Re-encoded"), small.clone(), palette.encoded, palette.lane);
            }
        }

        if cells && view.ppf >= LETTERS_PPF && video.height() >= 34.0 {
            let size = (view.ppf as f32 * 0.7).clamp(9.0, 13.0);
            for n in first..last {
                let x = screen_x(video, &view, n as f64);
                // The weak colour is lost on the fill of a re-encoded or removed cell.
                let b_color = if doc.plan.fate(n) == FrameFate::Copied { palette.weak } else { palette.text };
                let (letter, color) = match doc.index.frames[n as usize].kind {
                    FrameKind::I => ("I", palette.text),
                    FrameKind::P => ("P", palette.text),
                    FrameKind::B => ("B", b_color),
                };
                let at = pos2(x + view.ppf as f32 / 2.0, video.center().y + 3.0);
                painter.text(at, Align2::CENTER_CENTER, letter, FontId::monospace(size), color);
            }
        }
    }

    /// The marked range, the start and end marks and the position line.
    fn draw_marks(&self, painter: &Painter, areas: &Areas, doc: &Document, palette: &Palette) {
        let view = self.timeline.view;
        let lanes = areas.lanes();
        let tall = Rect::from_min_max(areas.ruler.min, lanes.max);
        let painter = painter.with_clip_rect(tall);
        if let Some(r) = &self.selection {
            let x0 = screen_x(lanes, &view, r.start as f64);
            let x1 = screen_x(lanes, &view, r.end as f64).max(x0 + 2.0);
            let area = Rect::from_min_max(pos2(x0, areas.ruler.top()), pos2(x1, lanes.bottom()));
            painter.rect(area.intersect(tall), 0.0, palette.selection_fill, Stroke::new(1.5, palette.selection), StrokeKind::Inside);
        }
        for (frame, label, right) in [(self.marks.start, "I", true), (self.marks.end, "O", false)] {
            let Some(frame) = frame else { continue };
            let x = screen_x(lanes, &view, frame as f64);
            painter.vline(x, tall.y_range(), Stroke::new(1.5, palette.selection));
            let flag = Rect::from_min_size(pos2(if right { x } else { x - 13.0 }, areas.ruler.top() + 1.0), vec2(13.0, 14.0));
            painter.rect_filled(flag, 2.0, palette.selection);
            painter.text(flag.center(), Align2::CENTER_CENTER, label, FontId::proportional(11.0), Color32::WHITE);
        }
        let len = doc.index.len();
        let x = screen_x(lanes, &view, self.pos as f64);
        if view.ppf >= CELLS_PPF && self.pos < len {
            let cell = Rect::from_min_max(pos2(x - 0.5, lanes.top() + 1.0), pos2(x + view.ppf as f32 - 0.5, areas.video.bottom() - 1.0));
            painter.rect_stroke(cell, 1.0, Stroke::new(2.0, palette.position), StrokeKind::Outside);
        }
        painter.vline(x, tall.y_range(), Stroke::new(1.5, palette.position));
        let top = areas.ruler.top();
        painter.add(egui::Shape::convex_polygon(
            vec![pos2(x - 5.0, top), pos2(x + 5.0, top), pos2(x, top + 7.0)],
            palette.position,
            Stroke::NONE,
        ));
    }
}

/// An audio packet in sight: where it is on the screen and whether the export leaves it out.
struct AudioCell {
    x0: f32,
    x1: f32,
    removed: bool,
}

/// The first of `0..n` that `before` does not hold for.
fn first_not(n: usize, before: impl Fn(usize) -> bool) -> usize {
    let (mut low, mut high) = (0, n);
    while low < high {
        let mid = low + (high - low) / 2;
        if before(mid) {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    low
}

/// Where `t` seconds are on the screen.
fn time_x(rect: Rect, view: &View, index: &Index, t: f64) -> f32 {
    let n = index.frame_at(t);
    screen_x(rect, view, n as f64 + (t - index.time(n)) / index.frame_duration())
}

/// The packets in sight, when they are wide enough to be cells.
fn audio_cells(rect: Rect, view: &View, doc: &Document, track: &AudioTrack) -> Option<Vec<AudioCell>> {
    let index = &doc.index;
    let dur = index.frame_duration();
    let time_at = |f: f64| {
        let n = f.floor().clamp(0.0, index.len().saturating_sub(1) as f64);
        index.time(n as u32) + (f - n).clamp(0.0, 1.0) * dur
    };
    let (start, end) = (time_at(view.first), time_at(view.first + view.visible(rect.width() as f64)));
    let count = track.packets.len();
    let from = first_not(count, |i| track.time(i) + track.duration(i) <= start);
    let to = first_not(count, |i| track.time(i) < end);
    if from >= to || ((view.ppf * track.duration(from) / dur) as f32) < PACKETS_PX {
        return None;
    }
    let kept = stretches(index, track, &doc.plan.kept);
    let cell = |i: usize| {
        let t = track.time(i);
        let next = kept.partition_point(|s| s.packets.end <= i);
        AudioCell {
            x0: time_x(rect, view, index, t),
            x1: time_x(rect, view, index, t + track.duration(i)),
            removed: kept.get(next).is_none_or(|s| !s.packets.contains(&i)),
        }
    };
    Some((from..to).map(cell).collect())
}

fn draw_audio_cells(painter: &Painter, wave: Rect, cells: &[AudioCell], palette: &Palette) {
    let area = wave.shrink2(vec2(0.0, 2.0));
    for c in cells {
        let cell = Rect::from_min_max(pos2(c.x0, area.top()), pos2(c.x1 - 1.0, area.bottom()));
        painter.rect_filled(cell, 1.0, palette.copied_fill);
        if c.removed {
            painter.rect_filled(cell, 1.0, palette.removed_fill);
        }
    }
}

/// Stripes over every run of removed packets, above the waveform.
fn hatch_audio_cells(painter: &Painter, wave: Rect, cells: &[AudioCell], color: Color32) {
    for run in cells.chunk_by(|a, b| a.removed == b.removed) {
        if let (Some(first), Some(last)) = (run.first(), run.last())
            && first.removed
        {
            let area = Rect::from_min_max(pos2(first.x0, wave.top()), pos2(last.x1, wave.bottom()));
            hatch(painter, area.intersect(wave), color, 10.0);
        }
    }
}

fn draw_ruler(painter: &Painter, rect: Rect, view: &View, doc: &Document, palette: &Palette) {
    let painter = painter.with_clip_rect(rect);
    painter.rect_filled(rect, 0.0, palette.ruler);
    let index = &doc.index;
    let len = index.len();
    let fps = 1.0 / index.frame_duration();
    let step = view::tick_step(view.ppf, fps, 84.0);
    let font = FontId::proportional(11.0);
    let tick = |x: f32, label: String| {
        painter.vline(x, rect.bottom() - 7.0..=rect.bottom(), Stroke::new(1.0, palette.weak));
        painter.text(pos2(x + 3.0, rect.top() + 2.0), Align2::LEFT_TOP, label, font.clone(), palette.weak);
    };
    let first = view.first.max(0.0);
    let last = (view.first + view.visible(rect.width() as f64)).min(len as f64);
    match step {
        Step::Frames(n) => {
            let n = n.max(1);
            let mut f = (first as u32 / n).saturating_sub(1) * n;
            while (f as f64) < last && f < len {
                tick(screen_x(rect, view, f as f64), time::format(index.time(f)));
                f += n;
            }
        }
        Step::Seconds(s) => {
            let s = s as f64;
            let from = index.time(first as u32);
            let to = index.time(last as u32) + index.frame_duration();
            let mut t = ((from / s).floor() - 1.0).max(0.0) * s;
            while t <= to && t <= index.end_time() {
                if t >= index.time(0) || t == 0.0 {
                    let n = index.frame_at(t);
                    let part = ((t - index.time(n)) / index.frame_duration()).clamp(0.0, 1.0);
                    tick(screen_x(rect, view, n as f64 + part), time::format_short(t));
                }
                t += s;
            }
        }
    }
}

/// Diagonal stripes over `rect`, fixed to the screen.
fn hatch(painter: &Painter, rect: Rect, color: Color32, spacing: f32) {
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let painter = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
    let h = rect.height();
    let mut x = ((rect.left() - h) / spacing).floor() * spacing;
    while x < rect.right() {
        painter.line_segment([pos2(x, rect.bottom()), pos2(x + h, rect.top())], Stroke::new(1.0, color));
        x += spacing;
    }
}

fn dashed(painter: &Painter, rect: Rect, stroke: Stroke) {
    let corners: [Pos2; 5] = [rect.left_top(), rect.right_top(), rect.right_bottom(), rect.left_bottom(), rect.left_top()];
    painter.extend(egui::Shape::dashed_line(&corners, stroke, 5.0, 4.0));
}

/// A label on a background, centred in `area` at height `y`, if there is room for it.
fn pill_if_fits(painter: &Painter, area: Rect, y: f32, text: &str, font: FontId, color: Color32, back: Color32) -> bool {
    if area.width() <= 8.0 {
        return false;
    }
    let galley = painter.layout_no_wrap(text.to_owned(), font, color);
    let size = galley.size() + vec2(8.0, 2.0);
    if size.x > area.width() {
        return false;
    }
    let rect = Rect::from_center_size(pos2(area.center().x, y), size);
    painter.rect_filled(rect, 3.0, back.gamma_multiply(0.92));
    painter.galley(rect.min + vec2(4.0, 1.0), galley, color);
    true
}

fn pill(painter: &Painter, area: Rect, y: f32, text: &str, font: FontId, color: Color32, back: Color32) {
    pill_if_fits(painter, area, y, text, font, color, back);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lanes_share_the_height() {
        let top = OVERVIEW_H + GAP + RULER_H;
        // Height below the ruler, and the height of the video lane with the waveform shown.
        for (rest, video) in [(40.0, 40.0), (66.0, 39.0), (152.0, 89.0), (173.0, 100.0), (500.0, 100.0)] {
            let rect = Rect::from_min_size(pos2(10.0, 20.0), vec2(800.0, top + rest));
            for waveform in [true, false] {
                let areas = Areas::new(rect, waveform);
                assert_eq!(areas.video.min, areas.ruler.left_bottom());
                assert_eq!(areas.video.width(), rect.width());
                assert_eq!(areas.video.height(), if waveform { video } else { rest }, "{rest}");
                assert_eq!(areas.wave.is_some(), waveform && rest >= 66.0);
                if let Some(wave) = areas.wave {
                    assert_eq!(wave.min, areas.video.left_bottom());
                }
                assert_eq!(areas.lanes().max, rect.max);
            }
        }
    }
}
