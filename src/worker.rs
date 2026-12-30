use crate::{
    audio::Audio,
    mix::{self, Adjustment, Id, Level, Output, Plan, Report, Setting, Track, View},
};
use pulse_ui::{Latest, egui::Context};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub enum Command {
    Refresh,
    Select(Output),
    Adjust(Adjustment),
    Apply(Arc<Plan>),
}

#[derive(Clone)]
enum Reply {
    Ready,
    Failed(Arc<str>),
    Applied(Arc<Report>),
}

struct Update {
    view: View,
    completed: u64,
    reply: Reply,
}

type Updates = Arc<Latest<Result<Update, String>>>;

const PAUSED: u8 = 0;
const LIVE: u8 = 1;
const BACKGROUND: u8 = 2;
const MINIMIZED: u8 = 3;

fn run(commands: Receiver<Command>, updates: Updates, rate: Arc<AtomicU8>) {
    let mut audio = match Audio::new() {
        Ok(audio) => audio,
        Err(e) => {
            updates.post(Err(format!("Can't initialize Core Audio: {e}")));
            return;
        }
    };
    let mut refresh_at = Instant::now();
    let mut levels_at = refresh_at;
    let mut command = None;
    let mut completed = 0;
    let mut reply = Reply::Ready;
    loop {
        let mut refresh = Instant::now() >= refresh_at;
        let mut levels = Instant::now() >= levels_at;
        let mut choice = None;
        if let Some(cmd) = command.take() {
            completed += 1;
            levels = true;
            reply = match cmd {
                Command::Refresh => {
                    refresh = true;
                    Reply::Ready
                }
                Command::Select(output) => {
                    refresh = true;
                    choice = Some(output);
                    Reply::Ready
                }
                Command::Adjust(a) => match mix::adjust(&mut audio, &a) {
                    Ok(()) => Reply::Ready,
                    Err(e) => Reply::Failed(e.into()),
                },
                Command::Apply(plan) => match mix::apply(&mut audio, &plan) {
                    Ok(report) => Reply::Applied(Arc::new(report)),
                    Err(e) => Reply::Failed(e.into()),
                },
            };
        }
        if refresh {
            audio.refresh(choice.as_ref());
            levels = true;
            refresh_at = Instant::now() + Duration::from_secs(3);
        }
        let (peaks, interval) = match rate.load(Ordering::Relaxed) {
            LIVE => (true, 80),
            BACKGROUND => (true, 400),
            MINIMIZED => (false, 2000),
            _ => (false, 400),
        };
        let view = audio.sample(levels, peaks);
        if levels {
            levels_at = Instant::now() + Duration::from_millis(240);
        }
        updates.post(Ok(Update {
            view,
            completed,
            reply: reply.clone(),
        }));
        match commands.recv_timeout(Duration::from_millis(interval)) {
            Ok(cmd) => command = Some(cmd),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

enum Pending {
    Idle,
    Operation,
    Moving { latest: Adjustment, queued: bool },
}

impl Pending {
    fn coalesce(&mut self, next: &Command) -> bool {
        if let Self::Moving { latest, queued } = self
            && let Command::Adjust(a) = next
            && matches!(a.value, Setting::Volume(_))
            && a.output == latest.output
            && a.key == latest.key
        {
            latest.value = a.value;
            *queued = true;
            return true;
        }
        false
    }
}

pub struct Worker {
    pub view: View,
    pub ready: bool,
    pub problem: Option<String>,
    pub undo: Option<Arc<Plan>>,
    pub notice: Option<String>,
    updates: Updates,
    rate: Arc<AtomicU8>,
    task: Option<JoinHandle<()>>,
    sender: Option<SyncSender<Command>>,
    sent: u64,
    pending: Pending,
}

impl Worker {
    pub fn new(ctx: &Context) -> Result<Self, String> {
        let updates = Latest::new(ctx);
        let output = updates.clone();
        let (sender, commands) = mpsc::sync_channel(1);
        let rate = Arc::new(AtomicU8::new(LIVE));
        let mode = rate.clone();
        let task = thread::Builder::new()
            .name("Playback mixer".into())
            .spawn(move || run(commands, output, mode))
            .map_err(|e| format!("Can't start the playback mixer: {e}"))?;
        Ok(Self {
            updates,
            rate,
            task: Some(task),
            sender: Some(sender),
            sent: 0,
            pending: Pending::Idle,
            view: View::default(),
            ready: false,
            problem: None,
            notice: None,
            undo: None,
        })
    }

    pub fn update(&mut self, ctx: &Context, meters: bool) -> Result<(), String> {
        let mode = ctx.input(|i| {
            if i.viewport().minimized == Some(true) {
                MINIMIZED
            } else if !meters {
                PAUSED
            } else if i.focused {
                LIVE
            } else {
                BACKGROUND
            }
        });
        self.rate.store(mode, Ordering::Relaxed);
        if let Some(update) = self.updates.take() {
            let update = update?;
            self.view = update.view;
            self.ready = true;
            if update.completed == self.sent && !matches!(self.pending, Pending::Idle) {
                let pending = std::mem::replace(&mut self.pending, Pending::Idle);
                match update.reply {
                    Reply::Failed(e) => self.problem = Some(e.to_string()),
                    Reply::Applied(report) => {
                        if report.changed > 0 {
                            self.undo = report.undo.clone();
                        }
                        let mut summary = format!("Changed {} control(s).", report.changed);
                        if let Some(e) = &report.first_problem {
                            summary.push_str(&format!(" Skipped {}. {e}", report.skipped));
                            self.problem = Some(summary);
                        } else {
                            self.notice = Some(summary);
                        }
                    }
                    Reply::Ready => {
                        if let Pending::Moving {
                            latest,
                            queued: true,
                        } = pending
                            && let Err(e) = self.submit(Command::Adjust(latest))
                        {
                            self.problem = Some(e);
                        }
                    }
                }
            }
        }
        if self.task.as_ref().is_some_and(JoinHandle::is_finished) {
            return Err("The playback mixer stopped unexpectedly. Reconnect to try again.".into());
        }
        Ok(())
    }

    pub fn busy(&self) -> bool {
        matches!(self.pending, Pending::Operation)
    }

    pub fn display(&self, output: &Id, track: &Track) -> Option<Level> {
        let mut level = *track.level.as_ref().ok()?;
        if let Pending::Moving { latest, .. } = &self.pending
            && &latest.output == output
            && latest.key == track.key
            && let Setting::Volume(volume) = latest.value
        {
            level.volume = volume;
        }
        Some(level)
    }

    pub fn submit(&mut self, command: Command) -> Result<(), String> {
        // A drag keeps at most one write in flight and one latest value for that exact fader.
        if self.pending.coalesce(&command) {
            return Ok(());
        }
        if !matches!(self.pending, Pending::Idle) {
            return Err("Finishing the last mixer change. Try again in a moment.".into());
        }
        let pending = match &command {
            Command::Adjust(a) if matches!(a.value, Setting::Volume(_)) => Pending::Moving {
                latest: a.clone(),
                queued: false,
            },
            _ => Pending::Operation,
        };
        self.sender
            .as_ref()
            .expect("worker sender")
            .try_send(command)
            .map_err(|_| {
                "Can't reach the playback mixer. Try reopening Sound Manager.".to_string()
            })?;
        self.pending = pending;
        self.sent += 1;
        self.problem = None;
        Ok(())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(task) = self.task.take() {
            let _ = task.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        MIXER, OUTPUTS, PRESETS, Panel,
        mix::{Availability, Target},
    };
    use pulse_ui::egui;

    #[test]
    fn narrow_mixer_renders_external_updates_without_sending_commands() {
        let ctx = Context::default();
        let mut fonts = egui::FontDefinitions::default();
        let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
        for name in ["Glyphs", "Semibold"] {
            fonts
                .families
                .insert(egui::FontFamily::Name(name.into()), fallback.clone());
        }
        ctx.set_fonts(fonts);
        let t = pulse_ui::Palette::new(false, "SoundManager");
        t.apply(&ctx, false);
        let selected = Output {
            id: "test".into(),
            name: "Long playback device name ".repeat(6).into(),
            state: Availability::Active,
            media: false,
            console: true,
            calls: false,
        };
        let mut worker = Worker {
            updates: Latest::new(&ctx),
            rate: Arc::new(AtomicU8::new(LIVE)),
            task: None,
            sender: None,
            sent: 0,
            pending: Pending::Idle,
            ready: true,
            problem: None,
            notice: None,
            undo: None,
            view: View {
                outputs: vec![selected.clone()].into(),
                selected: Some(selected),
                tracks: (0..20)
                    .map(|i| Track {
                        key: if i == 0 {
                            Target::Master
                        } else {
                            Target::Session(i.to_string().into())
                        },
                        name: "Long app name ".repeat(8).into(),
                        pid: Some(12345),
                        channels: None,
                        playing: true,
                        level: Ok(Level {
                            volume: 0.992,
                            muted: false,
                        }),
                        peak: Some(0.2),
                    })
                    .collect(),
                warnings: Arc::default(),
            },
        };
        let mut panel = Panel::default();
        for page in [MIXER, OUTPUTS, PRESETS, MIXER] {
            panel.page = page;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(670., 540.),
                )),
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                pulse_ui::body(t).show(ctx, |ui| {
                    let bounds = ui.max_rect();
                    panel.show(ui, t, &mut worker);
                    assert!(
                        bounds.expand(1.).contains_rect(ui.min_rect()),
                        "page {page}: {:?} exceeds {bounds:?}",
                        ui.min_rect()
                    );
                });
            });
            assert!(panel.command.is_none());
            worker.view.tracks[0].level = Ok(Level {
                volume: 0.005,
                muted: true,
            });
        }
    }

    #[test]
    fn drags_only_coalesce_volume_writes_for_the_same_output_and_session() {
        let value = |output: &str, id: &str, value| Adjustment {
            output: output.into(),
            key: Target::Session(id.into()),
            value,
        };
        let mut pending = Pending::Moving {
            latest: value("one", "a", Setting::Volume(0.5)),
            queued: false,
        };
        for other in [
            value("two", "a", Setting::Volume(0.6)),
            value("one", "b", Setting::Volume(0.7)),
            value("one", "a", Setting::Mute(true)),
        ] {
            assert!(!pending.coalesce(&Command::Adjust(other)));
        }
        for n in [0.25, 0.3, 0.4] {
            assert!(pending.coalesce(&Command::Adjust(value("one", "a", Setting::Volume(n)))));
        }
        assert!(
            matches!(pending, Pending::Moving { latest, queued: true } if latest.value == Setting::Volume(0.4))
        );
    }
}
