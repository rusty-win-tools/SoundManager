#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod mix;
mod worker;

use mix::{Adjustment, Availability, Output, Plan, Preset, Saved, Setting, Target, Track, View};
use pulse_ui::{
    self as ui, Palette, Shell, eframe,
    egui::{
        self, Align, Button, Context, Key, Label, Layout, Modifiers, RichText, ScrollArea, Slider,
        Ui, vec2,
    },
};
use std::{sync::Arc, time::Duration};
use worker::{Command, Worker};

const MIXER: usize = 0;
const OUTPUTS: usize = 1;
const PRESETS: usize = 2;

fn main() {
    ui::run("SoundManager", |cc, shell| SoundManager {
        shell,
        worker: Worker::new(&cc.egui_ctx),
        panel: Panel::default(),
    });
}

struct SoundManager {
    shell: Shell,
    worker: Result<Worker, String>,
    panel: Panel,
}

enum Dialog {
    Apply(Arc<Plan>),
    Replace(Saved),
}

struct Panel {
    page: usize,
    filter: String,
    output_filter: String,
    playing_only: bool,
    show_offline: bool,
    meters: bool,
    cap: u8,
    saved: Option<Saved>,
    dialog: Option<Dialog>,
    command: Option<Command>,
    notice: Option<String>,
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            page: MIXER,
            filter: String::new(),
            output_filter: String::new(),
            playing_only: false,
            show_offline: true,
            meters: true,
            cap: 40,
            saved: None,
            dialog: None,
            command: None,
            notice: None,
        }
    }
}

fn shortcut(ctx: &Context, modifiers: Modifiers, key: Key) -> bool {
    ctx.input(|i| {
        i.events.iter().any(|event| {
            matches!(event, egui::Event::Key {
                key: pressed, pressed: true, repeat: false, modifiers: pressed_modifiers, ..
            } if *pressed == key && pressed_modifiers.matches_exact(modifiers))
        })
    })
}

fn device_status(output: &Output) -> String {
    let mut labels = vec![match output.state {
        Availability::Active => "Connected",
        Availability::Missing => "Not present",
        Availability::Unplugged => "Unplugged",
        Availability::Disabled => "Disabled",
    }];
    if output.media {
        labels.push("Media default");
    }
    if output.console {
        labels.push("System default");
    }
    if output.calls {
        labels.push("Calls default");
    }
    labels.join("  ·  ")
}

fn peak(ui: &mut Ui, t: Palette, enabled: bool, value: Option<f32>) {
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), 16.), egui::Sense::hover());
    let bar = egui::Rect::from_center_size(
        egui::pos2(rect.center().x - 36., rect.center().y),
        vec2((rect.width() - 72.).max(1.), 7.),
    );
    ui.painter().rect_filled(bar, 4, t.line);
    let text = if !enabled {
        "Paused".to_string()
    } else if let Some(n) = value {
        let db = 20. * n.max(0.001).log10();
        let mut fill = bar;
        fill.set_width(bar.width() * (1. + db / 60.).clamp(0., 1.));
        let color = if db > -1. {
            t.danger
        } else if db > -6. {
            t.warning
        } else {
            t.accent
        };
        if fill.width() > 0. {
            ui.painter().rect_filled(fill, 4, color);
        }
        if db <= -60. {
            "≤ -60 dB".into()
        } else {
            format!("{db:.0} dB")
        }
    } else {
        "No meter".into()
    };
    ui::text(
        ui,
        rect,
        &text,
        egui::FontId::proportional(ui::CAPTION),
        t.sub,
        Align::Max,
    );
    response.on_hover_text(
        "Playback peak, -60 to 0 dBFS. Windows may report a signal before volume or mute.",
    );
}

fn track_detail(track: &Track) -> String {
    if track.key == Target::Master {
        return match track.channels {
            Some(1) => "Mono".into(),
            Some(2) => "Stereo".into(),
            Some(n) => format!("{n} channels"),
            None => "Output volume".into(),
        };
    }
    let state = if track.playing { "Active" } else { "Idle" };
    match track.pid {
        Some(pid) => format!("{state}  ·  PID {pid}"),
        None => state.into(),
    }
}

impl Panel {
    fn adjust(&mut self, output: &Output, track: &Track, value: Setting) {
        self.command = Some(Command::Adjust(Adjustment {
            output: output.id.clone(),
            key: track.key.clone(),
            value,
        }));
    }

    fn preview(&mut self, view: &View, preset: Preset<'_>) {
        match Plan::preview(view, preset) {
            Ok(plan) => self.dialog = Some(Dialog::Apply(Arc::new(plan))),
            Err(e) => self.notice = Some(e),
        }
    }

    fn strip(&mut self, ui: &mut Ui, t: Palette, worker: &Worker, output: &Output, track: &Track) {
        ui.push_id((&output.id, &track.key), |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(56.);
                let width = ui.available_width();
                let name_width = (width * 0.28).clamp(125., 280.);
                let label = ui.allocate_ui_with_layout(
                    vec2(name_width, 54.), Layout::top_down(Align::Min), |ui| {
                        ui.set_min_width(name_width);
                        ui.spacing_mut().item_spacing.y = 2.;
                        let label = ui.add(Label::new(RichText::new(track.name.as_ref()).font(ui::bold(ui::BODY))).truncate())
                            .on_hover_text(track.label());
                        ui.add(Label::new(ui::small(t, track_detail(track))).truncate());
                        label.id
                    }).inner;
                let Some(level) = worker.display(&output.id, track) else {
                    if let Err(problem) = &track.level {
                        ui.add(Label::new(RichText::new(problem.as_ref()).color(t.warning)).truncate())
                            .on_hover_text(problem.as_ref());
                    }
                    return;
                };
                let mute = if level.muted { "Unmute" } else { "Mute" };
                if ui.add_sized([88., ui::CONTROL], Button::new(mute).selected(level.muted))
                    .labelled_by(label)
                    .on_hover_text(format!("{mute} {}", track.name)).clicked() {
                    self.adjust(output, track, Setting::Mute(!level.muted));
                }
                let fader_width = (ui.available_width() - 80.).max(145.);
                ui.allocate_ui_with_layout(
                    vec2(fader_width, 56.), Layout::top_down(Align::Min), |ui| {
                        ui.set_min_width(fader_width);
                        ui.spacing_mut().slider_width = (fader_width - 76.).max(65.);
                        ui.spacing_mut().item_spacing.y = 3.;
                        let original = (level.volume * 100.).round() as u8;
                        let mut percent = original;
                        let changed = ui.add(
                            Slider::new(&mut percent, 0..=100)
                                .step_by(1.).suffix("%").trailing_fill(true)
                                .update_while_editing(false)
                        ).labelled_by(label)
                            .on_hover_text("Drag, use arrow keys or click the number to type a percentage. Mute stays separate.")
                            .changed();
                        if changed && percent != original {
                            self.adjust(output, track, Setting::Volume(f32::from(percent) / 100.));
                        }
                        peak(ui, t, self.meters, track.peak);
                    });
                let (text, hint, preset) = if track.key == Target::Master {
                    ("Quiet", "Preview a 20% master ceiling", Preset::Quiet)
                } else {
                    ("Solo", "Preview muting the other app sessions", Preset::Solo(track))
                };
                if ui.add_sized([70., ui::CONTROL], Button::new(text)).on_hover_text(hint).clicked() {
                    self.preview(&worker.view, preset);
                }
            });
        });
    }

    fn output_context(&mut self, ui: &mut Ui, t: Palette, worker: &Worker) {
        let view = &worker.view;
        ui::panel(ui, t, |ui| {
            ui.horizontal(|ui| {
                if ui
                    .button("Outputs")
                    .on_hover_text("Choose a playback output to edit")
                    .clicked()
                {
                    self.page = OUTPUTS;
                }
                if let Some(out) = &view.selected {
                    let flag = if !out.available() {
                        "Unavailable"
                    } else if out.media {
                        "Media default"
                    } else {
                        "Editing"
                    };
                    ui::badge(ui, t, flag);
                    ui.add(Label::new(ui::section(out.name.as_ref())).truncate())
                        .on_hover_text(format!("{}\n{}", out.name, device_status(out)));
                } else {
                    ui.label(ui::section("No connected playback output"));
                }
            });
            let Some(out) = view.active() else {
                ui.label("Connect a playback device or enable one in Windows Sound settings. Choose Outputs to edit another device, or press F5.");
                return;
            };
            if !out.media {
                let default = view
                    .outputs
                    .iter()
                    .find(|d| d.media)
                    .map_or("unavailable", |d| d.name.as_ref());
                let hint = format!("Editing only. Windows media default: {default}");
                ui.add(Label::new(ui::small(t, &hint)).truncate())
                    .on_hover_text(hint);
            }
            if self.page == MIXER
                && let Some(master) = view.master()
            {
                self.strip(ui, t, worker, out, master);
            }
        });
    }

    fn mixer(&mut self, ui: &mut Ui, t: Palette, worker: &Worker) {
        self.output_context(ui, t, worker);
        let view = &worker.view;
        let Some(out) = view.active() else { return };
        ui::panel(ui, t, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(ui::section(format!("Apps  ·  {}", view.apps().count())));
                let width = (ui.available_width() - 310.).clamp(108., 460.);
                ui::search(ui, &mut self.filter, "Name or PID", width);
                if ui::glyph_button(ui, "\u{e711}", "Clear search").clicked() {
                    self.filter.clear();
                }
                ui.checkbox(&mut self.playing_only, "Active only");
                ui.checkbox(&mut self.meters, "Live peaks");
            });
            let mut filter = ui::TextFilter::new(self.filter.trim());
            let tracks: Vec<_> = view
                .apps()
                .filter(|track| {
                    (!self.playing_only || track.playing)
                        && (filter.matches(&track.name)
                            || track.pid.is_some_and(|p| filter.matches(&p.to_string())))
                })
                .collect();
            if tracks.is_empty() {
                ui.add_space(ui::GAP);
                if view.apps().next().is_none() {
                    ui.label(ui::section("No playback sessions on this output"));
                    ui.label(ui::small(t, "Play audio in an app, check its output in Windows, then wait a few seconds or press F5."));
                } else {
                    ui.label("No sessions match this filter.");
                    if ui.button("Show all apps").clicked() {
                        self.filter.clear();
                        self.playing_only = false;
                    }
                }
                return;
            }
            ui.separator();
            ScrollArea::vertical()
                .id_salt(("sessions", &out.id))
                .auto_shrink([false, true])
                .show_rows(ui, 56., tracks.len(), |ui, range| {
                    for track in &tracks[range] {
                        self.strip(ui, t, worker, out, track);
                    }
                });
        });
    }

    fn outputs(&mut self, ui: &mut Ui, t: Palette, view: &View) {
        ui.label(
            "Choose an output to edit. This never reroutes audio or changes the Windows default.",
        );
        ui.horizontal_wrapped(|ui| {
            ui::search(
                ui,
                &mut self.output_filter,
                "Find a device  ·  Ctrl+F",
                (ui.available_width() - 320.).clamp(180., 460.),
            );
            if ui::glyph_button(ui, "\u{e711}", "Clear search").clicked() {
                self.output_filter.clear();
            }
            ui.checkbox(&mut self.show_offline, "Include unavailable");
            ui::badge(
                ui,
                t,
                &format!(
                    "{} ready",
                    view.outputs.iter().filter(|o| o.available()).count()
                ),
            );
        });
        let mut filter = ui::TextFilter::new(self.output_filter.trim());
        let mut found = false;
        ScrollArea::vertical().id_salt("endpoints").show(ui, |ui| {
            for output in view.outputs.iter().filter(|o| (self.show_offline || o.available()) && filter.matches(&o.name)) {
                found = true;
                let selected = view.selected.as_ref().is_some_and(|o| o.id == output.id);
                let detail = device_status(output);
                let hint = format!("{}\n{detail}", output.name);
                ui.push_id(&output.id, |ui| {
                    ui.add_enabled_ui(output.available(), |ui| {
                        if ui::item(ui, t, &output.name, &detail, selected)
                            .on_hover_text(&hint).on_disabled_hover_text(hint).clicked() {
                            self.command = Some(Command::Select(output.clone()));
                            self.page = MIXER;
                            self.filter.clear();
                            self.playing_only = false;
                        }
                    });
                });
            }
            if !found {
                ui::empty(ui, t, "\u{e767}", "No matching outputs", "Clear the search or include unavailable devices. Check Windows Sound settings, then press F5.");
            }
        });
    }

    fn remember(&mut self, saved: Saved) {
        self.notice = Some(format!(
            "Remembered {} level(s) in this window.",
            saved.levels.len()
        ));
        self.saved = Some(saved);
    }

    fn presets(&mut self, ui: &mut Ui, t: Palette, worker: &Worker) {
        self.output_context(ui, t, worker);
        let view = &worker.view;
        let Some(output) = view.active() else { return };
        ui.label(ui::small(t, "Preview before applying. App actions include idle and filtered sessions, not just the visible list."));
        ui::panel(ui, t, |ui| {
            ui.columns(2, |columns| {
                if ui::item(
                    &mut columns[0],
                    t,
                    "Quiet output",
                    "Cap master at 20% without unmuting",
                    false,
                )
                .clicked()
                {
                    self.preview(view, Preset::Quiet);
                }
                if ui::item(
                    &mut columns[1],
                    t,
                    "Mute apps",
                    "Leave the master control alone",
                    false,
                )
                .clicked()
                {
                    self.preview(view, Preset::MuteApps);
                }
            });
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                let label = ui.label("Cap app levels");
                ui.spacing_mut().slider_width = (ui.available_width() - 230.).clamp(105., 360.);
                ui.add(
                    Slider::new(&mut self.cap, 1..=99)
                        .suffix("%")
                        .trailing_fill(true),
                )
                .labelled_by(label.id);
                if ui.button("Preview").clicked() {
                    self.preview(view, Preset::Limit(self.cap));
                }
            });
            ui.label(ui::small(t, "Caps only lower levels. For one app, use Solo in the mixer to mute other sessions."));
        });
        ui::panel(ui, t, |ui| {
            ui.label(ui::section("Remember levels"));
            ui.label("Keep one mix in memory for this output and these exact app sessions. Volume only; mute is never restored. Closing the window forgets it.");
            let can_restore = self
                .saved
                .as_ref()
                .is_some_and(|s| s.output.id == output.id);
            if let Some(saved) = &self.saved {
                ui.label(ui::small(
                    t,
                    format!("{} level(s)  ·  {}", saved.levels.len(), saved.output.name),
                ));
            }
            ui.horizontal_wrapped(|ui| {
                if ui.button("Remember current").clicked() {
                    match Saved::capture(view) {
                        Ok(saved) if self.saved.is_some() => {
                            self.dialog = Some(Dialog::Replace(saved))
                        }
                        Ok(saved) => self.remember(saved),
                        Err(e) => self.notice = Some(e),
                    }
                }
                if ui
                    .add_enabled(can_restore, Button::new("Preview restore"))
                    .on_disabled_hover_text(
                        "Remember levels first, then return to the same output.",
                    )
                    .clicked()
                    && let Some(saved) = &self.saved
                {
                    match Plan::preview(view, Preset::Restore(saved)) {
                        Ok(plan) => self.dialog = Some(Dialog::Apply(Arc::new(plan))),
                        Err(e) => self.notice = Some(e),
                    }
                }
            });
        });
    }

    fn confirm(&mut self, ctx: &Context, t: Palette, worker: &Worker) {
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        let mut apply = false;
        let close = ui::dialog(ctx, t, "Review changes", |ui| {
            let (button, available) = match &dialog {
                Dialog::Replace(saved) => {
                    ui.label(format!(
                        "Replace the remembered mix with {} levels from {}?",
                        saved.levels.len(),
                        saved.output.name
                    ));
                    ui.label(ui::small(t, "The previous mix will be forgotten. This does not change any Windows volume."));
                    ("Replace", true)
                }
                Dialog::Apply(plan) => {
                    ui.add(Label::new(RichText::new(&plan.title).strong()).truncate())
                        .on_hover_text(&plan.title);
                    ui.add(
                        Label::new(ui::small(
                            t,
                            format!("{}  ·  {} control(s)", plan.output.name, plan.edits.len()),
                        ))
                        .truncate(),
                    )
                    .on_hover_text(plan.output.name.as_ref());
                    if plan.edits.iter().any(|e| e.can_get_louder()) {
                        ui.colored_label(t.warning, "This can raise volume or unmute sound.");
                    }
                    ScrollArea::vertical().max_height(155.).show(ui, |ui| {
                        for edit in &plan.edits {
                            let change = match edit.value {
                                Setting::Volume(v) => format!(
                                    "{:.1}%  →  {:.1}%",
                                    edit.before.volume * 100.,
                                    v * 100.
                                ),
                                Setting::Mute(true) => "Mute".into(),
                                Setting::Mute(false) => "Unmute".into(),
                            };
                            ui.horizontal(|ui| {
                                ui.add_sized(
                                    [245., 22.],
                                    Label::new(&edit.label).halign(Align::Min).truncate(),
                                )
                                .on_hover_text(&edit.label);
                                ui.label(change);
                            });
                        }
                    });
                    if plan.unavailable > 0 {
                        ui.colored_label(
                            t.warning,
                            format!("{} unavailable and not included.", plan.unavailable),
                        );
                    }
                    let same_output = worker.view.active().is_some_and(|d| d.id == plan.output.id);
                    if !same_output {
                        ui.colored_label(t.warning, "Output unavailable. Cancel and reselect it.");
                    } else {
                        ui.label(ui::small(t, "Only these controls are affected. Ended sessions and controls changed since preview will be skipped."));
                    }
                    if !plan.undoing && worker.undo.is_some() {
                        ui.label(ui::small(
                            t,
                            "Applying replaces the previous quick-action undo.",
                        ));
                    }
                    (if plan.undoing { "Undo" } else { "Apply" }, same_output)
                }
            };
            ui.horizontal(|ui| {
                let cancel = ui.button("Cancel").clicked();
                apply = ui
                    .add_enabled_ui(available && !worker.busy(), |ui| ui::primary(ui, t, button))
                    .inner
                    .clicked();
                cancel || apply
            })
            .inner
        });
        if apply {
            match dialog {
                Dialog::Apply(plan) => self.command = Some(Command::Apply(plan)),
                Dialog::Replace(saved) => self.remember(saved),
            }
        } else if !close {
            self.dialog = Some(dialog);
        }
    }
}

fn guide(ui: &mut Ui, t: Palette) {
    for (title, detail) in [
        (
            "Edit, don’t reroute",
            "Sound Manager starts on the media default when available. Outputs selects the mixer to edit, not where Windows sends sound. The selection stays pinned even if Windows changes defaults or the device disconnects.",
        ),
        (
            "Playback sessions",
            "A program can open several sessions or keep one idle. Look for the right PID, name and live peak. Active means Windows reports an active stream, not necessarily audible sound. Exclusive playback may bypass shared volume controls.",
        ),
        (
            "Levels and peaks",
            "Drag a slider or click its percentage to type. Mute is independent. Meters display sampled playback peaks in dBFS, not acoustic loudness. Some drivers report a pre-mute peak or no meter at all. No audio is recorded.",
        ),
        (
            "Quick actions and undo",
            "Quiet and caps only reduce levels. Solo mutes the other sessions; it never unmutes the chosen one. Preview includes idle and filtered sessions. Undo covers the last successful quick action in this window, not individual slider or mute changes. Return to its original output to use it.",
        ),
    ] {
        ui::panel(ui, t, |ui| {
            ui.label(ui::section(title));
            ui.label(detail);
        });
    }
    ui::panel(ui, t, |ui| {
        ui.label(ui::section("Keyboard"));
        for (key, action) in [
            ("F5", "Refresh devices and sessions"),
            ("Ctrl+M", "Toggle master mute in the mixer"),
            ("Ctrl+F", "Find an app or output"),
            ("Ctrl+U", "Preview quick-action undo"),
            ("Ctrl+B", "Toggle the sidebar"),
        ] {
            ui::property(ui, t, key, action);
        }
    });
}

impl Panel {
    fn show(&mut self, ui: &mut Ui, t: Palette, worker: &mut Worker) {
        let view = &worker.view;
        let enabled = worker.ready && !worker.busy() && self.dialog.is_none();
        let heading = ["Volume mixer", "Outputs", "Quick actions", "Guide"][self.page];
        ui::header(ui, heading, |ui| {
            ui.add_enabled_ui(enabled, |ui| {
                if ui.button("Refresh  ·  F5").clicked()
                    || (enabled && shortcut(ui.ctx(), Modifiers::NONE, Key::F5))
                {
                    self.command = Some(Command::Refresh);
                }
                let undo = worker
                    .undo
                    .as_ref()
                    .filter(|p| view.active().is_some_and(|d| d.id == p.output.id));
                let hint = worker.undo.as_ref().map_or_else(
                    || "No quick action to undo".to_string(),
                    |p| format!("{} on {}", p.title, p.output.name),
                );
                let button = ui
                    .add_enabled(undo.is_some(), Button::new("Undo action"))
                    .on_hover_text("Review quick-action undo  ·  Ctrl+U")
                    .on_disabled_hover_text(hint);
                if let Some(plan) = undo
                    && (button.clicked()
                        || (enabled && shortcut(ui.ctx(), Modifiers::CTRL, Key::U)))
                {
                    self.dialog = Some(Dialog::Apply(plan.clone()));
                }
                if self.page == MIXER {
                    if ui::primary(ui, t, "Quick actions").clicked() {
                        self.page = PRESETS;
                    }
                } else if ui::primary(ui, t, "Mixer").clicked() {
                    self.page = MIXER;
                }
            });
            if worker.busy() {
                ui.spinner();
            }
        });
        if !worker.ready {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Reading Windows playback devices…");
            });
            return;
        }
        if let Some(e) = &worker.problem {
            let dismiss = ui
                .horizontal(|ui| {
                    let dismiss = ui.button("Dismiss").clicked();
                    ui.add(Label::new(RichText::new(e).color(t.danger)).truncate())
                        .on_hover_text(e);
                    dismiss
                })
                .inner;
            if dismiss {
                worker.problem = None;
            }
        }
        if !view.warnings.is_empty() {
            let summary = view.warnings.join("  ·  ");
            ui.add(Label::new(RichText::new(&summary).color(t.warning)).truncate())
                .on_hover_text(summary);
        }
        if enabled
            && self.page == MIXER
            && shortcut(ui.ctx(), Modifiers::CTRL, Key::M)
            && let (Some(out), Some(master)) = (view.active(), view.master())
            && let Ok(level) = master.level
        {
            self.adjust(out, master, Setting::Mute(!level.muted));
        }
        ui.add_enabled_ui(!worker.busy(), |ui| match self.page {
            MIXER => self.mixer(ui, t, worker),
            OUTPUTS => self.outputs(ui, t, view),
            page => {
                ScrollArea::vertical().id_salt(page).show(ui, |ui| {
                    if page == PRESETS {
                        self.presets(ui, t, worker);
                    } else {
                        guide(ui, t);
                    }
                });
            }
        });
    }
}

impl eframe::App for SoundManager {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.shell.nav(
            ctx,
            &mut self.panel.page,
            &[
                ("\u{e767}", "Mixer"),
                ("\u{e7f5}", "Outputs"),
                ("\u{e9e9}", "Quick actions"),
                ("\u{e946}", "Guide"),
            ],
            "Ctrl+M   Master mute\nF5            Refresh",
        );
        let t = self.shell.t;
        ctx.request_repaint_after(Duration::from_secs(3));
        if let Ok(worker) = &mut self.worker
            && let Err(e) = worker.update(ctx, self.panel.meters && self.panel.page == MIXER)
        {
            self.worker = Err(e);
            self.panel.dialog = None;
        }
        match &mut self.worker {
            Ok(worker) => {
                ui::body(t).show(ctx, |ui| self.panel.show(ui, t, worker));
                self.panel.confirm(ctx, t, worker);
                if let Some(command) = self.panel.command.take()
                    && let Err(e) = worker.submit(command)
                {
                    self.panel.notice = Some(e);
                }
                if let Some(message) = self.panel.notice.take().or_else(|| worker.notice.take()) {
                    self.shell.notice(message);
                }
            }
            Err(e) => {
                let mut retry = false;
                ui::body(t).show(ctx, |ui| {
                    ui.heading("Playback mixer unavailable");
                    ui.colored_label(t.danger, e.as_str());
                    retry = ui::primary(ui, t, "Reconnect").clicked();
                });
                if retry {
                    self.worker = Worker::new(ctx);
                }
            }
        }
        self.shell.finish(ctx);
    }
}
