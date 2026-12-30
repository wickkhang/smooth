//! Volume, outputs, per-app volume, and the live levels behind the music animation.
#![allow(non_snake_case)] // for `IPolicyConfig`, whose names are not ours
use crate::util::{process_path, take};
use crate::Post;
use smooth_core::hush::{out, Hush};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{channel, sync_channel, RecvTimeoutError, Sender, SyncSender};
use std::time::Duration;
use windows::core::*;
use windows::Win32::Devices::Properties::DEVPKEY_Device_FriendlyName;
use windows::Win32::Foundation::{E_ACCESSDENIED, PROPERTYKEY};
use windows::Win32::Media::Audio::Endpoints::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub headphones: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    /// Program path, or empty for system sounds.
    pub exe: String,
    pub volume: f32,
    pub muted: bool,
    pub playing: bool,
}
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Sound {
    pub volume: f32,
    pub muted: bool,
    /// Whether all microphones are muted; `None` when there is none, or nobody has asked yet.
    pub quiet: Option<bool>,
    /// Id of the output in use; empty when there is none.
    pub device: String,
    pub devices: Vec<Device>,
    pub sessions: Vec<Session>,
    /// The program that `SessionStep` was just for, and how loud it is now.
    pub stepped: Option<(String, f32)>,
}
#[derive(Clone, Debug)]
pub enum Cmd {
    Refresh,
    Volume(f32),
    /// Change by hundredths.
    Step(i32),
    /// Let hear how loud it is now.
    Chime,
    ToggleMute,
    Device(String),
    Session(String, f32),
    /// Change the volume of one app by hundredths.
    SessionStep(String, i32),
    SessionMute(String, bool),
    /// Keep the per-app list fresh; only while someone is looking at it.
    Watch(bool),
    /// The same for the microphones.
    WatchMicrophones(bool),
    /// Mute every microphone, or let them hear again.
    MuteMicrophones(bool),
}

#[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
unsafe trait IPolicyConfig: IUnknown {
    fn a(&self) -> HRESULT;
    fn b(&self) -> HRESULT;
    fn c(&self) -> HRESULT;
    fn d(&self) -> HRESULT;
    fn e(&self) -> HRESULT;
    fn f(&self) -> HRESULT;
    fn g(&self) -> HRESULT;
    fn h(&self) -> HRESULT;
    fn i(&self) -> HRESULT;
    fn j(&self) -> HRESULT;
    fn SetDefaultEndpoint(&self, id: PCWSTR, role: ERole) -> HRESULT;
}
const POLICY: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

#[implement(IAudioEndpointVolumeCallback, IMMNotificationClient, IAudioSessionNotification, IAudioSessionEvents)]
struct Listener(Box<dyn Fn()>);
impl IAudioEndpointVolumeCallback_Impl for Listener_Impl {
    fn OnNotify(&self, _: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> Result<()> {
        self.0();
        Ok(())
    }
}
impl IMMNotificationClient_Impl for Listener_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> Result<()> {
        self.0();
        Ok(())
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> Result<()> {
        self.0();
        Ok(())
    }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnDefaultDeviceChanged(&self, _: EDataFlow, _: ERole, _: &PCWSTR) -> Result<()> {
        self.0();
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}
impl IAudioSessionNotification_Impl for Listener_Impl {
    fn OnSessionCreated(&self, _: Ref<IAudioSessionControl>) -> Result<()> {
        self.0();
        Ok(())
    }
}
impl IAudioSessionEvents_Impl for Listener_Impl {
    fn OnStateChanged(&self, _: AudioSessionState) -> Result<()> {
        self.0();
        Ok(())
    }
    fn OnSessionDisconnected(&self, _: AudioSessionDisconnectReason) -> Result<()> {
        self.0();
        Ok(())
    }
    fn OnDisplayNameChanged(&self, _: &PCWSTR, _: *const GUID) -> Result<()> {
        Ok(())
    }
    fn OnIconPathChanged(&self, _: &PCWSTR, _: *const GUID) -> Result<()> {
        Ok(())
    }
    fn OnSimpleVolumeChanged(&self, _: f32, _: BOOL, _: *const GUID) -> Result<()> {
        Ok(())
    }
    fn OnChannelVolumeChanged(&self, _: u32, _: *const f32, _: u32, _: *const GUID) -> Result<()> {
        Ok(())
    }
    fn OnGroupingParamChanged(&self, _: *const GUID, _: *const GUID) -> Result<()> {
        Ok(())
    }
}

fn enumerator() -> Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}
fn devices(e: &IMMDeviceEnumerator) -> Result<Vec<Device>> {
    unsafe {
        let c = e.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        let mut out = vec![];
        for i in 0..c.GetCount()? {
            let d = c.Item(i)?;
            let p = d.OpenPropertyStore(STGM_READ)?;
            let key = PROPERTYKEY { fmtid: DEVPKEY_Device_FriendlyName.fmtid, pid: DEVPKEY_Device_FriendlyName.pid };
            let form = p.GetValue(&PKEY_AudioEndpoint_FormFactor).ok().and_then(|v| u32::try_from(&v).ok()).unwrap_or(1);
            out.push(Device { id: take(d.GetId()?), name: p.GetValue(&key)?.to_string(), headphones: matches!(form as i32, 3 | 5) });
        }
        Ok(out)
    }
}

/// The microphones that are there. This does not listen to any of them.
fn microphones(e: &IMMDeviceEnumerator) -> Result<Vec<(String, IMMDevice)>> {
    unsafe {
        let c = e.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
        (0..c.GetCount()?).map(|i| c.Item(i).and_then(|d| Ok((take(d.GetId()?), d)))).collect()
    }
}

type Control = (IAudioSessionControl2, ISimpleAudioVolume, String);
fn controls(d: &IMMDevice) -> Result<Vec<Control>> {
    controls_of(&unsafe { d.Activate(CLSCTX_ALL, None)? })
}
fn controls_of(m: &IAudioSessionManager2) -> Result<Vec<Control>> {
    unsafe {
        let l = m.GetSessionEnumerator()?;
        let mut out = vec![];
        for i in 0..l.GetCount()? {
            let c: IAudioSessionControl2 = l.GetSession(i)?.cast()?;
            if c.GetState()? == AudioSessionStateExpired {
                continue;
            }
            let exe = if c.IsSystemSoundsSession().0 == 0 { String::new() } else { c.GetProcessId().ok().and_then(process_path).unwrap_or_default() };
            if exe.is_empty() && c.IsSystemSoundsSession().0 != 0 {
                continue;
            }
            let v = c.cast()?;
            out.push((c, v, exe));
        }
        Ok(out)
    }
}
fn sessions(d: &IMMDevice) -> Vec<Session> {
    let mut out: Vec<Session> = vec![];
    for (c, v, exe) in controls(d).unwrap_or_default() {
        unsafe {
            let s = Session { exe, volume: v.GetMasterVolume().unwrap_or(1.0), muted: v.GetMute().is_ok_and(|m| m.as_bool()), playing: c.GetState().is_ok_and(|s| s == AudioSessionStateActive) };
            match out.iter_mut().find(|o| o.exe == s.exe) {
                Some(o) => o.playing |= s.playing,
                None => out.push(s),
            }
        }
    }
    out.sort_by_key(|s| (s.exe.is_empty(), !s.playing, s.exe.to_lowercase()));
    out
}

/// Tracks which programs use a microphone.
pub struct Ears {
    e: IMMDeviceEnumerator,
    listener: ComObject<Listener>,
    /// Our event subscriptions. Must be kept alive, and renewed on each call to `recording`.
    held: Vec<(IAudioSessionManager2, Vec<Control>)>,
    /// Microphones Windows or a security program keeps from us. Some ask the user every time, so they are left alone
    /// until they are plugged in anew.
    refused: Vec<String>,
}
impl Ears {
    /// `changed` is called on other threads and must return at once. After it, ask `recording` again.
    pub fn new(changed: impl Fn() + 'static) -> Result<Ears> {
        let ears = Ears { e: enumerator()?, listener: ComObject::new(Listener(Box::new(changed))), held: vec![], refused: vec![] };
        unsafe { ears.e.RegisterEndpointNotificationCallback(&ears.listener.to_interface::<IMMNotificationClient>())? };
        Ok(ears)
    }
    /// Register before reading so we don't miss any events.
    pub fn recording(&mut self) -> Vec<String> {
        let (on_new, on_state): (IAudioSessionNotification, IAudioSessionEvents) = (self.listener.to_interface(), self.listener.to_interface());
        let mut out = vec![];
        unsafe {
            for (m, list) in self.held.drain(..) {
                let _ = m.UnregisterSessionNotification(&on_new);
                list.iter().for_each(|c| drop(c.0.UnregisterAudioSessionNotification(&on_state)));
            }
            let Ok(all) = self.e.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) else { return out };
            let all: Vec<_> = (0..all.GetCount().unwrap_or(0)).filter_map(|i| all.Item(i).ok()).filter_map(|d| Some((d.GetId().map(take).ok()?, d))).collect();
            self.refused.retain(|r| all.iter().any(|d| d.0 == *r));
            for (id, d) in all {
                if self.refused.contains(&id) {
                    continue;
                }
                let m = match d.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) {
                    Ok(m) => m,
                    Err(e) => {
                        if e.code() == E_ACCESSDENIED {
                            self.refused.push(id);
                        }
                        continue;
                    }
                };
                let _ = m.RegisterSessionNotification(&on_new);
                // Windows only reports new sessions after the existing ones have been counted, which this does.
                let list = controls_of(&m).unwrap_or_default();
                for (c, _, exe) in &list {
                    let _ = c.RegisterAudioSessionNotification(&on_state);
                    if !exe.is_empty() && c.GetState().is_ok_and(|s| s == AudioSessionStateActive) {
                        out.push(exe.clone());
                    }
                }
                self.held.push((m, list));
            }
        }
        out.sort();
        out.dedup();
        out
    }
}

/// The sound Windows plays for a new volume. Whoever has chosen none there hears none.
fn chime() {
    let _ = unsafe { PlaySoundW(w!("SystemDefault"), None, SND_ALIAS | SND_ASYNC | SND_NODEFAULT | SND_SYSTEM) };
}
/// Ring like the alarm clock of Windows, for a few seconds or until told to stop.
pub fn ring(on: bool) {
    let file = HSTRING::from(crate::util::system("..\\Media\\Alarm01.wav"));
    let _ = unsafe {
        if on {
            PlaySoundW(&file, None, SND_FILENAME | SND_ASYNC)
        } else {
            PlaySoundW(None, None, SND_PURGE)
        }
    };
}

/// Runs until the sender is dropped.
pub fn start(post: Post<Sound>) -> Sender<Cmd> {
    let (tx, rx) = channel();
    let own = tx.clone();
    crate::util::thread("sound", move || unsafe {
        let Ok(e) = enumerator() else { return };
        let refresh = || {
            let own = own.clone();
            Listener(Box::new(move || drop(own.send(Cmd::Refresh))))
        };
        let on_volume: IAudioEndpointVolumeCallback = refresh().into();
        let on_device: IMMNotificationClient = refresh().into();
        let _ = e.RegisterEndpointNotificationCallback(&on_device);
        let mut open: Option<(IMMDevice, IAudioEndpointVolume, String)> = None;
        let mut last = Sound::default();
        let mut watch = false;
        let mut listen = false;
        let mut inputs: Vec<(String, IAudioEndpointVolume)> = vec![];
        let mut hush = Hush::default();
        let mut next = Cmd::Refresh;
        // Taken from the queue, but not yet its turn.
        let mut kept = None;
        loop {
            let current = e.GetDefaultAudioEndpoint(eRender, eMultimedia).ok();
            let id = current.as_ref().and_then(|d| d.GetId().ok()).map(take).unwrap_or_default();
            if open.as_ref().map_or("", |o| o.2.as_str()) != id {
                if let Some(o) = open.take() {
                    let _ = o.1.UnregisterControlChangeNotify(&on_volume);
                }
                if let Some(d) = current {
                    if let Ok(v) = d.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) {
                        let _ = v.RegisterControlChangeNotify(&on_volume);
                        open = Some((d, v, id.clone()));
                    }
                }
            }
            let mut stepped = None;
            if let Some((d, v, _)) = &open {
                match &next {
                    Cmd::Volume(x) => {
                        let _ = v.SetMasterVolumeLevelScalar(x.clamp(0.0, 1.0), std::ptr::null());
                        let _ = v.SetMute(*x <= 0.001, std::ptr::null());
                    }
                    Cmd::Step(n) => {
                        let now = v.GetMasterVolumeLevelScalar().unwrap_or(0.0);
                        let x = ((now * 100.0).round() + *n as f32) / 100.0;
                        let _ = v.SetMasterVolumeLevelScalar(x.clamp(0.0, 1.0), std::ptr::null());
                        let _ = v.SetMute(x <= 0.001, std::ptr::null());
                    }
                    Cmd::Chime => {
                        if v.GetMute().is_ok_and(|m| !m.as_bool()) {
                            chime();
                        }
                    }
                    Cmd::ToggleMute => {
                        let m = v.GetMute().is_ok_and(|m| m.as_bool());
                        let _ = v.SetMute(!m, std::ptr::null());
                    }
                    Cmd::Session(exe, x) => {
                        for (_, s, _) in controls(d).unwrap_or_default().iter().filter(|c| c.2 == *exe) {
                            let _ = s.SetMasterVolume(x.clamp(0.0, 1.0), std::ptr::null());
                            let _ = s.SetMute(false, std::ptr::null());
                        }
                    }
                    Cmd::SessionStep(exe, n) => {
                        for (_, s, _) in controls(d).unwrap_or_default().iter().filter(|c| c.2 == *exe) {
                            let x = ((s.GetMasterVolume().unwrap_or(1.0) * 100.0).round() + *n as f32) / 100.0;
                            let x = x.clamp(0.0, 1.0);
                            let _ = s.SetMasterVolume(x, std::ptr::null());
                            let _ = s.SetMute(x <= 0.001, std::ptr::null());
                            stepped = Some((exe.clone(), x));
                        }
                    }
                    Cmd::SessionMute(exe, m) => {
                        for (_, s, _) in controls(d).unwrap_or_default().iter().filter(|c| c.2 == *exe) {
                            let _ = s.SetMute(*m, std::ptr::null());
                        }
                    }
                    _ => {}
                }
            }
            match &next {
                Cmd::Device(id) => {
                    if let Ok(p) = CoCreateInstance::<_, IPolicyConfig>(&POLICY, None, CLSCTX_ALL) {
                        let id = HSTRING::from(id);
                        for role in [eConsole, eMultimedia, eCommunications] {
                            let _ = p.SetDefaultEndpoint(PCWSTR(id.as_ptr()), role).ok();
                        }
                    }
                }
                Cmd::Watch(w) => watch = *w,
                Cmd::WatchMicrophones(w) => listen = *w,
                _ => {}
            }
            let there = if listen { microphones(&e).unwrap_or_default() } else { vec![] };
            if !there.iter().map(|m| &m.0).eq(inputs.iter().map(|m| &m.0)) {
                for (_, v) in inputs.drain(..) {
                    let _ = v.UnregisterControlChangeNotify(&on_volume);
                }
                for (id, d) in there {
                    if let Ok(v) = d.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) {
                        let _ = v.RegisterControlChangeNotify(&on_volume);
                        inputs.push((id, v));
                    }
                }
            }
            let muted = || -> Vec<(String, bool)> { inputs.iter().map(|(id, v)| (id.clone(), v.GetMute().is_ok_and(|m| m.as_bool()))).collect() };
            if let Cmd::MuteMicrophones(mute) = &next {
                let list = hush.set(&muted(), *mute);
                for (_, v) in inputs.iter().filter(|m| list.contains(&m.0)) {
                    let _ = v.SetMute(*mute, std::ptr::null());
                }
            }
            let quiet = if listen { out(&muted()) } else { last.quiet };
            let mut now = Sound { device: id, devices: devices(&e).unwrap_or_default(), quiet, stepped, ..Default::default() };
            if let Some((d, v, _)) = &open {
                now.volume = v.GetMasterVolumeLevelScalar().unwrap_or(0.0);
                now.muted = v.GetMute().is_ok_and(|m| m.as_bool());
                if watch {
                    now.sessions = sessions(d);
                }
            }
            if now != last {
                last = now.clone();
                post(now);
            }
            next = match kept.take() {
                Some(c) => c,
                None => match if watch { rx.recv_timeout(Duration::from_millis(900)) } else { rx.recv().map_err(|_| RecvTimeoutError::Disconnected) } {
                    Ok(c) => c,
                    Err(RecvTimeoutError::Timeout) => Cmd::Refresh,
                    Err(_) => break,
                },
            };
            // A dragged slider sends many values; only the latest matters.
            while let Ok(c) = rx.try_recv() {
                match (&next, &c) {
                    (_, Cmd::Refresh) => {}
                    (Cmd::Refresh, _) | (Cmd::Volume(_), Cmd::Volume(_)) => next = c,
                    (Cmd::Session(a, _), Cmd::Session(b, _)) if a == b => next = c,
                    (Cmd::Step(a), Cmd::Step(b)) => next = Cmd::Step(a + b),
                    (Cmd::SessionStep(a, m), Cmd::SessionStep(b, n)) if a == b => next = Cmd::SessionStep(b.clone(), m + n),
                    _ => {
                        kept = Some(c);
                        break;
                    }
                }
            }
        }
        let _ = e.UnregisterEndpointNotificationCallback(&on_device);
    });
    tx
}
pub const BANDS: usize = 5;
pub const EQ_BINS: usize = 40;
pub const AUDIO_CAPTURE_MS: u64 = 30; // WASAPI + FFT ~33Hz; UI interpolates smoothly to native Hz
pub const DANCE_PEAK_DECAY_DB_S: f32 = 3.0; // ~10s adaptation to quieter songs (dt-independent)
pub const DANCE_ATTACK_TAU_S: f32 = 0.008; // light attack so UI display smoothing stays snappy
pub const DANCE_DECAY_TAU_S: f32 = 0.035; // light decay to avoid double-smoothing lag
static LISTENING: AtomicU32 = AtomicU32::new(0);

/// True 5-band RMS pooling from the 40 log-spaced equalizer bins (8 bins per band).
pub fn pool_5(bins: &[f32; EQ_BINS]) -> [f32; BANDS] {
    const GROUP: usize = EQ_BINS / BANDS;
    std::array::from_fn(|k| {
        let sum_sq: f32 = bins[k * GROUP..(k + 1) * GROUP].iter().map(|&v| v * v).sum();
        (sum_sq / GROUP as f32).sqrt().clamp(0.0, 1.0)
    })
}
// custom: spotify_eq
const SPOTIFY_RETRY_IDLE_MS: u64 = 1200;
const SPOTIFY_RECHECK_TICKS: u32 = 50;
const SPOTIFY_SILENT_RECHECK_TICKS: u32 = 34;
const SPOTIFY_ACTIVATE_TIMEOUT_MS: u64 = 2500;
static SPOTIFY_ONLY: AtomicBool = AtomicBool::new(true);
static SPOTIFY_POKE: AtomicU32 = AtomicU32::new(0);

// custom: spotify_eq
pub fn set_spotify_only(on: bool) {
    SPOTIFY_ONLY.store(on, Relaxed);
}

// custom: spotify_eq
pub fn poke_spotify_eq() {
    SPOTIFY_POKE.fetch_add(1, Relaxed);
}

// custom: spotify_eq
#[derive(Clone, Debug, PartialEq, Eq)]
struct ProcInfo {
    pid: u32,
    ppid: u32,
    exe_name: String,
    matches: bool,
}

// custom: spotify_eq
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SessionInfo {
    pid: u32,
    active: bool,
    matches: bool,
}

// custom: spotify_eq
fn is_spotify_exe(path: &str) -> bool {
    std::path::Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("spotify.exe"))
}

// custom: spotify_eq
fn compact_alnum(s: &str) -> String {
    s.bytes().filter(|b| b.is_ascii_alphanumeric()).map(|b| b.to_ascii_lowercase() as char).collect()
}

// custom: spotify_eq
/// Whether an audio session / process path belongs to the Windows GSMTC media player `app` (`SourceAppUserModelId`).
fn matches_media_app(app: &str, exe_path: &str) -> bool {
    let app_trim = app.trim();
    if app_trim.is_empty() {
        return false;
    }
    let app_low = app_trim.to_ascii_lowercase();
    let exe_low = exe_path.to_ascii_lowercase();
    let exe_p = std::path::Path::new(&exe_low);
    let exe_name = exe_p.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let exe_stem = exe_p.file_stem().and_then(|n| n.to_str()).unwrap_or("");
    if exe_name.is_empty() || exe_stem.is_empty() {
        return false;
    }

    // 1. Direct exe / stem / KnownFolder path match (e.g. "Spotify.exe", "{...}\VideoLAN\VLC\vlc.exe").
    let app_file = app_low.rsplit(['\\', '/']).next().unwrap_or(&app_low);
    if app_file == exe_name || app_file == exe_stem || app_file.strip_suffix(".exe") == Some(exe_stem) {
        return true;
    }

    // 2. UWP / Microsoft Store AUMID: "PackageName_Publisher!AppId".
    if let Some((pkg_family, app_id)) = app_low.split_once('!') {
        let pkg_name = pkg_family.split('_').next().unwrap_or(pkg_family);
        if pkg_name.len() >= 4 && exe_low.contains(pkg_name) {
            return true;
        }
        if app_id.len() >= 3 && app_id != "app" {
            if app_id == exe_stem || app_id.strip_suffix(".exe") == Some(exe_stem) {
                return true;
            }
            let c_id = compact_alnum(app_id);
            let c_stem = compact_alnum(exe_stem);
            if c_stem.len() >= 4 && c_id == c_stem {
                return true;
            }
        }
        if exe_stem.len() >= 4 && pkg_name.split('.').any(|seg| seg == exe_stem || seg.starts_with(exe_stem)) {
            return true;
        }
    }

    // 3. Token & prefix matches for Chromium browsers / PWAs / desktop players (Chrome._crx_..., MSEdge, OperaGX...).
    let mut tokens = app_low.split(|c: char| !c.is_ascii_alphanumeric()).filter(|t| !t.is_empty());
    let first_tok = tokens.clone().next().unwrap_or("");
    if exe_stem.len() >= 3 && tokens.any(|t| t == exe_stem) {
        return true;
    }
    const ALIASES: &[(&str, &str)] = &[
        ("chrome", "chrome"),
        ("msedge", "msedge"),
        ("brave", "brave"),
        ("opera", "opera"),
        ("vivaldi", "vivaldi"),
        ("firefox", "firefox"),
        ("mozilla", "firefox"),
        ("spotify", "spotify"),
        ("tidal", "tidal"),
        ("vlc", "vlc"),
        ("foobar2000", "foobar2000"),
        ("musicbee", "musicbee"),
        ("aimp", "aimp"),
        ("itunes", "itunes"),
        ("applemusic", "applemusic"),
        ("cider", "cider"),
        ("arc", "arc"),
        ("zen", "zen"),
    ];
    for &(prefix, stem) in ALIASES {
        if exe_stem == stem && (app_low.starts_with(prefix) || first_tok.starts_with(prefix)) {
            return true;
        }
    }
    // Generic browser.exe (e.g. CocCoc, Yandex) disambiguated by folder path.
    if exe_stem == "browser" {
        if (app_low.contains("coccoc") && exe_low.contains("coccoc")) || (app_low.contains("yandex") && exe_low.contains("yandex")) {
            return true;
        }
    }

    // 4. Compact alphanumeric match for multi-word / reverse-DNS player IDs (e.g. "com.github.th-ch.youtube-music" <-> "YouTube Music.exe").
    let c_app = compact_alnum(&app_low);
    let c_stem = compact_alnum(exe_stem);
    if c_stem.len() >= 4 && c_app == c_stem {
        return true;
    }
    if c_stem.len() >= 6 && !matches!(c_stem.as_str(), "browser" | "client" | "launcher" | "helper" | "player" | "service" | "update") && c_app.contains(&c_stem) {
        return true;
    }

    // 5. Firefox / Gecko 16-hex-char AUMID (hash of install path in GSMTC).
    if app_trim.len() == 16 && app_trim.bytes().all(|b| b.is_ascii_hexdigit()) {
        return matches!(exe_stem, "firefox" | "zen" | "floorp" | "waterfox" | "librewolf");
    }

    false
}

// custom: spotify_eq
fn matches_target_exe(app: &str, spotify_only: bool, exe_path: &str) -> bool {
    if spotify_only {
        is_spotify_exe(exe_path)
    } else {
        matches_media_app(app, exe_path)
    }
}

// custom: spotify_eq
fn climb_same_exe_root(start_pid: u32, procs: &[ProcInfo]) -> u32 {
    let Some(start) = procs.iter().find(|p| p.pid == start_pid && p.matches) else {
        return start_pid;
    };
    let exe = start.exe_name.as_str();
    let mut cur = start_pid;
    let mut visited = [0u32; 16];
    let mut count = 0usize;
    while count < visited.len() {
        visited[count] = cur;
        count += 1;
        let Some(p) = procs.iter().find(|p| p.pid == cur && p.matches && p.exe_name == exe) else {
            break;
        };
        if p.ppid == 0 || visited[..count].contains(&p.ppid) {
            break;
        }
        if procs.iter().any(|parent| parent.pid == p.ppid && parent.matches && parent.exe_name == exe) {
            cur = p.ppid;
        } else {
            break;
        }
    }
    cur
}

// custom: spotify_eq
fn select_target_pid(sessions: &[SessionInfo], procs: &[ProcInfo]) -> Option<u32> {
    if let Some(s) = sessions.iter().find(|s| s.matches && s.active) {
        return Some(climb_same_exe_root(s.pid, procs));
    }
    if let Some(s) = sessions.iter().find(|s| s.matches) {
        return Some(climb_same_exe_root(s.pid, procs));
    }
    let matched = || procs.iter().filter(|p| p.matches);
    matched()
        .filter(|p| !matched().any(|parent| parent.pid == p.ppid && parent.exe_name == p.exe_name))
        .min_by_key(|p| p.pid)
        .or_else(|| matched().min_by_key(|p| p.pid))
        .map(|p| p.pid)
}

// custom: spotify_eq
fn query_matching_sessions(app: &str, spotify_only: bool) -> Vec<SessionInfo> {
    let Ok(e) = enumerator() else { return vec![] };
    let mut out = Vec::new();
    unsafe {
        let Ok(all) = e.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else { return out };
        let count = all.GetCount().unwrap_or(0);
        for i in 0..count {
            let Ok(d) = all.Item(i) else { continue };
            let Ok(m) = d.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { continue };
            let Ok(l) = m.GetSessionEnumerator() else { continue };
            let n = l.GetCount().unwrap_or(0);
            for j in 0..n {
                let Ok(raw) = l.GetSession(j) else { continue };
                let Ok(c) = raw.cast::<IAudioSessionControl2>() else { continue };
                let Ok(state) = c.GetState() else { continue };
                if state == AudioSessionStateExpired || c.IsSystemSoundsSession().0 == 0 {
                    continue;
                }
                let Ok(pid) = c.GetProcessId() else { continue };
                if pid == 0 {
                    continue;
                }
                if process_path(pid).is_some_and(|p| matches_target_exe(app, spotify_only, &p)) {
                    out.push(SessionInfo { pid, active: state == AudioSessionStateActive, matches: true });
                }
            }
        }
    }
    out
}

// custom: spotify_eq
fn query_matching_procs(app: &str, spotify_only: bool) -> Vec<ProcInfo> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::*;
    let mut procs = Vec::new();
    let check_browser_path = !spotify_only && (app.to_ascii_lowercase().contains("coccoc") || app.to_ascii_lowercase().contains("yandex"));
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return procs };
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                let low = name.to_ascii_lowercase();
                let mut matched = matches_target_exe(app, spotify_only, &low);
                if !matched && check_browser_path && low == "browser.exe" {
                    matched = process_path(entry.th32ProcessID).is_some_and(|p| matches_target_exe(app, false, &p));
                }
                if matched {
                    procs.push(ProcInfo { pid: entry.th32ProcessID, ppid: entry.th32ParentProcessID, exe_name: low, matches: true });
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    procs
}

// custom: spotify_eq
fn find_target_pid(app: &str, spotify_only: bool) -> Option<u32> {
    select_target_pid(&query_matching_sessions(app, spotify_only), &query_matching_procs(app, spotify_only))
}

// custom: spotify_eq
#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct ActivateHandler(SyncSender<Result<IAudioClient>>);

impl IAgileObject_Impl for ActivateHandler_Impl {}

impl IActivateAudioInterfaceCompletionHandler_Impl for ActivateHandler_Impl {
    fn ActivateCompleted(&self, op: windows::core::Ref<'_, IActivateAudioInterfaceAsyncOperation>) -> Result<()> {
        let res = (|| -> Result<IAudioClient> {
            let op = op.ok()?;
            let mut hr = HRESULT(0);
            let mut unk: Option<IUnknown> = None;
            unsafe { op.GetActivateResult(&mut hr, &mut unk)? };
            hr.ok()?;
            unk.ok_or_else(|| Error::from(windows::Win32::Foundation::E_FAIL))?.cast()
        })();
        let _ = self.0.send(res);
        Ok(())
    }
}

// custom: spotify_eq
fn activate_process_loopback(pid: u32) -> Result<IAudioClient> {
    use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
    use windows::Win32::System::Variant::{VT_BLOB, VT_EMPTY};
    unsafe {
        let mut params = Box::new(AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                },
            },
        });
        let mut prop = PROPVARIANT::default();
        (*prop.Anonymous.Anonymous).vt = VT_BLOB;
        (*prop.Anonymous.Anonymous).Anonymous.blob.cbSize = std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32;
        (*prop.Anonymous.Anonymous).Anonymous.blob.pBlobData = (params.as_mut() as *mut AUDIOCLIENT_ACTIVATION_PARAMS).cast::<u8>();

        let (tx, rx) = sync_channel(1);
        let handler: IActivateAudioInterfaceCompletionHandler = ActivateHandler(tx).into();
        let _op = ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&prop), &handler)?;
        let res = rx
            .recv_timeout(Duration::from_millis(SPOTIFY_ACTIVATE_TIMEOUT_MS))
            .map_err(|_| Error::from(windows::Win32::Foundation::E_FAIL))?;
        // Reset vt to VT_EMPTY before drop so PROPVARIANT does not CoTaskMemFree our Box buffer.
        (*prop.Anonymous.Anonymous).vt = VT_EMPTY;
        drop(prop);
        drop(_op);
        drop(params);
        res
    }
}

// custom: spotify_eq
fn sleep_loopback_idle(me: u32, was_spotify_only: bool, last_poke: u32) {
    let mut left = SPOTIFY_RETRY_IDLE_MS;
    while left > 0 {
        let step = left.min(100);
        std::thread::sleep(Duration::from_millis(step));
        left -= step;
        if LISTENING.load(Relaxed) != me || SPOTIFY_ONLY.load(Relaxed) != was_spotify_only || SPOTIFY_POKE.load(Relaxed) != last_poke {
            break;
        }
    }
}

/// Listen to what `app` plays and report how much each band moves, about 30 times a second. `app` is the name the
/// player has in the media controls.
/// Only the levels leave this function; the sound itself is thrown away.
pub fn listen(app: String, post: Post<[f32; EQ_BINS]>) {
    let me = LISTENING.fetch_add(1, Relaxed) + 1;
    crate::util::thread("levels", move || {
        let mut flat = true;
        while LISTENING.load(Relaxed) == me {
            // custom: spotify_eq — always isolate to the active media player's process tree (or strictly Spotify when enabled);
            // never fall back to system-wide loopback so games and voice calls never bleed into the music equalizer.
            let spotify_only = SPOTIFY_ONLY.load(Relaxed);
            let poke = SPOTIFY_POKE.load(Relaxed);
            if let Some(pid) = find_target_pid(&app, spotify_only) {
                let _ = capture_process(me, &app, spotify_only, pid, &post, &mut flat);
            }
            if LISTENING.load(Relaxed) != me {
                break;
            }
            if !flat {
                post([0.0; EQ_BINS]);
                flat = true;
            }
            if SPOTIFY_ONLY.load(Relaxed) == spotify_only {
                sleep_loopback_idle(me, spotify_only, poke);
            }
        }
    });
}
pub fn stop_listening() {
    LISTENING.fetch_add(1, Relaxed);
}

// custom: spotify_eq
fn capture_process(me: u32, app: &str, spotify_only: bool, pid: u32, post: &Post<[f32; EQ_BINS]>, flat: &mut bool) -> Result<()> {
    unsafe {
        let c = activate_process_loopback(pid)?;
        const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
        const LOOPBACK_FLAGS: u32 = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        let fmt = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
            nChannels: 2,
            nSamplesPerSec: 48_000,
            nAvgBytesPerSec: 48_000 * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        c.Initialize(AUDCLNT_SHAREMODE_SHARED, LOOPBACK_FLAGS, 2_000_000, 0, &fmt, None)?;
        let cap: IAudioCaptureClient = c.GetService()?;
        c.Start()?;
        let mut ring = vec![0f32; N];
        let mut at = 0;
        let mut dance = Dance::default();
        let mut ticks = 0u32;
        let mut silent_ticks = 0u32;
        let mut last_poke = SPOTIFY_POKE.load(Relaxed);
        let mut last = std::time::Instant::now();
        while LISTENING.load(Relaxed) == me {
            std::thread::sleep(Duration::from_millis(AUDIO_CAPTURE_MS));
            if LISTENING.load(Relaxed) != me {
                break;
            }
            let now = std::time::Instant::now();
            let dt_s = now.saturating_duration_since(last).as_secs_f32();
            last = now;
            ticks = ticks.wrapping_add(1);
            if SPOTIFY_ONLY.load(Relaxed) != spotify_only {
                break;
            }
            let poke = SPOTIFY_POKE.load(Relaxed);
            let poked = poke != last_poke;
            if poked {
                last_poke = poke;
            }
            if poked || ticks % SPOTIFY_RECHECK_TICKS == 0 || silent_ticks >= SPOTIFY_SILENT_RECHECK_TICKS {
                let target = find_target_pid(app, spotify_only);
                silent_ticks = 0;
                if target != Some(pid) {
                    break;
                }
            }
            let mut any = false;
            while cap.GetNextPacketSize()? > 0 {
                let (mut p, mut n, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
                cap.GetBuffer(&mut p, &mut n, &mut flags, None, None)?;
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || p.is_null();
                for i in 0..n as usize {
                    let s = if silent { 0.0 } else { (*(p as *const f32).add(i * 2) + *(p as *const f32).add(i * 2 + 1)) * 0.5 };
                    ring[at] = s;
                    at = (at + 1) % N;
                }
                any |= n > 0 && !silent;
                cap.ReleaseBuffer(n)?;
            }
            if any {
                silent_ticks = 0;
            } else {
                silent_ticks = silent_ticks.saturating_add(1);
            }
            if let Some(levels) = dance.step(if any { bands_40(&ring, at, 48_000.0) } else { [SILENCE; EQ_BINS] }, dt_s) {
                if LISTENING.load(Relaxed) == me {
                    *flat = levels == [0.0; EQ_BINS];
                    post(levels);
                }
            }
        }
        if !*flat {
            post([0.0; EQ_BINS]);
            *flat = true;
        }
        c.Stop()
    }
}

/// The output that `app` plays on. Many players hide behind a name that says nothing, and then it is the usual output,
/// or the loudest one if the usual one is silent.
#[allow(dead_code)]
fn output_of(e: &IMMDeviceEnumerator, app: &str) -> Result<IMMDevice> {
    unsafe {
        let usual = e.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
        let all = e.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        if all.GetCount()? < 2 {
            return Ok(usual);
        }
        let mut best = (rank(app, &sessions(&usual), peak(&usual), true), usual);
        for d in (0..all.GetCount()?).filter_map(|i| all.Item(i).ok()) {
            let r = rank(app, &sessions(&d), peak(&d), false);
            if r > best.0 {
                best = (r, d);
            }
        }
        Ok(best.1)
    }
}
#[allow(dead_code)]
fn peak(d: &IMMDevice) -> f32 {
    unsafe { d.Activate::<IAudioMeterInformation>(CLSCTX_ALL, None).and_then(|m| m.GetPeakValue()).unwrap_or(0.0) }
}
/// The player itself, then the usual output with any sound at all, then the loudest.
#[allow(dead_code)]
fn rank(app: &str, playing: &[Session], peak: f32, usual: bool) -> (bool, bool, f32) {
    let app = app.to_lowercase();
    let its = |s: &Session| {
        let stem = std::path::Path::new(&s.exe).file_stem().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        s.playing && stem.len() > 2 && app.contains(&stem)
    };
    (playing.iter().any(its), usual && peak > 0.0, peak)
}

/// All channels as one. Headphones that pretend to have eight get music on two of them. The silent ones do not count, or it would
/// be four times too quiet to dance to.
#[allow(dead_code)]
fn together(frame: &[f32]) -> f32 {
    let (sum, loud) = frame.iter().filter(|s| **s != 0.0).fold((0.0, 0), |(sum, n), s| (sum + s, n + 1));
    sum / loud.max(frame.len().min(2)) as f32
}

const N: usize = 1024;
#[allow(dead_code)]
fn capture(me: u32, app: &str, post: &Post<[f32; EQ_BINS]>, flat: &mut bool) -> Result<()> {
    unsafe {
        let e = enumerator()?;
        let d = output_of(&e, app)?;
        let here = take(d.GetId()?);
        let c: IAudioClient = d.Activate(CLSCTX_ALL, None)?;
        let f = c.GetMixFormat()?;
        let (channels, rate, bits) = ((*f).nChannels as usize, (*f).nSamplesPerSec as f32, (*f).wBitsPerSample);
        let r = c.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, 2_000_000, 0, f, None);
        CoTaskMemFree(Some(f as _));
        r?;
        // The shared mix is always 32-bit float.
        if bits != 32 || channels == 0 {
            return Ok(());
        }
        let cap: IAudioCaptureClient = c.GetService()?;
        c.Start()?;
        let mut ring = vec![0f32; N];
        let mut at = 0;
        let mut dance = Dance::default();
        let mut ticks = 0u32;
        let mut no_packets = 0u32;
        let mut last = std::time::Instant::now();
        while LISTENING.load(Relaxed) == me {
            std::thread::sleep(Duration::from_millis(AUDIO_CAPTURE_MS));
            if LISTENING.load(Relaxed) != me {
                break;
            }
            let now = std::time::Instant::now();
            let dt_s = now.saturating_duration_since(last).as_secs_f32();
            last = now;
            ticks = ticks.wrapping_add(1);
            // custom: spotify_eq — switch immediately if user enables Spotify-only mode
            if SPOTIFY_ONLY.load(Relaxed) {
                break;
            }
            // Reconnect cleanly if the selected output device changed.
            if ticks % 33 == 0 && output_of(&e, app).and_then(|ep| ep.GetId()).map(take).ok().as_deref() != Some(here.as_str()) {
                break;
            }
            let mut any = false;
            let mut saw_packet = false;
            while cap.GetNextPacketSize()? > 0 {
                saw_packet = true;
                let (mut p, mut n, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
                cap.GetBuffer(&mut p, &mut n, &mut flags, None, None)?;
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || p.is_null();
                for i in 0..n as usize {
                    let s = if silent { 0.0 } else { together(std::slice::from_raw_parts((p as *const f32).add(i * channels), channels)) };
                    ring[at] = s;
                    at = (at + 1) % N;
                }
                any |= n > 0 && !silent;
                cap.ReleaseBuffer(n)?;
            }
            if saw_packet {
                no_packets = 0;
            } else {
                no_packets += 1;
                if no_packets >= 50 {
                    break;
                }
            }
            if let Some(levels) = dance.step(if any { bands_40(&ring, at, rate) } else { [SILENCE; EQ_BINS] }, dt_s) {
                if LISTENING.load(Relaxed) == me {
                    *flat = levels == [0.0; EQ_BINS];
                    post(levels);
                }
            }
            // Nothing to hear for two seconds: is it playing somewhere else by now?
            if dance.quiet > 0 && dance.quiet % 66 == 0 && take(output_of(&e, app)?.GetId()?) != here {
                break;
            }
        }
        post([0.0; EQ_BINS]);
        c.Stop()
    }
}

const SILENCE: f32 = -120.0;
/// How far below its loudest moments a band can drop before its bar lies flat, in dB. Music as it is sold today stays
/// within a few dB, so measured against full scale the bars would hardly move.
const SPAN: f32 = 22.0;
/// Anything whose peaks are lower than this is shown as quiet, not blown up.
const FAINT: f32 = -38.0;

/// Turns loudness into the height of the bars.
struct Dance {
    /// The loudest each band has been lately.
    top: [f32; EQ_BINS],
    out: [f32; EQ_BINS],
    quiet: u32,
}
impl Default for Dance {
    fn default() -> Dance {
        Dance { top: [FAINT; EQ_BINS], out: [0.0; EQ_BINS], quiet: 0 }
    }
}
impl Dance {
    /// Time-stepped (`dt_s`-independent) peak tracking and attack/decay smoothing.
    /// Returns `None` once flat and idle.
    fn step(&mut self, db: [f32; EQ_BINS], dt_s: f32) -> Option<[f32; EQ_BINS]> {
        let dt = dt_s.clamp(0.001, 0.100);
        let peak_drop = DANCE_PEAK_DECAY_DB_S * dt;
        let a_up = 1.0 - (-dt / DANCE_ATTACK_TAU_S).exp();
        let a_down = 1.0 - (-dt / DANCE_DECAY_TAU_S).exp();
        for (t, db) in self.top.iter_mut().zip(db) {
            // It takes some ten seconds to get used to a quieter song.
            *t = (*t - peak_drop).max(db).max(FAINT);
        }
        let loudest = self.top.iter().copied().fold(FAINT, f32::max);
        for ((o, db), t) in self.out.iter_mut().zip(db).zip(self.top) {
            // Mostly against its own peaks, and a little against the loudest band, so that a deep voice still looks deep.
            let top = t * 0.8 + loudest * 0.2;
            let now = ((db - top) / SPAN + 1.0).clamp(0.0, 1.0);
            let a = if now > *o { a_up } else { a_down };
            *o += (now - *o) * a;
        }
        if self.out.iter().all(|v| *v < 0.01) {
            self.out = [0.0; EQ_BINS];
            self.quiet = self.quiet.saturating_add(1);
        } else {
            self.quiet = 0;
        }
        (self.quiet <= 1).then_some(self.out)
    }
}

/// Loudness of 40 log-spaced bands (50 Hz – 12 kHz) in dB, from the last `N` samples.
/// Uses linear interpolation across adjacent FFT bins in the bass region so all 40 bars stay alive.
fn bands_40(ring: &[f32], at: usize, rate: f32) -> [f32; EQ_BINS] {
    let mut re: Vec<f32> = (0..N).map(|i| ring[(at + i) % N] * (0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / N as f32).cos())).collect();
    let mut im = vec![0f32; N];
    fft(&mut re, &mut im);
    let max_k = N / 2 - 1;
    let mag = |k: usize| re[k].hypot(im[k]);
    let edge = |b: usize| 50.0f32 * (12_000.0f32 / 50.0f32).powf(b as f32 / EQ_BINS as f32);
    let norm = N as f32 / 4.0;
    std::array::from_fn(|b| {
        let f_lo = (edge(b) * N as f32 / rate).clamp(1.0, max_k as f32);
        let f_hi = (edge(b + 1) * N as f32 / rate).clamp(f_lo, max_k as f32);
        let lo = f_lo.floor() as usize;
        let hi = f_hi.ceil() as usize;
        let peak = if hi > lo + 1 {
            (lo..=hi.min(max_k)).map(&mag).fold(0.0f32, f32::max) / norm
        } else {
            let mid = (0.5 * (f_lo + f_hi)).clamp(1.0, max_k as f32);
            let k0 = mid.floor() as usize;
            let k1 = (k0 + 1).min(max_k);
            let frac = mid - k0 as f32;
            (mag(k0) * (1.0 - frac) + mag(k1) * frac) / norm
        };
        let tilt = 1.0 + (b as f32 / (EQ_BINS - 1) as f32) * 3.6;
        20.0 * (peak * tilt).max(1e-6).log10()
    })
}
fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let (ws, wc) = (-std::f32::consts::TAU / len as f32).sin_cos();
        for s in (0..n).step_by(len) {
            let (mut cr, mut ci) = (1.0f32, 0.0f32);
            for k in s..s + len / 2 {
                let m = k + len / 2;
                let (tr, ti) = (re[m] * cr - im[m] * ci, re[m] * ci + im[m] * cr);
                (re[m], im[m]) = (re[k] - tr, im[k] - ti);
                re[k] += tr;
                im[k] += ti;
                (cr, ci) = (cr * wc - ci * ws, cr * ws + ci * wc);
            }
        }
        len <<= 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_tone_lights_up_its_band() {
        for (hz, expected_group) in [(90.0, 0), (250.0, 1), (700.0, 2), (2000.0, 3), (6000.0, 4)] {
            let ring: Vec<f32> = (0..N).map(|i| (std::f32::consts::TAU * hz * i as f32 / 48000.0).sin() * 0.5).collect();
            let b = bands_40(&ring, 0, 48000.0);
            let top = (0..EQ_BINS).max_by(|x, y| b[*x].total_cmp(&b[*y])).unwrap();
            assert_eq!(top / (EQ_BINS / BANDS), expected_group, "{hz} Hz: top bin {top}");
        }
        assert!(bands_40(&vec![0.0; N], 0, 48000.0).iter().all(|db| *db < SILENCE + 1.0));
    }
    #[test]
    fn pool_5_computes_rms_per_group() {
        let mut bins = [0.0f32; EQ_BINS];
        for i in 0..8 {
            bins[i] = 0.5;
        }
        bins[8] = 1.0; // group 1: sqrt(1/8) ~= 0.35355
        let p = pool_5(&bins);
        assert!((p[0] - 0.5).abs() < 1e-4);
        assert!((p[1] - (1.0f32 / 8.0).sqrt()).abs() < 1e-4);
        assert_eq!(p[2], 0.0);
        assert_eq!(p[3], 0.0);
        assert_eq!(p[4], 0.0);
    }
    #[test]
    fn music_is_as_loud_on_eight_channels_as_on_two() {
        assert_eq!(together(&[0.5, 0.3, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]), together(&[0.5, 0.3]));
        // One side of two stays half as loud, and a film on all of them is their average.
        assert_eq!((together(&[0.5, 0.0]), together(&[0.4]), together(&[0.0; 6])), (0.25, 0.4, 0.0));
        assert!((together(&[0.4; 8]) - 0.4).abs() < 1e-6);
    }
    #[test]
    fn silence_settles_to_exact_zero_and_goes_idle() {
        let mut d = Dance { out: [0.8; EQ_BINS], ..Default::default() };
        let sent: Vec<_> = (0..40).filter_map(|_| d.step([SILENCE; EQ_BINS], 0.030)).collect();
        assert_eq!(sent.last().copied(), Some([0.0; EQ_BINS]));
        assert_eq!(d.step([SILENCE; EQ_BINS], 0.030), None);
    }
    #[test]
    fn the_bars_move_as_much_in_a_quiet_song_as_in_a_loud_one() {
        // A beat twice a second (~17 ticks @ 33 Hz) that falls by 12 dB in between, after the bars got used to a loud one.
        let swing = |level: f32| {
            let mut d = Dance { top: [0.0; EQ_BINS], ..Default::default() };
            let heights: Vec<f32> = (0..1000).filter_map(|i| d.step([level - (i % 17) as f32 * 0.7; EQ_BINS], 0.030)).skip(650).map(|v| v[0]).collect();
            heights.iter().copied().fold(0.0, f32::max) - heights.iter().copied().fold(1.0, f32::min)
        };
        let (loud, quiet) = (swing(-6.0), swing(-26.0));
        assert!(loud > 0.25 && (loud - quiet).abs() < 0.05, "{loud} {quiet}");
        // But a whisper stays a whisper.
        let mut d = Dance::default();
        let v = (0..100).filter_map(|_| d.step([-55.0; EQ_BINS], 0.030)).last().unwrap();
        assert!(v[0] < 0.3, "{v:?}");
    }
    #[test]
    fn the_player_decides_which_output() {
        let s = |exe: &str, playing| Session { exe: exe.into(), volume: 1.0, muted: false, playing };
        let spotify = [s(r"C:\Apps\Spotify\Spotify.exe", true)];
        let game = [s(r"C:\Games\game.exe", true)];
        let app = "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify";
        assert!(rank(app, &spotify, 0.1, false) > rank(app, &game, 0.9, true));
        // Paused there, or a name that says nothing.
        assert!(rank(app, &[s("Spotify.exe", false)], 0.0, false) < rank(app, &game, 0.9, true));
        assert!(rank("308046B0AF4A39CB", &spotify, 0.9, false) < rank("308046B0AF4A39CB", &game, 0.1, true));
        assert!(rank("308046B0AF4A39CB", &spotify, 0.9, false) > rank("308046B0AF4A39CB", &[], 0.0, true));
    }
    #[test]
    fn select_spotify_target_pid_prefers_active_session_tree_without_climbing_to_shared_parent() {
        let procs = [
            ProcInfo { pid: 100, ppid: 4, exe_name: "explorer.exe".into(), matches: false },
            ProcInfo { pid: 200, ppid: 100, exe_name: "spotify.exe".into(), matches: true }, // Spotify root A (idle)
            ProcInfo { pid: 201, ppid: 200, exe_name: "spotify.exe".into(), matches: true },
            ProcInfo { pid: 300, ppid: 100, exe_name: "spotify.exe".into(), matches: true }, // Spotify root B
            ProcInfo { pid: 301, ppid: 300, exe_name: "spotify.exe".into(), matches: true }, // Spotify audio worker C
        ];
        let sessions = [
            SessionInfo { pid: 999, active: true, matches: false }, // Discord / game
            SessionInfo { pid: 201, active: false, matches: true },
            SessionInfo { pid: 301, active: true, matches: true },
        ];
        assert_eq!(select_target_pid(&sessions, &procs), Some(300));
    }
    #[test]
    fn select_spotify_target_pid_handles_orphan_active_worker_and_restart() {
        let procs = [ProcInfo { pid: 500, ppid: 400, exe_name: "spotify.exe".into(), matches: true }]; // ppid 400 exited
        let sessions = [SessionInfo { pid: 500, active: true, matches: true }];
        assert_eq!(select_target_pid(&sessions, &procs), Some(500));

        // Only Discord/game active, no matching player processes
        let other_only = [SessionInfo { pid: 777, active: true, matches: false }];
        assert_eq!(select_target_pid(&other_only, &[]), None);
    }
    #[test]
    fn is_spotify_exe_matches_win32_and_store_paths() {
        assert!(is_spotify_exe(r"C:\Users\khang\AppData\Roaming\Spotify\Spotify.exe"));
        assert!(is_spotify_exe(r"C:\Program Files\WindowsApps\SpotifyAB.SpotifyMusic_1.2.3.4_x64__zpdnekdrzrea0\Spotify.exe"));
        assert!(!is_spotify_exe(r"C:\Users\khang\AppData\Local\Discord\app-1.0.9\Discord.exe"));
        assert!(!is_spotify_exe(r"C:\Users\khang\AppData\Roaming\Spotify\SpotifyHelper.exe"));
    }
    #[test]
    fn matches_media_app_isolates_players_and_browsers_from_games_and_discord() {
        // Spotify Win32 & Store
        assert!(matches_media_app("Spotify.exe", r"C:\Users\khang\AppData\Roaming\Spotify\Spotify.exe"));
        assert!(matches_media_app("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify", r"C:\Program Files\WindowsApps\SpotifyAB.SpotifyMusic_1.2.3_x64__zpdnekdrzrea0\Spotify.exe"));
        // Chrome / Edge / Brave / Firefox (YouTube & YouTube Music PWA)
        assert!(matches_media_app("Chrome", r"C:\Program Files\Google\Chrome\Application\chrome.exe"));
        assert!(matches_media_app("Chrome._crx_cinhimbnkkaeohfgghhklpknlkffjgod", r"C:\Program Files\Google\Chrome\Application\chrome.exe"));
        assert!(matches_media_app("MSEdge", r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"));
        assert!(matches_media_app("MSEdge._crx_abcd", r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"));
        assert!(matches_media_app("308046B0AF4A39CB", r"C:\Program Files\Mozilla Firefox\firefox.exe"));
        assert!(matches_media_app("CocCoc", r"C:\Users\khang\AppData\Local\CocCoc\Browser\Application\browser.exe"));
        // Desktop media players & UWP
        assert!(matches_media_app("{6D809377-6AF0-444B-8957-A3773F02200E}\\VideoLAN\\VLC\\vlc.exe", r"C:\Program Files\VideoLAN\VLC\vlc.exe"));
        assert!(matches_media_app("AppleInc.AppleMusicWin_nzyj5cx40ttqa!App", r"C:\Program Files\WindowsApps\AppleInc.AppleMusicWin_1.0_x64__nzyj5cx40ttqa\AppleMusic.exe"));
        assert!(matches_media_app("com.github.th-ch.youtube-music", r"C:\Users\khang\AppData\Local\Programs\youtube-music\YouTube Music.exe"));
        // Must NEVER match unrelated games or Discord
        assert!(!matches_media_app("Spotify.exe", r"D:\Games\fo4\32837\mojitodata\fczf.exe"));
        assert!(!matches_media_app("Spotify.exe", r"C:\Users\khang\AppData\Local\Discord\app-1.0.9275\Discord.exe"));
        assert!(!matches_media_app("Chrome", r"D:\Games\fo4\32837\mojitodata\fczf.exe"));
        assert!(!matches_media_app("Chrome", r"C:\Users\khang\AppData\Local\Discord\app-1.0.9275\Discord.exe"));
        assert!(!matches_media_app("308046B0AF4A39CB", r"D:\Games\fo4\32837\mojitodata\fczf.exe"));
    }
}
