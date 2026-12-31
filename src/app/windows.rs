//! The shortcut list, about, changelog and update windows.

use super::changelog::{changelog_page_url, changelog_since_current, changelog_ui, releases_url, ChangelogState, UpdateState};
use super::{CutApp, VERSION};
use crate::i18n::{tr, tr_mark, trf};
use crate::icons;
use crate::update;
use eframe::egui::{self, Align2, Color32, RichText, Vec2};
use std::sync::atomic::Ordering;

/// Keys and what they do. Modules that add keys add their rows here.
const SHORTCUTS: &[(&[&str], &str)] = &[
    (&["Space"], tr_mark!("Play / pause")),
    (&["C"], tr_mark!("Play around the cuts")),
    (&["Shift+C"], tr_mark!("Play around the cuts from the current position")),
    (&["Left / Right"], tr_mark!("One frame back / forward")),
    (&["Shift+Left / Right"], tr_mark!("One second back / forward")),
    (&["Ctrl+Left / Right"], tr_mark!("Ten seconds back / forward")),
    (&["Up / Down"], tr_mark!("Previous / next I frame")),
    (&["PgUp / PgDn"], tr_mark!("Previous / next cut edge")),
    (&["Home / End"], tr_mark!("Start / end of the recording")),
    (&["I / O"], tr_mark!("Set the start / end of a part at the current frame")),
    (&["Delete / X"], tr_mark!("Remove the marked range, or delete the selected part from the list")),
    (&["R"], tr_mark!("Restore or keep the marked range, else the part at the position")),
    (&["Esc"], tr_mark!("Clear the marks and the selection")),
    (&["Ctrl+Z", "Ctrl+Y, Ctrl+Shift+Z"], tr_mark!("Undo / redo")),
    (&["+ / -", tr_mark!("Wheel")], tr_mark!("Zoom the timeline")),
    (&[tr_mark!("Shift+wheel"), tr_mark!("Middle drag")], tr_mark!("Move the timeline sideways")),
    (&[tr_mark!("Drag an edge")], tr_mark!("Move the edge of a removed part (with Alt: to I frames)")),
    (&[tr_mark!("Shift+drag on the ruler")], tr_mark!("Mark a range")),
    (&["F"], tr_mark!("Fit the whole recording")),
    (&["M"], tr_mark!("Mute")),
    (&["S"], tr_mark!("Skip or play the removed parts")),
    (&["D"], tr_mark!("Detect commercials with the last detector")),
    (&["Ctrl+O"], tr_mark!("Open a video or a project")),
    (&["Ctrl+S", "Ctrl+Shift+S"], tr_mark!("Save the project / save as")),
    (&["Ctrl+E"], tr_mark!("Export")),
    (&["F1"], tr_mark!("Show this list")),
];

impl CutApp {
    /// Closes the update window, stopping a download (not an install).
    fn close_update(&mut self) {
        if let UpdateState::Running { progress, .. } = &self.update {
            if progress.installing.load(Ordering::Relaxed) {
                return;
            }
            progress.cancel.store(true, Ordering::Relaxed);
        } else {
            self.update = UpdateState::Idle;
        }
        self.show_update = false;
    }

    /// Whether a window that Esc closes is open.
    pub(super) fn window_open(&self) -> bool {
        self.notes.is_some() || self.show_update || self.show_about || self.show_shortcuts || self.show_changelog || self.show_tools
    }

    /// Closes the first open window in this order.
    pub(super) fn close_top_window(&mut self) {
        if self.notes.take().is_some() {
        } else if self.show_update {
            self.close_update();
        } else if self.show_about {
            self.show_about = false;
        } else if self.show_shortcuts {
            self.show_shortcuts = false;
        } else if self.show_changelog {
            self.show_changelog = false;
        } else {
            self.show_tools = false;
        }
    }

    pub(super) fn windows(&mut self, ctx: &egui::Context) {
        self.tools_window_ui(ctx);

        if self.show_shortcuts {
            let mut open = true;
            // A resizable Window keeps its width/height at the default size and never grows
            // to fit a ScrollArea, so measure the content and pass the size explicitly.
            let body = egui::TextStyle::Body.resolve(&ctx.global_style());
            let style = ctx.global_style();
            let item_gap = style.spacing.item_spacing.y;
            let rows: Vec<(Vec<&str>, String)> = SHORTCUTS
                .iter()
                .map(|(keys, what)| (keys.iter().map(|k| tr(*k)).collect(), tr(*what).to_owned()))
                .collect();
            let (mut key_w, mut what_w, mut content_h) = (0.0f32, 0.0f32, 0.0f32);
            ctx.fonts_mut(|f| {
                for (keys, what) in &rows {
                    let mut keys_h = 0.0;
                    for (i, k) in keys.iter().enumerate() {
                        let g = f.layout_no_wrap((*k).to_owned(), body.clone(), Color32::WHITE);
                        key_w = key_w.max(g.size().x);
                        keys_h += g.size().y + if i > 0 { item_gap } else { 0.0 };
                    }
                    let g = f.layout_no_wrap(what.clone(), body.clone(), Color32::WHITE);
                    what_w = what_w.max(g.size().x);
                    content_h += keys_h.max(g.size().y) + 4.0;
                }
            });
            let margin = style.spacing.window_margin.sum();
            let title_h = style.spacing.interact_size.y + item_gap + 4.0;
            let bar = style.spacing.scroll.bar_width + style.spacing.scroll.bar_inner_margin + style.spacing.scroll.bar_outer_margin;
            let want_w = (key_w + what_w + 18.0 + margin.x + bar + 8.0).ceil();
            let want_h = (content_h + margin.y + title_h + bar + 8.0).ceil().min((ctx.content_rect().height() * 0.85).floor());
            window_new(ctx, icons::prefixed(icons::KEYBOARD, tr("Keyboard shortcuts")), true)
                .collapsible(false)
                .title_frame(title_frame(ctx))
                .resizable(true)
                .default_size([want_w, want_h])
                .min_width(key_w + 200.0 + margin.x + bar + 18.0)
                .open(&mut open)
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                        let desc_w = (ui.available_width() - key_w - 18.0 - bar).max(150.0);
                        egui::Grid::new("keys").num_columns(2).spacing([18.0, 4.0]).striped(true).show(ui, |ui| {
                            for (keys, what) in &rows {
                                // ui.vertical fills the whole cell and lays out from the top, so
                                // the description lines up with the first key line.
                                ui.vertical(|ui| {
                                    for k in keys.iter() {
                                        ui.add(egui::Label::new(RichText::new(*k).strong()).extend());
                                    }
                                });
                                ui.vertical(|ui| {
                                    ui.set_max_width(desc_w);
                                    ui.add(egui::Label::new(what.as_str()).wrap());
                                });
                                ui.end_row();
                            }
                        });
                    });
                });
            self.show_shortcuts = open;
        }

        if self.show_about {
            let mut open = true;
            window_new(ctx, tr("About"), true)
                .collapsible(false)
                .title_frame(title_frame(ctx))
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .open(&mut open)
                .show(ctx, |ui| {
                    ui.set_max_width(360.0);
                    ui.vertical_centered(|ui| {
                        if let Some(logo) = &self.logo {
                            ui.add(egui::Image::new((logo.id(), Vec2::splat(96.0))));
                        }
                        ui.label(RichText::new(format!("hdcut {VERSION}")).size(20.0).strong());
                        ui.add(egui::Label::new(tr("Cut parts out of recordings frame by frame: only the frames around each cut are encoded again, everything else is copied.")).wrap());
                        let repo = env!("CARGO_PKG_REPOSITORY");
                        ui.hyperlink_to(repo.trim_start_matches("https://"), repo);
                        ui.add_space(6.0);
                        ui.label(RichText::new(tr("Icons: Lucide (ISC license)")).weak());
                    });
                });
            self.show_about = open;
        }

        if self.show_changelog {
            let mut open = true;
            let mut retry = false;
            let changelog = &self.changelog;
            window_new(ctx, icons::prefixed(icons::SCROLL_TEXT, tr("Changelog")), true)
                .collapsible(false)
                .title_frame(title_frame(ctx))
                .resizable(true)
                .default_size([560.0, 420.0])
                .open(&mut open)
                .show(ctx, |ui| match changelog {
                    ChangelogState::Idle | ChangelogState::Loading(_) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(tr("Loading the changelog from GitHub\u{2026}"));
                        });
                    }
                    ChangelogState::Loaded { text: Ok(text), .. } => {
                        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                            changelog_ui(ui, text, self.cfg.font);
                        });
                    }
                    ChangelogState::Loaded { text: Err(e), .. } => {
                        ui.label(RichText::new(trf!("Could not load the changelog: {error}", error = e)).weak());
                        if ui.button(tr("Retry")).clicked() {
                            retry = true;
                        }
                        ui.hyperlink_to(tr("Open it on GitHub"), changelog_page_url());
                    }
                    ChangelogState::Failed(e) => {
                        ui.label(RichText::new(trf!("Could not load the changelog: {error}", error = e)).weak());
                        if ui.button(tr("Retry")).clicked() {
                            retry = true;
                        }
                        ui.hyperlink_to(tr("Open it on GitHub"), changelog_page_url());
                    }
                });
            self.show_changelog = open;
            if retry {
                self.start_changelog_fetch();
            }
        }

        if self.show_update {
            let mut open = true;
            let mut close = false;
            let mut update = false;
            let mut running = false;
            let mut installing = false;
            let text = match &self.changelog {
                ChangelogState::Loaded { text: Ok(t), latest } => changelog_since_current(t, latest.as_ref()),
                ChangelogState::Loaded { text: Err(e), .. } => trf!("Could not load the release notes: {error}", error = e),
                _ => String::new(),
            };
            window_new(ctx, icons::prefixed(icons::SCROLL_TEXT, tr("Update available")), true)
                .collapsible(false)
                .title_frame(title_frame(ctx))
                .resizable(true)
                .default_size([560.0, 420.0])
                .open(&mut open)
                .show(ctx, |ui| {
                    egui::Panel::bottom("update_buttons").show_separator_line(false).show(ui, |ui| {
                        ui.add_space(6.0);
                        match &self.update {
                            UpdateState::Running { progress, version, .. } => {
                                running = true;
                                let done = progress.done.load(Ordering::Relaxed);
                                let total = progress.total.load(Ordering::Relaxed);
                                installing = progress.installing.load(Ordering::Relaxed);
                                if installing {
                                    ui.label(tr("Installing\u{2026}"));
                                    ui.add(egui::ProgressBar::new(1.0));
                                } else {
                                    ui.label(trf!("Downloading hdcut {version}\u{2026}", version));
                                    if total > 0 {
                                        ui.add(egui::ProgressBar::new((done as f32 / total as f32).min(1.0)).show_percentage());
                                    } else {
                                        ui.add(egui::ProgressBar::new(0.0).animate(true));
                                    }
                                }
                                ui.add_space(4.0);
                            }
                            UpdateState::Failed(e) => {
                                ui.colored_label(ui.visuals().error_fg_color, e.as_str());
                                ui.hyperlink_to(tr("Download it from the releases page"), releases_url());
                                ui.add_space(4.0);
                            }
                            UpdateState::Idle => {}
                        }
                        ui.horizontal(|ui| {
                            if ui.add_enabled(!running, egui::Button::new(tr("Update"))).clicked() {
                                update = true;
                            }
                            // An install cannot be stopped half way.
                            if ui.add_enabled(!installing, egui::Button::new(tr("Cancel"))).clicked() {
                                close = true;
                            }
                        });
                    });
                    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                        changelog_ui(ui, &text, self.cfg.font);
                    });
                });
            let mut keep_open = open && !close;
            if update {
                if let Some(target) = update::supported() {
                    self.start_update(target);
                } else {
                    ctx.open_url(egui::OpenUrl::new_tab(releases_url()));
                    keep_open = false;
                }
            }
            if !keep_open && !installing {
                self.close_update();
            }
        }
    }
}

/// Frame of the window title bars: the default window frame with a smaller vertical margin
/// (the title bar height is the heading row height plus the frame's vertical margin).
pub(super) fn title_frame(ctx: &egui::Context) -> egui::Frame {
    let style = ctx.global_style();
    let x = style.spacing.window_margin.left;
    egui::Frame::window(&style).inner_margin(egui::Margin::symmetric(x, 1))
}

/// A window with the shared title look and a title centred on the full window width.
/// egui centres the title in the space left of the close button, so a spacer as wide as that
/// button (same size as egui's `title_ui` allocates) is put before the title when `closable`
/// (the window then also gets `.open(..)`), which balances it.
pub(super) fn window_new(ctx: &egui::Context, text: impl Into<String>, closable: bool) -> egui::Window<'static> {
    let style = ctx.global_style();
    let heading = egui::TextStyle::Heading.resolve(&style);
    let height = ctx.fonts_mut(|f| f.row_height(&heading));
    let side = height.max(style.spacing.icon_width);
    let mut atoms = egui::Atoms::default();
    if closable {
        atoms.push_right(egui::Atom::custom(egui::IdSalt::new("title_balance"), Vec2::splat(side)));
    }
    atoms.push_right(title(ctx, text));
    egui::Window::new(atoms)
}

/// Title text of the windows: the heading size at 85%, so every window's title bar matches.
pub(super) fn title(ctx: &egui::Context, text: impl Into<String>) -> RichText {
    let size = egui::TextStyle::Heading.resolve(&ctx.global_style()).size * 0.85;
    RichText::new(text).size(size)
}
