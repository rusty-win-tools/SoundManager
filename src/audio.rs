use crate::mix::{self, Availability, Controls, Id, Level, Output, Setting, Target, Track, View};
use std::{
    collections::{BTreeMap, BTreeSet},
    ptr::null,
    sync::Arc,
};
use windows::{
    Win32::{
        Devices::FunctionDiscovery::{
            PKEY_Device_DeviceDesc, PKEY_Device_FriendlyName, PKEY_DeviceInterface_FriendlyName,
        },
        Foundation::S_OK,
        Media::Audio::{
            AudioSessionStateActive, AudioSessionStateExpired, DEVICE_STATE, DEVICE_STATE_ACTIVE,
            DEVICE_STATE_DISABLED, DEVICE_STATE_UNPLUGGED, DEVICE_STATEMASK_ALL, ERole,
            Endpoints::{IAudioEndpointVolume, IAudioMeterInformation},
            IAudioSessionControl, IAudioSessionControl2, IAudioSessionManager2, IMMDevice,
            IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, eCommunications, eConsole,
            eMultimedia, eRender,
        },
        System::Com::{
            CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
            CoUninitialize, STGM_READ,
        },
    },
    core::{Error, Interface, PWSTR},
};

struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

fn error(e: Error) -> String {
    format!("{} ({:#010X})", e.message(), e.code().0)
}

// Core Audio returns these strings in task-allocator memory, including session IDs.
unsafe fn take_string(value: PWSTR) -> Result<String, String> {
    if value.is_null() {
        return Err("Empty audio identifier.".into());
    }
    let result = unsafe { value.to_string() };
    unsafe { CoTaskMemFree(Some(value.as_ptr().cast())) };
    result.map_err(|_| "Unreadable audio identifier.".to_string())
}

fn device_id(device: &IMMDevice) -> Result<Id, String> {
    let id = unsafe { take_string(device.GetId().map_err(error)?)? };
    if id.is_empty() {
        return Err("A playback device had no identifier.".into());
    }
    Ok(id.into())
}

fn clean(s: &str) -> String {
    s.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(180)
        .collect()
}

fn device_name(device: &IMMDevice) -> String {
    if let Ok(store) = unsafe { device.OpenPropertyStore(STGM_READ) } {
        for key in [
            PKEY_Device_FriendlyName,
            PKEY_DeviceInterface_FriendlyName,
            PKEY_Device_DeviceDesc,
        ] {
            if let Ok(value) = unsafe { store.GetValue(&key) } {
                let text = clean(&value.to_string());
                if !text.is_empty() {
                    return text;
                }
            }
        }
    }
    "Playback output".into()
}

fn role(enumerator: &IMMDeviceEnumerator, role: ERole) -> Option<Id> {
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, role) }.ok()?;
    device_id(&device).ok()
}

fn devices(warnings: &mut Vec<String>) -> Result<Vec<(Output, IMMDevice)>, String> {
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.map_err(error)?;
    let media = role(&enumerator, eMultimedia);
    let console = role(&enumerator, eConsole);
    let calls = role(&enumerator, eCommunications);
    let collection =
        unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE(DEVICE_STATEMASK_ALL)) }
            .map_err(error)?;
    let count = unsafe { collection.GetCount() }.map_err(error)?;
    let mut list = Vec::new();
    let mut names = BTreeMap::new();
    for i in 0..count {
        let Ok(device) = (unsafe { collection.Item(i) }) else {
            continue;
        };
        let Ok(id) = device_id(&device) else {
            continue;
        };
        let state = match unsafe { device.GetState() } {
            Ok(DEVICE_STATE_ACTIVE) => Availability::Active,
            Ok(DEVICE_STATE_DISABLED) => Availability::Disabled,
            Ok(DEVICE_STATE_UNPLUGGED) => Availability::Unplugged,
            _ => Availability::Missing,
        };
        let name: Arc<str> = device_name(&device).into();
        *names.entry(name.clone()).or_insert(0) += 1;
        let output = Output {
            state,
            name,
            media: media.as_ref() == Some(&id),
            console: console.as_ref() == Some(&id),
            calls: calls.as_ref() == Some(&id),
            id,
        };
        list.push((output, device));
    }
    if list.len() != count as usize {
        warnings.push("Some playback outputs could not be read. Try Refresh.".into());
    }
    for (out, _) in &mut list {
        if names[&out.name] > 1 {
            let suffix: String = out.id.chars().filter(char::is_ascii_hexdigit).collect();
            out.name = format!(
                "{} · {}",
                out.name,
                &suffix[suffix.len().saturating_sub(6)..]
            )
            .into();
        }
    }
    list.sort_by_cached_key(|(d, _)| (!d.available(), !d.media, d.name.to_lowercase()));
    Ok(list)
}

enum Fader {
    Master(IAudioEndpointVolume),
    App(IAudioSessionControl2, ISimpleAudioVolume),
}

impl Fader {
    fn read(&self) -> Result<(bool, Level), String> {
        let (playing, volume, muted) = unsafe {
            match self {
                Self::Master(device) => (
                    true,
                    device.GetMasterVolumeLevelScalar().map_err(error)?,
                    device.GetMute().map_err(error)?.as_bool(),
                ),
                Self::App(control, volume) => {
                    let state = control.GetState().map_err(error)?;
                    if state == AudioSessionStateExpired {
                        return Err("Session ended. Refresh the mixer.".into());
                    }
                    (
                        state == AudioSessionStateActive,
                        volume.GetMasterVolume().map_err(error)?,
                        volume.GetMute().map_err(error)?.as_bool(),
                    )
                }
            }
        };
        Ok((playing, Level::new(volume, muted)?))
    }

    fn set(&self, value: Setting) -> Result<(), String> {
        unsafe {
            match (self, value) {
                (Self::Master(v), Setting::Volume(n)) => v.SetMasterVolumeLevelScalar(n, null()),
                (Self::Master(v), Setting::Mute(mute)) => v.SetMute(mute, null()),
                (Self::App(_, v), Setting::Volume(n)) => v.SetMasterVolume(n, null()),
                (Self::App(_, v), Setting::Mute(mute)) => v.SetMute(mute, null()),
            }
        }
        .map_err(error)
    }
}

struct Channel {
    track: Track,
    fader: Fader,
    meter: Option<IAudioMeterInformation>,
}

impl Channel {
    fn master(device: &IMMDevice) -> Result<Self, String> {
        let volume: IAudioEndpointVolume =
            unsafe { device.Activate(CLSCTX_ALL, None) }.map_err(error)?;
        let channels = unsafe { volume.GetChannelCount() }.ok();
        Ok(Self {
            track: Track {
                key: Target::Master,
                name: "Master".into(),
                pid: None,
                channels,
                playing: true,
                level: Err("Reading master level…".into()),
                peak: None,
            },
            fader: Fader::Master(volume),
            meter: unsafe { device.Activate(CLSCTX_ALL, None) }.ok(),
        })
    }

    fn session(session: IAudioSessionControl) -> Result<Option<Self>, String> {
        let info: IAudioSessionControl2 = session.cast().map_err(error)?;
        if unsafe { info.GetState() }.map_err(error)? == AudioSessionStateExpired {
            return Ok(None);
        }
        let id = unsafe { take_string(info.GetSessionInstanceIdentifier().map_err(error)?)? };
        if id.is_empty() {
            return Err("Missing session instance ID.".into());
        }
        let system = unsafe { info.IsSystemSoundsSession() } == S_OK;
        let pid = unsafe { info.GetProcessId() }
            .ok()
            .filter(|&p| p != 0 && !system);
        let name = if system {
            "System sounds".into()
        } else {
            pid.and_then(pulse_ui::native::executable)
                .and_then(|path| Some(clean(&path.file_stem()?.to_string_lossy())))
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    let name = unsafe { take_string(info.GetDisplayName().ok()?).ok()? };
                    let name = clean(&name);
                    (!name.is_empty() && !name.starts_with('@') && !name.contains(['\\', '/']))
                        .then_some(name)
                })
                .unwrap_or_else(|| "Audio session".into())
        };
        let volume = session.cast().map_err(error)?;
        Ok(Some(Self {
            track: Track {
                key: Target::Session(id.into()),
                name: name.into(),
                pid,
                channels: None,
                playing: false,
                level: Err("Reading app level…".into()),
                peak: None,
            },
            fader: Fader::App(info, volume),
            meter: session.cast().ok(),
        }))
    }

    fn sample(&mut self, read_levels: bool, peaks: bool) -> Track {
        if read_levels {
            match self.fader.read() {
                Ok((playing, level)) => {
                    self.track.playing = playing;
                    self.track.level = Ok(level);
                }
                Err(e) => {
                    self.track.playing = false;
                    self.track.level = Err(e.into());
                }
            }
        }
        self.track.peak = if peaks {
            self.meter.as_ref().and_then(|meter| {
                if !self.track.playing {
                    return Some(0.);
                }
                unsafe { meter.GetPeakValue() }
                    .ok()
                    .filter(|n| (0.0..=1.0).contains(n))
            })
        } else {
            None
        };
        self.track.clone()
    }
}

fn sessions(device: &IMMDevice, warnings: &mut Vec<String>) -> Result<Vec<Channel>, String> {
    let manager: IAudioSessionManager2 =
        unsafe { device.Activate(CLSCTX_ALL, None) }.map_err(error)?;
    let list = unsafe { manager.GetSessionEnumerator() }.map_err(error)?;
    let count = unsafe { list.GetCount() }.map_err(error)?;
    let mut channels = Vec::new();
    let mut seen = BTreeSet::new();
    let mut skipped = 0;
    for i in 0..count {
        match unsafe { list.GetSession(i) }
            .map_err(error)
            .and_then(Channel::session)
        {
            Ok(Some(c)) if seen.insert(c.track.key.clone()) => channels.push(c),
            Ok(None) => {}
            _ => skipped += 1,
        }
    }
    if skipped > 0 {
        warnings.push(format!(
            "{skipped} session(s) unavailable. Try Refresh after playback starts."
        ));
    }
    channels.sort_by_cached_key(|c| {
        (
            c.track.name.to_lowercase(),
            c.track.pid,
            c.track.key.clone(),
        )
    });
    let mut numbers = BTreeMap::new();
    for channel in &mut channels {
        let t = &mut channel.track;
        let n = numbers.entry((t.name.clone(), t.pid)).or_insert(0);
        *n += 1;
        if *n > 1 {
            t.name = format!("{}  ·  {}", t.name, n).into();
        }
    }
    Ok(channels)
}

pub struct Audio {
    outputs: Arc<[Output]>,
    selected: Option<Output>,
    warnings: Arc<[String]>,
    channels: Vec<Channel>,
    device: Option<IMMDevice>,
    // COM interfaces are created, used and released on the same MTA worker.
    _apartment: Apartment,
}

impl Audio {
    pub fn new() -> Result<Self, String> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .map_err(error)?;
        Ok(Self {
            outputs: Arc::default(),
            selected: None,
            warnings: Arc::default(),
            channels: Vec::new(),
            device: None,
            _apartment: Apartment,
        })
    }

    pub fn refresh(&mut self, choice: Option<&Output>) {
        self.channels.clear();
        self.device = None;
        let mut warnings = Vec::new();
        let devices = devices(&mut warnings).unwrap_or_else(|e| {
            warnings.push(format!(
                "Can't list outputs. Check Windows Audio and refresh. {e}"
            ));
            Vec::new()
        });
        self.outputs = devices.iter().map(|(out, _)| out.clone()).collect();
        self.selected = mix::select(&self.outputs, choice.or(self.selected.as_ref()));
        if let Some(selected) = self.selected.as_ref().filter(|o| o.available())
            && let Some((_, device)) = devices.into_iter().find(|(d, _)| d.id == selected.id)
        {
            match Channel::master(&device) {
                Ok(channel) => self.channels.push(channel),
                Err(e) => warnings.push(format!("Master volume unavailable. {e}")),
            }
            match sessions(&device, &mut warnings) {
                Ok(channels) => self.channels.extend(channels),
                Err(e) => warnings.push(format!(
                    "Can't list app sessions. Refresh after starting playback. {e}"
                )),
            }
            self.device = Some(device);
        }
        self.warnings = warnings.into();
    }

    pub fn sample(&mut self, read_levels: bool, peaks: bool) -> View {
        View {
            outputs: self.outputs.clone(),
            selected: self.selected.clone(),
            tracks: self
                .channels
                .iter_mut()
                .map(|c| c.sample(read_levels, peaks))
                .collect(),
            warnings: self.warnings.clone(),
        }
    }

    fn channel(&self, key: &Target) -> Result<&Channel, String> {
        self.channels
            .iter()
            .find(|c| &c.track.key == key)
            .ok_or_else(|| "Control is no longer available. Refresh the mixer.".into())
    }
}

impl Controls for Audio {
    fn endpoint(&self) -> Result<&Id, String> {
        let unavailable = "Output disconnected. Choose a connected output.";
        let device = self.device.as_ref().ok_or(unavailable)?;
        if unsafe { device.GetState() }.map_err(error)? != DEVICE_STATE_ACTIVE {
            return Err(unavailable.into());
        }
        self.selected
            .as_ref()
            .map(|d| &d.id)
            .ok_or_else(|| unavailable.into())
    }

    fn read(&self, key: &Target) -> Result<Level, String> {
        self.channel(key)?.fader.read().map(|(_, level)| level)
    }

    fn set(&mut self, key: &Target, value: Setting) -> Result<(), String> {
        self.channel(key)?.fader.set(value)
    }
}
