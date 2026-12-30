use std::{collections::BTreeMap, sync::Arc};

pub type Id = Arc<str>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability {
    Active,
    Disabled,
    Unplugged,
    Missing,
}

#[derive(Clone)]
pub struct Output {
    pub id: Id,
    pub name: Arc<str>,
    pub state: Availability,
    pub media: bool,
    pub console: bool,
    pub calls: bool,
}

impl Output {
    pub fn available(&self) -> bool {
        self.state == Availability::Active
    }
}

pub fn select(outputs: &[Output], pinned: Option<&Output>) -> Option<Output> {
    if let Some(wanted) = pinned {
        // Losing the selected device must not silently move the controls to another one.
        return Some(
            outputs
                .iter()
                .find(|out| out.id == wanted.id)
                .cloned()
                .unwrap_or_else(|| Output {
                    state: Availability::Missing,
                    media: false,
                    console: false,
                    calls: false,
                    ..wanted.clone()
                }),
        );
    }
    outputs
        .iter()
        .filter(|out| out.available())
        .min_by_key(|out| (!out.media, !out.console))
        .cloned()
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Target {
    Master,
    Session(Id),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Level {
    pub volume: f32,
    pub muted: bool,
}

impl Level {
    pub fn new(volume: f32, muted: bool) -> Result<Self, String> {
        if !(0.0..=1.0).contains(&volume) {
            return Err("Windows returned an invalid volume.".into());
        }
        Ok(Self { volume, muted })
    }

    fn matches(self, other: Self) -> bool {
        self.muted == other.muted && (self.volume - other.volume).abs() < 0.0001
    }

    fn with(self, setting: Setting) -> Result<Self, String> {
        match setting {
            Setting::Volume(v) => Self::new(v, self.muted),
            Setting::Mute(muted) => Ok(Self { muted, ..self }),
        }
    }
}

#[derive(Clone)]
pub struct Track {
    pub key: Target,
    pub name: Arc<str>,
    pub pid: Option<u32>,
    pub channels: Option<u32>,
    pub playing: bool,
    pub level: Result<Level, Arc<str>>,
    pub peak: Option<f32>,
}

impl Track {
    pub fn label(&self) -> String {
        match self.pid {
            Some(pid) => format!("{}  ·  PID {pid}", self.name),
            None => self.name.to_string(),
        }
    }
}

#[derive(Default)]
pub struct View {
    pub outputs: Arc<[Output]>,
    pub selected: Option<Output>,
    pub tracks: Vec<Track>,
    pub warnings: Arc<[String]>,
}

impl View {
    pub fn active(&self) -> Option<&Output> {
        self.selected.as_ref().filter(|o| o.available())
    }

    pub fn master(&self) -> Option<&Track> {
        self.tracks.iter().find(|t| t.key == Target::Master)
    }

    pub fn apps(&self) -> impl Iterator<Item = &Track> {
        self.tracks.iter().filter(|t| t.key != Target::Master)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Setting {
    Volume(f32),
    Mute(bool),
}

#[derive(Clone)]
pub struct Adjustment {
    pub output: Id,
    pub key: Target,
    pub value: Setting,
}

pub trait Controls {
    fn endpoint(&self) -> Result<&Id, String>;
    fn read(&self, key: &Target) -> Result<Level, String>;
    fn set(&mut self, key: &Target, value: Setting) -> Result<(), String>;
}

fn verify(controls: &impl Controls, output: &Id) -> Result<(), String> {
    if controls.endpoint()? != output {
        return Err("The output changed. Review the current mixer and try again.".into());
    }
    Ok(())
}

pub fn adjust(controls: &mut impl Controls, action: &Adjustment) -> Result<(), String> {
    verify(controls, &action.output)?;
    let current = controls.read(&action.key)?;
    if current != current.with(action.value)? {
        controls.set(&action.key, action.value)?;
    }
    Ok(())
}

pub struct Saved {
    pub output: Output,
    pub levels: BTreeMap<Target, f32>,
}

impl Saved {
    pub fn capture(view: &View) -> Result<Self, String> {
        let output = view.active().ok_or("Select a connected output first.")?;
        let levels: BTreeMap<_, _> = view
            .tracks
            .iter()
            .filter_map(|t| Some((t.key.clone(), t.level.as_ref().ok()?.volume)))
            .collect();
        if levels.is_empty() {
            return Err("No readable levels to remember. Refresh the mixer.".into());
        }
        Ok(Self {
            output: output.clone(),
            levels,
        })
    }
}

#[derive(Clone, Copy)]
pub enum Preset<'a> {
    Quiet,
    MuteApps,
    Limit(u8),
    Solo(&'a Track),
    Restore(&'a Saved),
}

pub struct Edit {
    pub key: Target,
    pub label: String,
    pub before: Level,
    pub value: Setting,
}

impl Edit {
    pub fn can_get_louder(&self) -> bool {
        match self.value {
            Setting::Volume(v) => v > self.before.volume,
            Setting::Mute(mute) => !mute,
        }
    }
}

pub struct Plan {
    pub output: Output,
    pub title: String,
    pub edits: Vec<Edit>,
    pub unavailable: usize,
    pub undoing: bool,
    keep: Option<Target>,
}

impl Plan {
    pub fn preview(view: &View, preset: Preset<'_>) -> Result<Self, String> {
        let output = view.active().ok_or("Select a connected output first.")?;
        let mut keep = None;
        let mut unavailable = 0;
        let title = match preset {
            Preset::Quiet => "Cap master at 20%".to_string(),
            Preset::MuteApps => "Mute app sessions".to_string(),
            Preset::Limit(n) => format!("Cap app sessions at {n}%"),
            Preset::Solo(t) => {
                if t.key == Target::Master || t.level.is_err() {
                    return Err("Select an available app session.".into());
                }
                keep = Some(t.key.clone());
                format!("Mute all except {}", t.label())
            }
            Preset::Restore(saved) => {
                if saved.output.id != output.id {
                    return Err("Select the original output to restore these levels.".into());
                }
                unavailable = saved
                    .levels
                    .keys()
                    .filter(|key| !view.tracks.iter().any(|t| &t.key == *key))
                    .count();
                "Restore remembered levels".to_string()
            }
        };
        let mut edits = Vec::new();
        for track in &view.tracks {
            let master = track.key == Target::Master;
            let value = match preset {
                Preset::Quiet if master => Setting::Volume(0.2),
                Preset::MuteApps if !master => Setting::Mute(true),
                Preset::Limit(n) if !master => Setting::Volume(f32::from(n) / 100.),
                Preset::Solo(s) if !master && s.key != track.key => Setting::Mute(true),
                Preset::Restore(saved) => match saved.levels.get(&track.key) {
                    Some(&v) => Setting::Volume(v),
                    None => continue,
                },
                _ => continue,
            };
            let Ok(before) = track.level else {
                unavailable += 1;
                continue;
            };
            if let Setting::Volume(v) = value
                && !matches!(preset, Preset::Restore(_))
                && v >= before.volume
            {
                continue;
            }
            if !before.matches(before.with(value)?) {
                edits.push(Edit {
                    key: track.key.clone(),
                    label: track.label(),
                    before,
                    value,
                });
            }
        }
        if edits.is_empty() {
            return Err(if unavailable != 0 {
                format!("No matching levels to change. {unavailable} unavailable; try Refresh.")
            } else {
                "Nothing to change on this output.".into()
            });
        }
        Ok(Self {
            output: output.clone(),
            title,
            edits,
            unavailable,
            undoing: false,
            keep,
        })
    }
}

pub struct Report {
    pub changed: usize,
    pub skipped: usize,
    pub first_problem: Option<String>,
    pub undo: Option<Arc<Plan>>,
}

fn apply_edit(controls: &mut impl Controls, edit: &Edit) -> Result<Edit, String> {
    let current = controls.read(&edit.key)?;
    if !edit.before.matches(current) {
        return Err("changed since preview".into());
    }
    let expected = current.with(edit.value)?;
    controls.set(&edit.key, edit.value)?;
    // Drivers can round a volume to the nearest hardware step. Never include unrelated
    // mute or level changes in the inverse operation.
    let (before, value) = match edit.value {
        Setting::Volume(_) => {
            let volume = controls
                .read(&edit.key)
                .map_or(expected.volume, |v| v.volume);
            (
                Level { volume, ..expected },
                Setting::Volume(current.volume),
            )
        }
        Setting::Mute(_) => (expected, Setting::Mute(current.muted)),
    };
    Ok(Edit {
        key: edit.key.clone(),
        label: edit.label.clone(),
        before,
        value,
    })
}

pub fn apply(controls: &mut impl Controls, plan: &Plan) -> Result<Report, String> {
    verify(controls, &plan.output.id)?;
    if let Some(keep) = &plan.keep {
        controls
            .read(keep)
            .map_err(|_| "The chosen session is no longer available. Nothing was muted.")?;
    }
    let mut reverse = Vec::new();
    let mut first_problem = None;
    for edit in &plan.edits {
        match apply_edit(controls, edit) {
            Ok(inverse) => reverse.push(inverse),
            Err(e) => {
                first_problem.get_or_insert_with(|| format!("{}: {e}", edit.label));
            }
        }
    }
    let changed = reverse.len();
    let undo = (changed > 0 && !plan.undoing).then(|| {
        Arc::new(Plan {
            output: plan.output.clone(),
            title: format!("Undo: {}", plan.title),
            edits: reverse,
            unavailable: 0,
            undoing: true,
            keep: None,
        })
    });
    Ok(Report {
        changed,
        skipped: plan.edits.len() - changed,
        first_problem,
        undo,
    })
}

#[cfg(test)]
mod tests;
