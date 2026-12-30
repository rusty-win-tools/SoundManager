use super::*;

struct Fake {
    endpoint: Id,
    levels: BTreeMap<Target, Level>,
    writes: Vec<(Target, Setting)>,
    refused: Option<Target>,
    step: Option<f32>,
}

impl Fake {
    fn from(view: &View) -> Self {
        Self {
            endpoint: view.active().unwrap().id.clone(),
            levels: view
                .tracks
                .iter()
                .map(|t| (t.key.clone(), *t.level.as_ref().unwrap()))
                .collect(),
            writes: Vec::new(),
            refused: None,
            step: None,
        }
    }
}

impl Controls for Fake {
    fn endpoint(&self) -> Result<&Id, String> {
        Ok(&self.endpoint)
    }
    fn read(&self, key: &Target) -> Result<Level, String> {
        self.levels.get(key).copied().ok_or_else(|| "Ended".into())
    }
    fn set(&mut self, key: &Target, value: Setting) -> Result<(), String> {
        if self.refused.as_ref() == Some(key) {
            return Err("Rejected".into());
        }
        let mut after = self.read(key)?.with(value)?;
        if let Some(step) = self.step
            && matches!(value, Setting::Volume(_))
        {
            after.volume = (after.volume / step).round() * step;
        }
        self.levels.insert(key.clone(), after);
        self.writes.push((key.clone(), value));
        Ok(())
    }
}

fn output(id: &str, media: bool) -> Output {
    Output {
        id: id.into(),
        name: "Speakers".into(),
        state: Availability::Active,
        console: false,
        media,
        calls: false,
    }
}

fn app(id: &str) -> Target {
    Target::Session(id.into())
}

fn example() -> View {
    let strip = |key, volume, muted, playing| Track {
        key,
        name: "Example".into(),
        pid: Some(17),
        channels: None,
        playing,
        level: Ok(Level { volume, muted }),
        peak: None,
    };
    View {
        selected: Some(output("first", true)),
        tracks: vec![
            strip(Target::Master, 0.7, false, true),
            strip(app("a"), 0.9, false, true),
            strip(app("b"), 0.1, true, false),
            strip(app("c"), 0.5, false, false),
        ],
        ..View::default()
    }
}

#[test]
fn initial_default_is_pinned_through_default_changes_and_disconnects() {
    let outputs = [output("a", false), output("b", true)];
    let initial = select(&outputs, None).unwrap();
    assert_eq!(&*initial.id, "b");
    let new_default = [output("a", true), output("b", false)];
    let retained = select(&new_default, Some(&initial)).unwrap();
    assert_eq!(&*retained.id, "b");
    assert!(!retained.media);
    let gone = select(&new_default[..1], Some(&retained)).unwrap();
    assert_eq!(gone.state, Availability::Missing);
    assert_eq!(&*gone.id, "b");
    assert!(select(&outputs, Some(&gone)).unwrap().available());
    assert!(select(&[], None).is_none());
}

#[test]
fn direct_changes_preserve_mute_and_reject_invalid_or_stale_targets() {
    let mut controls = Fake::from(&example());
    let mut edit = Adjustment {
        output: "first".into(),
        key: app("b"),
        value: Setting::Volume(0.6),
    };
    adjust(&mut controls, &edit).unwrap();
    assert_eq!(
        controls.read(&app("b")).unwrap(),
        Level {
            volume: 0.6,
            muted: true
        }
    );
    edit.value = Setting::Mute(false);
    adjust(&mut controls, &edit).unwrap();
    assert_eq!(
        controls.read(&app("b")).unwrap(),
        Level {
            volume: 0.6,
            muted: false
        }
    );
    for bad in [f32::NAN, -0.01, 1.1, f32::INFINITY] {
        edit.value = Setting::Volume(bad);
        assert!(adjust(&mut controls, &edit).is_err());
    }
    edit.value = Setting::Mute(true);
    controls.levels.remove(&app("b"));
    assert!(adjust(&mut controls, &edit).is_err());
    edit.key = Target::Master;
    controls.endpoint = "other".into();
    assert!(adjust(&mut controls, &edit).is_err());
    assert_eq!(controls.writes.len(), 2);
}

#[test]
fn caps_never_raise_or_unmute_and_undo_uses_the_hardware_readback() {
    let view = example();
    let plan = Plan::preview(&view, Preset::Limit(32)).unwrap();
    let mut controls = Fake::from(&view);
    controls.step = Some(0.05);
    let original = controls.levels.clone();
    let report = apply(&mut controls, &plan).unwrap();
    assert_eq!(report.changed, 2);
    assert!(controls.read(&app("a")).unwrap().matches(Level {
        volume: 0.3,
        muted: false
    }));
    assert_eq!(controls.levels[&app("b")], original[&app("b")]);
    assert_eq!(controls.levels[&Target::Master], original[&Target::Master]);
    let undo = report.undo.unwrap();
    assert!(undo.edits.iter().all(Edit::can_get_louder));
    let undone = apply(&mut controls, &undo).unwrap();
    assert_eq!(undone.changed, 2);
    assert!(undone.undo.is_none());
    for (key, level) in original {
        assert!(controls.levels[&key].matches(level));
    }
}

#[test]
fn solo_does_not_mute_everyone_if_the_kept_session_ended() {
    let view = example();
    let plan = Plan::preview(&view, Preset::Solo(&view.tracks[1])).unwrap();
    let mut controls = Fake::from(&view);
    let original = controls.levels.remove(&app("a")).unwrap();
    controls.levels.insert(app("new"), original);
    assert!(apply(&mut controls, &plan).is_err());
    assert!(controls.writes.is_empty());
    controls.levels.insert(app("a"), original);
    apply(&mut controls, &plan).unwrap();
    assert_eq!(controls.writes, [(app("c"), Setting::Mute(true))]);
}

#[test]
fn failed_controls_are_reported_and_never_added_to_undo() {
    let view = example();
    let plan = Plan::preview(&view, Preset::MuteApps).unwrap();
    let mut controls = Fake::from(&view);
    controls.refused = Some(app("c"));
    let outcome = apply(&mut controls, &plan).unwrap();
    assert_eq!((outcome.changed, outcome.skipped), (1, 1));
    assert!(outcome.first_problem.unwrap().contains("Rejected"));
    let undo = outcome.undo.unwrap();
    controls.refused = None;
    controls.levels.get_mut(&app("a")).unwrap().volume = 1.;
    let report = apply(&mut controls, &undo).unwrap();
    assert_eq!((report.changed, report.skipped), (0, 1));
    assert!(controls.levels[&app("a")].muted);
    assert_eq!(controls.writes, [(app("a"), Setting::Mute(true))]);
}

#[test]
fn quiet_preview_respects_external_changes_and_output_identity() {
    let mut view = example();
    let plan = Plan::preview(&view, Preset::Quiet).unwrap();
    let mut controls = Fake::from(&view);
    controls.endpoint = "other".into();
    assert!(apply(&mut controls, &plan).is_err());
    controls.endpoint = "first".into();
    controls.levels.get_mut(&Target::Master).unwrap().volume = 0.05;
    let outcome = apply(&mut controls, &plan).unwrap();
    assert_eq!(outcome.skipped, 1);
    assert!(outcome.undo.is_none());
    assert!(controls.writes.is_empty());
    view.tracks[0].level = Ok(controls.levels[&Target::Master]);
    assert!(Plan::preview(&view, Preset::Quiet).is_err());
}

#[test]
fn remembered_levels_ignore_new_instances_with_the_same_pid_and_do_not_unmute() {
    let mut view = example();
    let saved = Saved::capture(&view).unwrap();
    view.tracks[1].key = app("restarted");
    view.tracks[1].level = Level::new(0.05, false).map_err(Arc::from);
    view.tracks[3].level = Level::new(0.2, true).map_err(Arc::from);
    let plan = Plan::preview(&view, Preset::Restore(&saved)).unwrap();
    assert_eq!(plan.unavailable, 1);
    let mut controls = Fake::from(&view);
    apply(&mut controls, &plan).unwrap();
    assert_eq!(controls.writes, [(app("c"), Setting::Volume(0.5))]);
    assert!(controls.levels[&app("c")].muted);
    view.selected = Some(output("other", false));
    assert!(Plan::preview(&view, Preset::Restore(&saved)).is_err());
}
