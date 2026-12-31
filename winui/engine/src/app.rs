use anyhow::{Context, Result, anyhow, bail, ensure};
use rusty_soundmanager_engine::{
    audio::Audio,
    mix::{
        self, Adjustment, Availability, Controls, Edit, Level, Output, Plan, Preset, Saved,
        Setting, Target, View,
    },
};
use serde_json::{Value, json};
use std::{fs::File, path::Path, sync::Arc};

#[derive(Default)]
pub struct Engine {
    session: Option<File>,
    device: Option<Audio>,
    revision: u64,
    saved: Option<Saved>,
    undo: Option<Arc<Plan>>,
    pending: Option<Change>,
    ticket: u64,
    layout: View,
}

enum Change {
    Single(Adjustment, Level),
    Group(Arc<Plan>),
}

#[derive(serde::Serialize)]
struct OutputRow<'a> {
    name: &'a str,
    details: String,
    available: bool,
    selected: bool,
}

fn audio<T>(result: Result<T, String>) -> Result<T> {
    result.map_err(|message| anyhow!(message))
}

fn lock_session(path: &Path) -> Result<File> {
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    file.try_lock()
        .context("Another Sound Manager preview is connected. Use its window or close it first.")?;
    Ok(file)
}

fn describe(output: &Output) -> String {
    let mut details = vec![match output.state {
        Availability::Active => "Connected",
        Availability::Disabled => "Disabled",
        Availability::Missing => "Not present",
        Availability::Unplugged => "Unplugged",
    }];
    if output.media {
        details.push("Media default");
    }
    if output.console {
        details.push("System default");
    }
    if output.calls {
        details.push("Calls default");
    }
    details.join("  ·  ")
}

fn change_label(edit: &Edit) -> String {
    let value = match edit.value {
        Setting::Volume(n) => format!("{:.1}% → {:.1}%", edit.before.volume * 100., n * 100.),
        Setting::Mute(true) => "Mute".to_string(),
        Setting::Mute(false) => "Unmute".to_string(),
    };
    format!("{}: {value}", edit.label)
}

fn percent(request: &Value) -> Result<u8> {
    request["percent"]
        .as_u64()
        .filter(|n| *n <= 100)
        .map(|n| n as u8)
        .context("Choose a whole percentage from 0 to 100.")
}

fn index(request: &Value) -> Result<usize> {
    usize::try_from(request["index"].as_u64().context("Select a row.")?).context("Invalid row.")
}

// Controls are addressed by revision and index. Never reuse a row just because
// a new session has the same application name, PID or level.
fn same_layout(before: &View, after: &View) -> bool {
    let output = |o: &Output| {
        (
            o.id.clone(),
            o.name.clone(),
            o.state,
            o.media,
            o.console,
            o.calls,
        )
    };
    before.selected.as_ref().map(output) == after.selected.as_ref().map(output)
        && before
            .outputs
            .iter()
            .map(output)
            .eq(after.outputs.iter().map(output))
        && before.warnings == after.warnings
        && before.tracks.len() == after.tracks.len()
        && before.tracks.iter().zip(&after.tracks).all(|(a, b)| {
            a.key == b.key
                && a.name == b.name
                && a.pid == b.pid
                && a.channels == b.channels
                && a.level.as_ref().err() == b.level.as_ref().err()
        })
}

impl Engine {
    fn device(&mut self) -> Result<&mut Audio> {
        self.device
            .as_mut()
            .context("Connect to Windows playback first.")
    }

    fn snapshot(&mut self, choice: Option<&Output>) -> Result<Value> {
        self.pending = None;
        self.revision += 1;
        self.device()?.refresh(choice);
        let view = self.device()?.sample(true, false);
        let snapshot = self.describe_view(&view);
        self.layout = view;
        Ok(snapshot)
    }

    fn describe_view(&self, view: &View) -> Value {
        let outputs: Vec<_> = view
            .outputs
            .iter()
            .map(|o| OutputRow {
                name: &o.name,
                details: describe(o),
                available: o.available(),
                selected: view.selected.as_ref().is_some_and(|d| d.id == o.id),
            })
            .collect();
        let tracks: Vec<_> = view
            .tracks
            .iter()
            .map(|t| {
                json!({
                    "label": t.label(), "master": t.key == Target::Master, "playing": t.playing,
                    "channels": t.channels,
                    "volume": t.level.as_ref().ok().map(|l| (l.volume * 100.).round() as u8),
                    "muted": t.level.as_ref().ok().map(|l| l.muted),
                    "error": t.level.as_ref().err().map(|s| &**s)
                })
            })
            .collect();
        json!({
            "revision": self.revision, "tracks": tracks, "outputs": outputs,
            "selected": view.selected.as_ref().map(|o| format!("{}  ·  {}", o.name, describe(o))),
            "editingOnly": view.active().is_some_and(|o| !o.media),
            "mediaDefault": view.outputs.iter().find(|o| o.media).map(|o| o.name.as_ref()),
            "active": view.active().is_some(), "warnings": view.warnings.join("\n"),
            "canRestore": self.saved.as_ref().is_some_and(|s| view.active().is_some_and(|o| o.id == s.output.id)),
            "canUndo": self.undo.as_ref().is_some_and(|p| view.active().is_some_and(|o| o.id == p.output.id)),
            "saved": self.saved.as_ref().map(|s| format!("{} levels on {}", s.levels.len(), s.output.name)),
            "undo": self.undo.as_ref().map(|p| format!("{} on {}", p.title, p.output.name))
        })
    }

    fn watch(&mut self, request: &Value) -> Result<Value> {
        ensure!(
            self.pending.is_none(),
            "Finish reviewing the current change first."
        );
        let peaks = request["peaks"] == true;
        ensure!(
            !peaks || request["consent"] == true,
            "Enable live playback peaks first."
        );
        let device = self.device()?;
        let rescan = request["rescan"] == true;
        if rescan {
            device.refresh(None);
        }
        let view = device.sample(rescan || request["levels"] == true, peaks);
        let snapshot = (!same_layout(&self.layout, &view)).then(|| {
            self.revision += 1;
            self.describe_view(&view)
        });
        let levels: Vec<_> = view
            .tracks
            .iter()
            .map(|t| {
                json!({
                    "playing":t.playing,
                    "volume":t.level.as_ref().ok().map(|level| (level.volume * 100.).round() as u8),
                    "muted":t.level.as_ref().ok().map(|level| level.muted),
                    "peak":t.peak.map(|p| (20. * p.max(0.001).log10()).clamp(-60., 0.))
                })
            })
            .collect();
        if snapshot.is_some() {
            self.layout = view;
        }
        Ok(json!({"snapshot":snapshot,"levels":levels}))
    }

    fn preview(&mut self, request: &Value, view: &View) -> Result<Value> {
        self.pending = None;
        let output = view.active().context("Select a connected output first.")?;
        let track = || {
            view.tracks
                .get(index(request)?)
                .context("Session ended. Refresh the mixer.")
        };
        let action = request["action"].as_str().context("Choose an action.")?;
        let group = match action {
            "level" | "mute" => {
                let t = track()?;
                let before = *t.level.as_ref().map_err(|e| anyhow!("{e}"))?;
                let value = if action == "level" {
                    Setting::Volume(f32::from(percent(request)?) / 100.)
                } else {
                    Setting::Mute(
                        request["mute"]
                            .as_bool()
                            .context("Specify the mute state.")?,
                    )
                };
                ensure!(
                    value != Setting::Mute(before.muted) && value != Setting::Volume(before.volume),
                    "This control already has the requested setting."
                );
                let edit = Edit {
                    key: t.key.clone(),
                    before,
                    value,
                    label: t.label(),
                };
                self.pending = Some(Change::Single(
                    Adjustment {
                        output: output.id.clone(),
                        key: t.key.clone(),
                        value,
                    },
                    before,
                ));
                self.ticket += 1;
                return Ok(json!({
                    "ticket": self.ticket, "title": "Change Windows playback?",
                    "summary": format!("{}\n{}", output.name, change_label(&edit)),
                    "louder": edit.can_get_louder()
                }));
            }
            "undo" => {
                let plan = self.undo.clone().context("No quick action to undo.")?;
                ensure!(
                    plan.output.id == output.id,
                    "Select the original output first."
                );
                plan
            }
            _ => {
                let preset = match action {
                    "quiet" => Preset::Quiet,
                    "limit" => {
                        let n = percent(request)?;
                        ensure!((1..=99).contains(&n), "Choose a cap from 1 to 99 percent.");
                        Preset::Limit(n)
                    }
                    "muteApps" => Preset::MuteApps,
                    "solo" => Preset::Solo(track()?),
                    "restore" => {
                        Preset::Restore(self.saved.as_ref().context("Remember levels first.")?)
                    }
                    _ => bail!("Unknown mixer action."),
                };
                Arc::new(audio(Plan::preview(view, preset))?)
            }
        };
        let changes = group.edits.iter().map(change_label).collect::<Vec<_>>();
        let mut summary = format!(
            "{}\n{} changes · {} unavailable",
            group.output.name,
            group.edits.len(),
            group.unavailable
        );
        if self.undo.is_some() && !group.undoing {
            summary.push_str("\n\nApplying this replaces the previous quick-action undo.");
        }
        self.ticket += 1;
        let response = json!({
            "ticket": self.ticket, "title": group.title, "summary": summary, "changes": changes,
            "louder": group.edits.iter().any(Edit::can_get_louder)
        });
        self.pending = Some(Change::Group(group));
        Ok(response)
    }

    fn apply(&mut self, request: &Value) -> Result<Value> {
        let pending = self.pending.take().context("Preview the change first.")?;
        ensure!(
            request["consent"] == true && request["ticket"] == self.ticket,
            "This change has not been confirmed. Review it again."
        );
        match pending {
            Change::Single(edit, before) => {
                let device = self.device()?;
                ensure!(
                    audio(device.read(&edit.key))? == before,
                    "The setting changed. Refresh before applying."
                );
                audio(mix::adjust(device, &edit))?;
                Ok(json!({"changed": 1, "skipped": 0}))
            }
            Change::Group(plan) => {
                let report = audio(mix::apply(self.device()?, &plan))?;
                if report.changed > 0 {
                    self.undo = report.undo;
                }
                Ok(
                    json!({"changed": report.changed, "skipped": report.skipped, "problem": report.first_problem}),
                )
            }
        }
    }

    pub fn handle(&mut self, request: &Value) -> Result<Value> {
        let op = request["op"].as_str().context("Missing mixer command.")?;
        match op {
            "connect" => {
                ensure!(request["consent"] == true, "Allow playback access first.");
                if self.device.is_none() {
                    let session = lock_session(&crate::data_dir()?.join("session.lock"))?;
                    self.device = Some(audio(Audio::new())?);
                    self.session = Some(session);
                }
                self.snapshot(None)
            }
            "disconnect" => {
                self.device = None;
                self.session = None;
                self.layout = View::default();
                self.saved = None;
                self.undo = None;
                self.pending = None;
                Ok(Value::Null)
            }
            "refresh" => self.snapshot(None),
            _ => {
                ensure!(
                    request["revision"] == self.revision,
                    "The mixer changed. Refresh and try again."
                );
                match op {
                    "select" => {
                        let view = self.device()?.sample(false, false);
                        let choice = view
                            .outputs
                            .get(index(request)?)
                            .filter(|o| o.available())
                            .context("Select a connected playback output.")?;
                        self.snapshot(Some(choice))
                    }
                    "watch" => self.watch(request),
                    "remember" => {
                        ensure!(
                            self.saved.is_none() || request["replace"] == true,
                            "Confirm replacing the remembered levels."
                        );
                        self.saved =
                            Some(audio(Saved::capture(&self.device()?.sample(true, false)))?);
                        self.snapshot(None)
                    }
                    "preview" => {
                        let view = self.device()?.sample(true, false);
                        self.preview(request, &view)
                    }
                    "cancel" => {
                        self.pending = None;
                        Ok(Value::Null)
                    }
                    "apply" => self.apply(request),
                    _ => bail!("Unknown mixer command."),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mix::Track;

    fn mixer() -> View {
        View {
            selected: Some(Output {
                id: "test".into(),
                name: "Test speakers".into(),
                state: Availability::Active,
                media: true,
                calls: false,
                console: false,
            }),
            tracks: vec![Track {
                key: Target::Master,
                name: "Master".into(),
                pid: None,
                channels: Some(2),
                playing: true,
                level: Ok(Level {
                    volume: 0.7,
                    muted: true,
                }),
                peak: None,
            }],
            ..View::default()
        }
    }

    #[test]
    fn no_device_without_explicit_consent() {
        let mut engine = Engine::default();
        for op in ["connect", "refresh", "watch", "apply"] {
            assert!(engine.handle(&json!({"op": op, "revision": 0})).is_err());
        }
        assert!(engine.device.is_none());
        assert!(engine.session.is_none());
        assert!(
            engine
                .watch(&json!({"peaks":true}))
                .unwrap_err()
                .to_string()
                .contains("Enable live")
        );
    }

    #[test]
    fn edited_output_is_shown_separately_from_the_windows_media_default() {
        let mut view = mixer();
        let media = view.active().unwrap().clone();
        let pinned = view.selected.as_mut().unwrap();
        pinned.media = false;
        pinned.id = "pinned".into();
        pinned.name = "Headphones".into();
        view.outputs = vec![media, pinned.clone()].into();
        let state = Engine::default().describe_view(&view);
        assert_eq!(state["editingOnly"], true);
        assert_eq!(state["mediaDefault"], "Test speakers");
        assert!(state["outputs"][1]["selected"].as_bool().unwrap());
    }

    #[test]
    fn meter_changes_reuse_controls_but_new_sessions_require_a_new_revision() {
        let mut before = mixer();
        before.tracks[0].key = Target::Session("first".into());
        let mut after = mixer();
        after.tracks[0].key = Target::Session("first".into());
        after.tracks[0].peak = Some(0.3);
        after.tracks[0].playing = false;
        after.tracks[0].level.as_mut().unwrap().volume = 0.25;
        assert!(same_layout(&before, &after));
        after.tracks[0].key = Target::Session("replacement".into());
        assert!(!same_layout(&before, &after));
        after.tracks[0].key = before.tracks[0].key.clone();
        after.selected.as_mut().unwrap().state = Availability::Unplugged;
        assert!(!same_layout(&before, &after));
    }

    #[test]
    fn review_reports_raising_volume_and_cannot_be_replayed_or_substituted() {
        let mut engine = Engine::default();
        let view = mixer();
        let first = engine
            .preview(&json!({"action":"level","percent":85,"index":0}), &view)
            .unwrap();
        assert_eq!(first["louder"], true);
        let second = engine.preview(&json!({"action":"quiet"}), &view).unwrap();
        assert_eq!(second["louder"], false);
        assert!(
            second["changes"][0]
                .as_str()
                .unwrap()
                .contains("70.0% → 20.0%")
        );
        assert!(
            engine
                .apply(&json!({"ticket":first["ticket"],"consent":true}))
                .is_err()
        );
        assert!(engine.pending.is_none());
        assert!(
            engine
                .apply(&json!({"ticket":second["ticket"],"consent":true}))
                .is_err()
        );
    }

    #[test]
    fn invalid_volume_clears_pending_plan() {
        let mut engine = Engine::default();
        let view = mixer();
        engine.preview(&json!({"action":"quiet"}), &view).unwrap();
        assert!(
            engine
                .preview(&json!({"action":"level","percent":101,"index":0}), &view)
                .is_err()
        );
        assert!(engine.pending.is_none());
    }
}
