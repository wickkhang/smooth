//! Background lyrics fetcher: Better Lyrics -> lrc.red -> LyricsPlus v2 -> Unison -> LRCLIB,
//! with in-memory caching, per-provider rate-limit cooldowns, stale-response cancellation,
//! and monitor refresh-rate helper.
use crate::Post;
use smooth_core::lyrics::{
    normalize_key, parse_betterlyrics, parse_lrclib_get, parse_lrclib_search, parse_lyricsplus_v2, parse_ttml, parse_unison, pick_lrcred_isrc, SyncedLyrics,
};
use smooth_core::search::encode;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use windows::core::*;
use windows::Win32::Graphics::Gdi::{EnumDisplaySettingsW, DEVMODEW, ENUM_CURRENT_SETTINGS};
use windows::Win32::Networking::WinHttp::*;

pub struct Req {
    pub gen: u64,
    pub artist: String,
    pub title: String,
    pub duration: f64,
}

const CACHE_MAX: usize = 256;
const LIMIT: usize = 1 << 20;
const USER_AGENT: &str = "smooth-custom-lyrics/0.1 (personal-use)";

/// Frame interval in milliseconds synced to the primary display's refresh rate (e.g. 7ms @ 144Hz, 16ms @ 60Hz).
pub fn frame_ms() -> u64 {
    static MS: OnceLock<u64> = OnceLock::new();
    *MS.get_or_init(|| unsafe {
        let mut dm = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
        if EnumDisplaySettingsW(None, ENUM_CURRENT_SETTINGS, &mut dm).as_bool() && dm.dmDisplayFrequency >= 30 {
            (1000 / dm.dmDisplayFrequency as u64).clamp(4, 16)
        } else {
            16
        }
    })
}

pub fn start(post: Post<(u64, Option<Arc<SyncedLyrics>>)>, latest_gen: Arc<AtomicU64>) -> Sender<Req> {
    let (tx, rx) = channel::<Req>();
    crate::util::thread("lyrics", move || {
        let mut cache: HashMap<(String, String), Option<Arc<SyncedLyrics>>> = HashMap::new();
        let mut cooldowns: HashMap<&'static str, Instant> = HashMap::new();
        while let Ok(mut req) = rx.recv() {
            while let Ok(newer) = rx.try_recv() {
                req = newer;
            }
            if req.gen != latest_gen.load(SeqCst) {
                continue;
            }
            let key = normalize_key(&req.artist, &req.title);
            if let Some(cached) = cache.get(&key) {
                post((req.gen, cached.clone()));
                continue;
            }
            match fetch_chain(&req, &latest_gen, &mut cooldowns) {
                Outcome::Found(provider, lyrics) => {
                    let kind = if lyrics.is_word_synced() { "WordSynced" } else { "LineSynced" };
                    eprintln!("[lyrics] {} - {} => {} ({})", req.artist, req.title, provider, kind);
                    let arc = Arc::new(lyrics);
                    if cache.len() >= CACHE_MAX {
                        cache.clear();
                    }
                    cache.insert(key, Some(arc.clone()));
                    if req.gen == latest_gen.load(SeqCst) {
                        post((req.gen, Some(arc)));
                    }
                }
                Outcome::NotFound => {
                    eprintln!("[lyrics] {} - {} => not found", req.artist, req.title);
                    if cache.len() >= CACHE_MAX {
                        cache.clear();
                    }
                    cache.insert(key, None);
                    if req.gen == latest_gen.load(SeqCst) {
                        post((req.gen, None));
                    }
                }
                Outcome::Error | Outcome::Stale => {}
            }
        }
    });
    tx
}

enum Outcome {
    Found(&'static str, SyncedLyrics),
    NotFound,
    Error,
    Stale,
}

fn cooled_down(cooldowns: &HashMap<&'static str, Instant>, name: &'static str) -> bool {
    cooldowns.get(name).is_some_and(|until| Instant::now() < *until)
}

fn record_cooldown(cooldowns: &mut HashMap<&'static str, Instant>, name: &'static str, err: HttpErr) {
    let secs = match err.status {
        429 | 401 | 403 => err.retry_after.unwrap_or(60).clamp(5, 300),
        503 => err.retry_after.unwrap_or(30).clamp(5, 180),
        _ => return,
    };
    cooldowns.insert(name, Instant::now() + Duration::from_secs(secs));
}

fn fetch_chain(req: &Req, latest_gen: &AtomicU64, cooldowns: &mut HashMap<&'static str, Instant>) -> Outcome {
    let mut best_line: Option<(&'static str, SyncedLyrics)> = None;
    let mut any_error = false;

    let providers: [(&'static str, fn(&Req, &AtomicU64, &mut HashMap<&'static str, Instant>) -> std::result::Result<Option<SyncedLyrics>, ()>); 4] = [
        ("betterlyrics", fetch_betterlyrics),
        ("lrc.red", fetch_lrcred),
        ("lyricsplus", fetch_lyricsplus),
        ("unison", fetch_unison),
    ];

    for (name, func) in providers {
        if req.gen != latest_gen.load(SeqCst) {
            return Outcome::Stale;
        }
        if cooled_down(cooldowns, name) {
            continue;
        }
        match func(req, latest_gen, cooldowns) {
            Ok(Some(lyrics)) => {
                if lyrics.is_word_synced() {
                    return Outcome::Found(name, lyrics);
                }
                if best_line.is_none() {
                    best_line = Some((name, lyrics));
                }
            }
            Ok(None) => {}
            Err(()) => any_error = true,
        }
    }

    if let Some((name, lyrics)) = best_line {
        return Outcome::Found(name, lyrics);
    }
    if req.gen != latest_gen.load(SeqCst) {
        return Outcome::Stale;
    }

    match fetch_lrclib(req, latest_gen) {
        Outcome::Found(name, lyrics) => Outcome::Found(name, lyrics),
        Outcome::Stale => Outcome::Stale,
        Outcome::NotFound => {
            if any_error {
                Outcome::Error
            } else {
                Outcome::NotFound
            }
        }
        Outcome::Error => Outcome::Error,
    }
}

fn fetch_betterlyrics(req: &Req, latest_gen: &AtomicU64, cooldowns: &mut HashMap<&'static str, Instant>) -> std::result::Result<Option<SyncedLyrics>, ()> {
    let (a, s) = (encode(&req.artist), encode(&req.title));
    let dur = if req.duration > 1.0 { format!("&d={}", req.duration.round() as u64) } else { String::new() };
    for host in ["api.betterlyrics.org", "lyrics-api.boidu.dev"] {
        if req.gen != latest_gen.load(SeqCst) {
            return Ok(None);
        }
        let url = format!("https://{host}/getLyrics?a={a}&s={s}{dur}");
        match http_get(&url) {
            Ok(body) => return Ok(parse_betterlyrics(&body)),
            Err(e) if e.status == 404 => return Ok(None),
            Err(e) if matches!(e.status, 401 | 403 | 429 | 503) => {
                record_cooldown(cooldowns, "betterlyrics", e);
                return Ok(None);
            }
            Err(_) => continue,
        }
    }
    Err(())
}

fn fetch_lrcred(req: &Req, latest_gen: &AtomicU64, cooldowns: &mut HashMap<&'static str, Instant>) -> std::result::Result<Option<SyncedLyrics>, ()> {
    let (a, s) = (encode(&req.artist), encode(&req.title));
    let mut url = format!("https://lrc.red/match.json?title={s}&artist={a}");
    if req.duration > 1.0 {
        url.push_str(&format!("&duration={}", req.duration.round() as u64));
    }
    let body = match http_get(&url) {
        Ok(b) => b,
        Err(e) if e.status == 404 => return Ok(None),
        Err(e) if matches!(e.status, 401 | 403 | 429 | 503) => {
            record_cooldown(cooldowns, "lrc.red", e);
            return Ok(None);
        }
        Err(_) => return Err(()),
    };
    let Some(isrc) = pick_lrcred_isrc(&body, &req.artist, &req.title, req.duration) else {
        return Ok(None);
    };
    if req.gen != latest_gen.load(SeqCst) {
        return Ok(None);
    }
    let ttml_url = format!("https://lrc.red/s/{}.ttml", encode(&isrc));
    match http_get(&ttml_url) {
        Ok(xml) => {
            let parsed = parse_ttml(&xml);
            Ok((!parsed.lines.is_empty()).then_some(parsed))
        }
        Err(e) if e.status == 404 => Ok(None),
        Err(e) if matches!(e.status, 401 | 403 | 429 | 503) => {
            record_cooldown(cooldowns, "lrc.red", e);
            Ok(None)
        }
        Err(_) => Err(()),
    }
}

fn fetch_lyricsplus(req: &Req, _latest_gen: &AtomicU64, cooldowns: &mut HashMap<&'static str, Instant>) -> std::result::Result<Option<SyncedLyrics>, ()> {
    let (a, s) = (encode(&req.artist), encode(&req.title));
    let mut url = format!("https://lyricsplus.binimum.org/v2/lyrics/get?title={s}&artist={a}");
    if req.duration > 1.0 {
        url.push_str(&format!("&duration={}", req.duration.round() as u64));
    }
    match http_get(&url) {
        Ok(body) => Ok(parse_lyricsplus_v2(&body)),
        Err(e) if e.status == 404 => Ok(None),
        Err(e) if matches!(e.status, 401 | 403 | 429 | 503) => {
            record_cooldown(cooldowns, "lyricsplus", e);
            Ok(None)
        }
        Err(_) => Err(()),
    }
}

fn fetch_unison(req: &Req, _latest_gen: &AtomicU64, cooldowns: &mut HashMap<&'static str, Instant>) -> std::result::Result<Option<SyncedLyrics>, ()> {
    let (a, s) = (encode(&req.artist), encode(&req.title));
    let mut url = format!("https://unison.betterlyrics.org/lyrics?song={s}&artist={a}");
    if req.duration > 1.0 {
        url.push_str(&format!("&duration={}", req.duration.round() as u64));
    }
    match http_get(&url) {
        Ok(body) => Ok(parse_unison(&body)),
        Err(e) if e.status == 404 => Ok(None),
        Err(e) if matches!(e.status, 401 | 403 | 429 | 503) => {
            record_cooldown(cooldowns, "unison", e);
            Ok(None)
        }
        Err(_) => Err(()),
    }
}

fn fetch_lrclib(req: &Req, latest_gen: &AtomicU64) -> Outcome {
    let (artist, title) = (encode(&req.artist), encode(&req.title));
    let mut url = format!("https://lrclib.net/api/get?artist_name={artist}&track_name={title}");
    if req.duration > 1.0 {
        url.push_str(&format!("&duration={}", req.duration.round() as u64));
    }
    match http_get(&url) {
        Ok(body) => {
            if let Some(parsed) = parse_lrclib_get(&body) {
                return Outcome::Found("lrclib", parsed);
            }
        }
        Err(e) if e.status == 404 => {}
        Err(_) => {}
    }
    if req.gen != latest_gen.load(SeqCst) {
        return Outcome::Stale;
    }
    let search_url = format!("https://lrclib.net/api/search?artist_name={artist}&track_name={title}");
    match http_get(&search_url) {
        Ok(body) => match parse_lrclib_search(&body, req.duration) {
            Some(parsed) => Outcome::Found("lrclib", parsed),
            None => Outcome::NotFound,
        },
        Err(e) if e.status == 404 => Outcome::NotFound,
        Err(_) => Outcome::Error,
    }
}

struct HttpErr {
    status: u32,
    retry_after: Option<u64>,
}

struct Handle(*mut c_void);
impl Handle {
    fn new(p: *mut c_void) -> Result<Handle> {
        if p.is_null() {
            Err(Error::from_thread())
        } else {
            Ok(Handle(p))
        }
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

fn http_get(url: &str) -> std::result::Result<String, HttpErr> {
    let net_err = || HttpErr { status: 0, retry_after: None };
    unsafe {
        let wide: Vec<u16> = url.encode_utf16().collect();
        let mut u = URL_COMPONENTS {
            dwStructSize: size_of::<URL_COMPONENTS>() as u32,
            dwHostNameLength: u32::MAX,
            dwUrlPathLength: u32::MAX,
            ..Default::default()
        };
        WinHttpCrackUrl(&wide, 0, &mut u).map_err(|_| net_err())?;
        if u.nScheme != WINHTTP_INTERNET_SCHEME_HTTPS {
            return Err(net_err());
        }
        let host = HSTRING::from_wide(std::slice::from_raw_parts(u.lpszHostName.0, u.dwHostNameLength as usize));
        let path = HSTRING::from_wide(std::slice::from_raw_parts(
            u.lpszUrlPath.0,
            wide.as_ptr_range().end.offset_from(u.lpszUrlPath.0) as usize,
        ));
        let agent = HSTRING::from(USER_AGENT);
        let s = Handle::new(WinHttpOpen(&agent, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, None, None, 0)).map_err(|_| net_err())?;
        WinHttpSetTimeouts(s.0, 3000, 4000, 3000, 4500).map_err(|_| net_err())?;
        let c = Handle::new(WinHttpConnect(s.0, &host, u.nPort, 0)).map_err(|_| net_err())?;
        let r = Handle::new(WinHttpOpenRequest(c.0, w!("GET"), &path, None, None, std::ptr::null(), WINHTTP_FLAG_SECURE)).map_err(|_| net_err())?;
        WinHttpSendRequest(r.0, None, None, 0, 0, 0).map_err(|_| net_err())?;
        WinHttpReceiveResponse(r.0, std::ptr::null_mut()).map_err(|_| net_err())?;
        let (mut code, mut n) = (0u32, 4u32);
        WinHttpQueryHeaders(
            r.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            None,
            Some(&mut code as *mut _ as _),
            &mut n,
            std::ptr::null_mut(),
        )
        .map_err(|_| net_err())?;
        if code != 200 {
            let mut ra = 0u32;
            let mut ra_len = 4u32;
            let retry_after = WinHttpQueryHeaders(
                r.0,
                WINHTTP_QUERY_RETRY_AFTER | WINHTTP_QUERY_FLAG_NUMBER,
                None,
                Some(&mut ra as *mut _ as _),
                &mut ra_len,
                std::ptr::null_mut(),
            )
            .ok()
            .map(|_| ra as u64);
            return Err(HttpErr { status: code, retry_after });
        }
        let mut out = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            let mut read = 0u32;
            WinHttpReadData(r.0, buf.as_mut_ptr() as _, buf.len() as u32, &mut read).map_err(|_| net_err())?;
            if read == 0 || out.len() > LIMIT {
                break;
            }
            out.extend_from_slice(&buf[..read as usize]);
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }
}
