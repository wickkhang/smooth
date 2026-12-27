//! The words of a song and when each line of them is sung.
use crate::search::encode;
use serde_json::Value;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// Seconds from the start.
    pub at: f64,
    /// Empty while nobody sings.
    pub text: String,
}
/// One recording of a song.
#[derive(Clone, Debug, PartialEq)]
pub struct Song {
    pub duration: f64,
    pub lines: Arc<[Line]>,
}

/// Seconds in `mm:ss`, `mm:ss.xx` or `mm:ss:xx`.
fn time(s: &str) -> Option<f64> {
    let (m, rest) = s.split_once(':')?;
    let m: u32 = m.trim().parse().ok()?;
    let s: f64 = rest.trim().replacen(':', ".", 1).parse().ok()?;
    (s.is_finite() && (0.0..60.0).contains(&s)).then_some(m as f64 * 60.0 + s)
}
/// Lines like `[01:02.50] words`, with several times in front if they are sung again.
pub fn parse(lrc: &str) -> Vec<Line> {
    let (mut out, mut offset) = (vec![], 0.0);
    for l in lrc.lines() {
        let (mut rest, mut times) = (l.trim(), vec![]);
        while let Some((tag, after)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
            if let Some(t) = time(tag) {
                times.push(t);
            } else if let Some(ms) = tag.strip_prefix("offset:").and_then(|o| o.trim().parse::<i32>().ok()) {
                offset = ms as f64 / 1000.0;
            } else {
                break;
            }
            rest = after.trim_start();
        }
        out.extend(times.into_iter().map(|at| Line { at, text: rest.trim().to_string() }));
    }
    // A positive offset means the words come sooner.
    out.iter_mut().for_each(|l| l.at = (l.at - offset).max(0.0));
    out.sort_by(|a, b| a.at.total_cmp(&b.at));
    out
}

/// The title without what shops and video sites add to it.
fn plain(title: &str) -> String {
    const WORDS: [&str; 8] = ["feat", "featuring", "ft", "audio", "áudio", "explicit", "4k", "hd"];
    const BEGINNINGS: [&str; 7] = ["official", "video", "vídeo", "clipe", "lyric", "remaster", "visuali"];
    let extra = |s: &str| s.to_lowercase().split(|c: char| !c.is_alphanumeric()).any(|w| WORDS.contains(&w) || BEGINNINGS.iter().any(|b| w.starts_with(b)));
    let mut t = title.trim().to_string();
    while let Some(open) = t.char_indices().filter(|c| matches!(c.1, '(' | '[')).map(|c| c.0).find(|i| extra(t[*i..].split([')', ']']).next().unwrap_or(""))) {
        let end = t[open..].find([')', ']']).map_or(t.len(), |e| open + e + 1);
        t.replace_range(open..end, "");
    }
    if let Some((song, more)) = t.rsplit_once(" - ") {
        if extra(more) {
            t = song.to_string();
        }
    }
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.is_empty() {
        title.trim().to_string()
    } else {
        t
    }
}
/// Where to ask for a song; `None` for what is hardly one.
pub fn address(title: &str, artist: &str, duration: f64) -> Option<String> {
    let artist = artist.trim().trim_end_matches(" - Topic").trim_end_matches("VEVO").trim();
    if title.trim().is_empty() || artist.is_empty() || duration > 0.0 && !(40.0..1200.0).contains(&duration) {
        return None;
    }
    // Video sites put the artist in front, and some channels leave out the spaces of the name. This goes before
    // anything else is cut away: "Video Games" behind it is the song.
    let name = |s: &str| s.split_whitespace().collect::<String>().to_lowercase();
    let (artist, title) = title.split_once(" - ").filter(|(a, _)| name(a) == name(artist)).unwrap_or((artist, title));
    Some(format!("https://lrclib.net/api/search?track_name={}&artist_name={}", encode(&plain(title)), encode(artist.trim())))
}
/// The recordings in an answer that say when each line is sung.
pub fn songs(json: &str) -> Vec<Song> {
    let v: Value = serde_json::from_str(json).unwrap_or_default();
    let song = |x: &Value| {
        let lines = parse(x["syncedLyrics"].as_str()?);
        (lines.len() > 1).then_some(Song { duration: x["duration"].as_f64()?, lines: lines.into() })
    };
    v.as_array().into_iter().flatten().filter_map(song).collect()
}
/// The recording that is as long as what is playing. In another one the words would come at the wrong time.
pub fn pick(songs: &[Song], duration: f64) -> Option<&Song> {
    let off = |s: &Song| (s.duration - duration).abs();
    songs.iter().filter(|s| duration > 0.0 && off(s) <= 3.0).min_by(|a, b| off(a).total_cmp(&off(b)))
}
/// The line at `t`, unless the first one is still to come.
pub fn line_at(lines: &[Line], t: f64) -> Option<usize> {
    lines.partition_point(|l| l.at <= t).checked_sub(1)
}

// Pure-Rust Spotify lyrics helpers: TTML, LyricsPlus v2, and LRC parsers,
// timestamp lookup, and provider JSON matching.
use serde::Deserialize;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WordSpan {
    pub text: String,
    pub start_ms: u64,
    pub end_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LyricMode {
    WordSynced(Vec<WordSpan>),
    LineSynced,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LyricLine {
    pub time_ms: i64,
    pub text: String,
    pub mode: LyricMode,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncedLyrics {
    pub lines: Vec<LyricLine>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ActiveLine<'a> {
    pub text: &'a str,
    pub start_ms: i64,
    pub end_ms: i64,
    pub now_ms: u64,
    pub mode: &'a LyricMode,
}

/// True for both Spotify desktop (`Spotify.exe`) and Microsoft Store (`SpotifyAB.SpotifyMusic_...`).
pub fn is_spotify(app_id: &str) -> bool {
    app_id.to_ascii_lowercase().contains("spotify")
}

/// True for dedicated music player apps (excludes browsers like Chrome/Edge playing Facebook, etc.).
pub fn is_music_app(app_id: &str) -> bool {
    let low = app_id.to_ascii_lowercase();
    const MUSIC_APPS: &[&str] = &[
        "spotify",
        "tidal",
        "foobar2000",
        "applemusic",
        "apple music",
        "musicbee",
        "aimp",
        "qobuz",
        "deezer",
        "amazonmusic",
        "amazon music",
        "soundcloud",
        "youtubemusic",
        "youtube music",
        "winamp",
        "clementine",
        "strawberry",
        "zunemusic",
        "dopamine",
        "itunes",
        "qqmusic",
        "cloudmusic",
        "kugou",
        "kuwo",
        "joox",
        "zingmp3",
        "nhaccuatui",
        "vlc",
    ];
    MUSIC_APPS.iter().any(|k| low.contains(k))
}

/// Normalize `(artist, title)` into a stable cache key.
pub fn normalize_key(artist: &str, title: &str) -> (String, String) {
    let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    (norm(artist), norm(title))
}

/// Seconds at the start of a track to show song info (title, artist, cover) before intro equalizer.
pub const INTRO_INFO_SECS: f64 = 3.0;
/// Seconds at the end of a track to switch back to song info before transitioning to the next track.
pub const OUTRO_INFO_SECS: f64 = 3.0;
/// Minimum intro instrumental duration after the 3s info window to show the intro equalizer.
const MIN_INTRO_EQ_MS: i64 = 1_500;
/// Minimum mid-song instrumental duration to show the expanded equalizer.
const MIN_INTERLUDE_MS: i64 = 3_000;
/// Minimum outro instrumental duration before the 3s outro info window to show the outro equalizer.
const MIN_OUTRO_EQ_MS: i64 = 2_000;
/// Extra settle delay after an empty lyric marker before expanding the equalizer.
const INTERLUDE_DELAY_MS: i64 = 0;
/// How long after a line's `end` timestamp (TTML / LyricsPlus) to keep the lyric before clearing for a break.
const LINE_END_HOLD_MS: i64 = 1_500;
/// Minimum gap after a line's `end` before inserting an instrumental-break marker.
const MIN_BREAK_GAP_MS: i64 = 3_500;

impl SyncedLyrics {
    /// True if at least one non-empty line has word-by-word timestamps.
    pub fn is_word_synced(&self) -> bool {
        self.lines.iter().any(|l| matches!(&l.mode, LyricMode::WordSynced(w) if !w.is_empty()))
    }

    /// Active lyric line text at `pos_secs`.
    pub fn line_at(&self, pos_secs: f64) -> Option<&str> {
        self.active_at(pos_secs).map(|a| a.text)
    }

    /// Active lyric line with timing and `WordSynced` / `LineSynced` mode.
    pub fn active_at(&self, pos_secs: f64) -> Option<ActiveLine<'_>> {
        let pos_ms = (pos_secs * 1000.0).round() as i64;
        let idx = self.lines.partition_point(|l| l.time_ms <= pos_ms);
        if idx == 0 {
            return None;
        }
        let cur = &self.lines[idx - 1];
        if cur.text.is_empty() {
            return None;
        }
        let end_ms = if idx < self.lines.len() {
            self.lines[idx].time_ms.max(cur.time_ms + 400)
        } else {
            cur.time_ms + 3500
        };
        Some(ActiveLine {
            text: cur.text.as_str(),
            start_ms: cur.time_ms,
            end_ms,
            now_ms: pos_ms.max(0) as u64,
            mode: &cur.mode,
        })
    }

    /// Milliseconds until the next timestamp transition after `pos_secs`.
    pub fn next_change_ms(&self, pos_secs: f64) -> Option<u64> {
        let pos_ms = (pos_secs * 1000.0).round() as i64;
        let idx = self.lines.partition_point(|l| l.time_ms <= pos_ms);
        if idx < self.lines.len() {
            Some((self.lines[idx].time_ms - pos_ms).max(1) as u64)
        } else {
            None
        }
    }

    /// Timestamp (ms) of the first non-empty lyric line, if any.
    pub fn first_lyric_ms(&self) -> Option<i64> {
        self.lines.iter().find(|l| !l.text.is_empty()).map(|l| l.time_ms)
    }

    /// True after at least one lyric line has already been sung (i.e. past the song intro).
    pub fn past_intro(&self, pos_secs: f64) -> bool {
        let pos_ms = (pos_secs * 1000.0).round() as i64;
        self.lines.iter().any(|l| !l.text.is_empty() && l.time_ms <= pos_ms)
    }

    /// True when the pill should switch back to song info (title, artist, cover) during the outro:
    /// in the last `OUTRO_INFO_SECS` (3s) when no lyric is actively being sung, or immediately after
    /// the final lyric finishes if the remaining outro before the 3s window is too short for the equalizer.
    pub fn is_outro_info_at(&self, raw_pos_secs: f64, pos_secs: f64, track_duration_secs: f64) -> bool {
        if track_duration_secs <= 1.0 {
            return false;
        }
        let pos_ms = (pos_secs * 1000.0).round() as i64;
        let idx = self.lines.partition_point(|l| l.time_ms <= pos_ms);
        if idx == 0 {
            return false;
        }
        let cur = &self.lines[idx - 1];
        if !cur.text.is_empty() {
            return false;
        }
        let Some(prev) = self.lines[..idx - 1].iter().rev().find(|l| !l.text.is_empty()) else {
            return false;
        };
        if self.lines[idx..].iter().any(|l| !l.text.is_empty()) {
            return false;
        }
        let remaining_secs = (track_duration_secs - raw_pos_secs).max(0.0);
        if remaining_secs <= OUTRO_INFO_SECS {
            return true;
        }
        let gap_start = cur.time_ms.max(prev.time_ms);
        let outro_eq_end_ms = ((track_duration_secs - OUTRO_INFO_SECS).max(0.0) * 1000.0).round() as i64;
        outro_eq_end_ms - gap_start < MIN_OUTRO_EQ_MS
    }

    /// True when `pos_secs` should show the expanded equalizer:
    /// - Intro instrumental: after the first `INTRO_INFO_SECS` (3s) up until Verse 1 (when at least 1.5s remains).
    /// - Mid-song instrumental break: after lyrics stop + settle delay (when gap >= 3s).
    /// - Outro instrumental: after the final lyric + settle delay until `OUTRO_INFO_SECS` (3s) remain
    ///   (when at least 2s of outro equalizer is available).
    pub fn is_interlude_at(&self, raw_pos_secs: f64, pos_secs: f64, track_duration_secs: f64) -> bool {
        if raw_pos_secs < INTRO_INFO_SECS {
            return false;
        }
        if track_duration_secs > 1.0 && track_duration_secs - raw_pos_secs <= OUTRO_INFO_SECS {
            return false;
        }
        let pos_ms = (pos_secs * 1000.0).round() as i64;
        let idx = self.lines.partition_point(|l| l.time_ms <= pos_ms);

        // Intro instrumental: before the first non-empty lyric line.
        let prev = if idx > 0 { self.lines[..idx].iter().rev().find(|l| !l.text.is_empty()) } else { None };
        if prev.is_none() {
            let Some(first_ms) = self.first_lyric_ms() else {
                return false;
            };
            let intro_eq_start_ms = ((INTRO_INFO_SECS + (pos_secs - raw_pos_secs)).max(0.0) * 1000.0).round() as i64;
            return first_ms - intro_eq_start_ms >= MIN_INTRO_EQ_MS;
        }

        let cur = &self.lines[idx - 1];
        if !cur.text.is_empty() {
            return false;
        }
        let prev = prev.unwrap();
        let gap_start = cur.time_ms.max(prev.time_ms);
        if pos_ms - gap_start < INTERLUDE_DELAY_MS {
            return false;
        }
        if let Some(next) = self.lines[idx..].iter().find(|l| !l.text.is_empty()) {
            next.time_ms - gap_start >= MIN_INTERLUDE_MS
        } else if track_duration_secs > 1.0 {
            let outro_eq_end_ms = ((track_duration_secs - OUTRO_INFO_SECS).max(0.0) * 1000.0).round() as i64;
            outro_eq_end_ms - gap_start >= MIN_OUTRO_EQ_MS
        } else {
            false
        }
    }

    /// Milliseconds until the next state transition (lyric timestamp, interlude settle delay,
    /// 3s intro boundary, or 3s outro boundary).
    pub fn next_boundary_ms(&self, raw_pos_secs: f64, pos_secs: f64, track_duration_secs: f64) -> Option<u64> {
        let mut best = self.next_change_ms(pos_secs);
        let mut consider = |ms: i64| {
            if ms > 0 {
                let u = ms as u64;
                best = Some(best.map_or(u, |b| b.min(u)));
            }
        };

        // Wake up right at the 3s intro -> equalizer boundary.
        if raw_pos_secs < INTRO_INFO_SECS {
            consider(((INTRO_INFO_SECS - raw_pos_secs) * 1000.0).ceil() as i64);
        }

        // Wake up right at the (duration - 3s) equalizer -> outro song info boundary.
        if track_duration_secs > OUTRO_INFO_SECS && raw_pos_secs < track_duration_secs - OUTRO_INFO_SECS {
            consider(((track_duration_secs - OUTRO_INFO_SECS - raw_pos_secs) * 1000.0).ceil() as i64);
        }

        // Wake up right after the post-lyric settle delay when inside an empty-line gap.
        let pos_ms = (pos_secs * 1000.0).round() as i64;
        let idx = self.lines.partition_point(|l| l.time_ms <= pos_ms);
        if idx > 0 {
            let cur = &self.lines[idx - 1];
            if cur.text.is_empty() {
                if let Some(prev) = self.lines[..idx - 1].iter().rev().find(|l| !l.text.is_empty()) {
                    let settle_at = cur.time_ms.max(prev.time_ms) + INTERLUDE_DELAY_MS;
                    if settle_at > pos_ms {
                        consider(settle_at - pos_ms);
                    }
                }
            }
        }

        best
    }
}

// --- TTML Parser (shared by Better Lyrics, lrc.red, and Unison) ---

/// Parse a TTML timestamp: `HH:MM:SS.mmm`, `MM:SS.mmm`, `SS.mmm`, `SS.xx`, or `SS`.
pub fn parse_ttml_time(raw: &str) -> Option<u64> {
    let s = raw.trim().trim_end_matches('s');
    if s.is_empty() {
        return None;
    }
    let parts: Vec<&str> = s.split(':').collect();
    let (hours, mins, sec_part) = match parts.as_slice() {
        [sec] => (0u64, 0u64, *sec),
        [m, sec] => (0u64, m.parse::<u64>().ok()?, *sec),
        [h, m, sec] => (h.parse::<u64>().ok()?, m.parse::<u64>().ok()?, *sec),
        _ => return None,
    };
    let (secs_s, frac_s) = match sec_part.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (sec_part, None),
    };
    let secs: u64 = secs_s.parse().ok()?;
    let frac_ms: u64 = match frac_s {
        None | Some("") => 0,
        Some(f) if !f.bytes().all(|b| b.is_ascii_digit()) => return None,
        Some(f) => match f.len() {
            1 => f.parse::<u64>().ok()? * 100,
            2 => f.parse::<u64>().ok()? * 10,
            3 => f.parse::<u64>().ok()?,
            _ => f[..3].parse::<u64>().ok()?,
        },
    };
    Some(hours * 3_600_000 + mins * 60_000 + secs * 1_000 + frac_ms)
}

fn unescape_xml(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let Some(semi) = after.find(';') else {
            out.push('&');
            rest = after;
            continue;
        };
        let ent = &after[..semi];
        match ent {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                if let Some(ch) = u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32) {
                    out.push(ch);
                }
            }
            _ if ent.starts_with('#') => {
                if let Some(ch) = ent[1..].parse::<u32>().ok().and_then(char::from_u32) {
                    out.push(ch);
                }
            }
            _ => {
                out.push('&');
                out.push_str(ent);
                out.push(';');
            }
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    out
}

fn xml_attr<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    let bytes = attrs.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' && bytes[i] != b'/' {
            i += 1;
        }
        let key = &attrs[start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let quote = bytes[i];
        if quote != b'"' && quote != b'\'' {
            continue;
        }
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        let val = &attrs[val_start..i];
        if i < bytes.len() {
            i += 1;
        }
        if key == name {
            return Some(val);
        }
    }
    None
}

fn skip_span_role(attrs: &str) -> bool {
    xml_attr(attrs, "ttm:role")
        .or_else(|| xml_attr(attrs, "role"))
        .is_some_and(|r| matches!(r, "x-translation" | "x-roman" | "x-bg"))
}

/// Parse TTML XML into `SyncedLyrics` (`WordSynced` if `<span begin/end>` exist, else `LineSynced`).
/// Preserves inter-`<span>` whitespace and inserts instrumental break markers for long gaps.
pub fn parse_ttml(xml: &str) -> SyncedLyrics {
    let mut raw_lines: Vec<(i64, Option<i64>, LyricLine)> = Vec::new();
    let mut rest = xml;

    while let Some(p_start) = find_open_tag(rest, "p") {
        let after_p = &rest[p_start..];
        let Some(tag_end) = after_p.find('>') else { break };
        let open_tag = &after_p[..tag_end];
        if open_tag.ends_with('/') {
            rest = &after_p[tag_end + 1..];
            continue;
        }
        let attrs = &open_tag[2..];
        let inner_start = &after_p[tag_end + 1..];
        let Some(p_close) = inner_start.find("</p>") else { break };
        let inner = &inner_start[..p_close];
        rest = &inner_start[p_close + 4..];

        let Some(p_begin) = xml_attr(attrs, "begin").and_then(parse_ttml_time) else { continue };
        let p_end = xml_attr(attrs, "end").and_then(parse_ttml_time);

        let (words, plain) = parse_p_inner(inner, p_end);
        if !words.is_empty() {
            let full: String = words.iter().map(|w| w.text.as_str()).collect();
            if !full.trim().is_empty() {
                raw_lines.push((
                    p_begin as i64,
                    p_end.map(|e| e as i64),
                    LyricLine { time_ms: p_begin as i64, text: full, mode: LyricMode::WordSynced(words) },
                ));
            }
        } else {
            let text = plain.trim().to_string();
            if !text.is_empty() {
                raw_lines.push((
                    p_begin as i64,
                    p_end.map(|e| e as i64),
                    LyricLine { time_ms: p_begin as i64, text, mode: LyricMode::LineSynced },
                ));
            }
        }
    }

    raw_lines.sort_by_key(|(t, _, _)| *t);

    // Insert empty instrumental-break lines when there is a >3.5s gap after a line's `end`.
    let mut lines: Vec<LyricLine> = Vec::with_capacity(raw_lines.len());
    for i in 0..raw_lines.len() {
        let (_, end_ms, line) = raw_lines[i].clone();
        lines.push(line);
        if let Some(end) = end_ms {
            let next_start = raw_lines.get(i + 1).map(|(t, _, _)| *t);
            if next_start.is_none_or(|ns| ns - end > MIN_BREAK_GAP_MS) {
                lines.push(LyricLine {
                    time_ms: end + LINE_END_HOLD_MS,
                    text: String::new(),
                    mode: LyricMode::LineSynced,
                });
            }
        }
    }

    SyncedLyrics { lines }
}

fn find_open_tag(haystack: &str, name: &str) -> Option<usize> {
    let needle = format!("<{name}");
    let bytes = haystack.as_bytes();
    let mut offset = 0;
    while let Some(pos) = haystack[offset..].find(&needle) {
        let idx = offset + pos;
        let after = idx + needle.len();
        if after < bytes.len() && (bytes[after].is_ascii_whitespace() || bytes[after] == b'>' || bytes[after] == b'/') {
            return Some(idx);
        }
        offset = after;
    }
    None
}

fn parse_p_inner(inner: &str, p_end: Option<u64>) -> (Vec<WordSpan>, String) {
    let mut words: Vec<WordSpan> = Vec::new();
    let mut plain = String::new();
    let mut rest = inner;
    let mut skip_depth: usize = 0;

    while !rest.is_empty() {
        if let Some(lt) = rest.find('<') {
            if skip_depth == 0 && lt > 0 {
                let text = unescape_xml(&rest[..lt]);
                // Preserve inter-span whitespace by attaching it to the preceding word span.
                if !words.is_empty() && text.chars().all(|c| c.is_whitespace()) {
                    if !words.last().unwrap().text.ends_with(' ') {
                        words.last_mut().unwrap().text.push(' ');
                    }
                }
                plain.push_str(&text);
            }
            let tag_rest = &rest[lt..];
            let Some(gt) = tag_rest.find('>') else { break };
            let tag = &tag_rest[1..gt];
            rest = &tag_rest[gt + 1..];

            if tag.starts_with('/') {
                if skip_depth > 0 {
                    skip_depth -= 1;
                }
                continue;
            }
            let self_closing = tag.ends_with('/');
            let tag_body = tag.trim_end_matches('/');
            let (tag_name, attrs) = match tag_body.find(|c: char| c.is_ascii_whitespace()) {
                Some(i) => (&tag_body[..i], &tag_body[i..]),
                None => (tag_body, ""),
            };
            if skip_depth > 0 {
                if !self_closing {
                    skip_depth += 1;
                }
                continue;
            }
            if tag_name == "span" {
                if skip_span_role(attrs) {
                    if !self_closing {
                        skip_depth = 1;
                    }
                    continue;
                }
                if !self_closing {
                    if let Some(s_begin) = xml_attr(attrs, "begin").and_then(parse_ttml_time) {
                        let s_end = xml_attr(attrs, "end").and_then(parse_ttml_time).or(p_end).unwrap_or(s_begin + 300);
                        if let Some(end_span) = rest.find("</span>") {
                            let span_text = unescape_xml(&rest[..end_span]);
                            rest = &rest[end_span + 7..];
                            if !span_text.is_empty() {
                                words.push(WordSpan {
                                    text: span_text,
                                    start_ms: s_begin,
                                    end_ms: s_end.max(s_begin + 1),
                                });
                            }
                            continue;
                        }
                    }
                }
            }
        } else {
            if skip_depth == 0 {
                plain.push_str(&unescape_xml(rest));
            }
            break;
        }
    }

    (words, plain)
}

// --- Provider JSON Wrappers ---

#[derive(Deserialize)]
struct BetterLyricsResp {
    ttml: Option<String>,
}

/// Parse Better Lyrics JSON (`{"ttml": "..."}`).
pub fn parse_betterlyrics(json: &str) -> Option<SyncedLyrics> {
    let resp: BetterLyricsResp = serde_json::from_str(json).ok()?;
    let ttml = resp.ttml.as_deref()?.trim();
    if ttml.is_empty() {
        return None;
    }
    let parsed = parse_ttml(ttml);
    (!parsed.lines.is_empty()).then_some(parsed)
}

#[derive(Deserialize)]
struct UnisonResp {
    success: Option<bool>,
    data: Option<UnisonData>,
}
#[derive(Deserialize)]
struct UnisonData {
    lyrics: Option<String>,
}

/// Parse Unison JSON (`{"success": true, "data": {"lyrics": "<tt ...>"}}`).
pub fn parse_unison(json: &str) -> Option<SyncedLyrics> {
    let resp: UnisonResp = serde_json::from_str(json).ok()?;
    if resp.success == Some(false) {
        return None;
    }
    let raw = resp.data?.lyrics?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = if trimmed.starts_with('<') { parse_ttml(trimmed) } else { parse_lrc(trimmed) };
    (!parsed.lines.is_empty()).then_some(parsed)
}

#[derive(Deserialize)]
struct LrcRedResp {
    hits: Option<Vec<LrcRedHit>>,
}
#[derive(Deserialize)]
struct LrcRedHit {
    isrc: String,
    title: String,
    artist: String,
    duration: Option<f64>,
}

/// Pick the best matching ISRC from `lrc.red/match.json`.
pub fn pick_lrcred_isrc(json: &str, artist: &str, title: &str, duration_secs: f64) -> Option<String> {
    let resp: LrcRedResp = serde_json::from_str(json).ok()?;
    let hits = resp.hits?;
    let (want_artist, want_title) = normalize_key(artist, title);
    let mut best: Option<(i32, String)> = None;
    for h in hits {
        let (ha, ht) = normalize_key(&h.artist, &h.title);
        let title_score = if ht == want_title {
            50
        } else if ht.contains(&want_title) || want_title.contains(&ht) {
            30
        } else {
            0
        };
        if title_score == 0 {
            continue;
        }
        let artist_score = if want_artist.is_empty() {
            20
        } else if ha == want_artist {
            40
        } else if ha.contains(&want_artist) || want_artist.contains(&ha) {
            25
        } else {
            0
        };
        if !want_artist.is_empty() && artist_score == 0 {
            continue;
        }
        let dur_score = match h.duration {
            Some(d) if duration_secs > 1.0 => {
                let diff = (d - duration_secs).abs();
                if diff <= 3.0 {
                    15
                } else if diff <= 6.0 {
                    5
                } else {
                    -15
                }
            }
            _ => 0,
        };
        let total = title_score + artist_score + dur_score;
        if best.as_ref().is_none_or(|(b, _)| total > *b) {
            best = Some((total, h.isrc));
        }
    }
    best.map(|(_, isrc)| isrc)
}

#[derive(Deserialize)]
struct LyricsPlusResp {
    lyrics: Option<Vec<LyricsPlusLine>>,
}
#[derive(Deserialize)]
struct LyricsPlusLine {
    time: Option<i64>,
    duration: Option<i64>,
    text: Option<String>,
    syllabus: Option<Vec<LyricsPlusWord>>,
}
#[derive(Deserialize)]
struct LyricsPlusWord {
    time: u64,
    duration: u64,
    text: String,
}

/// Parse LyricsPlus v2 JSON (`lyrics[].syllabus[]` -> `WordSynced`, else `LineSynced`).
pub fn parse_lyricsplus_v2(json: &str) -> Option<SyncedLyrics> {
    let resp: LyricsPlusResp = serde_json::from_str(json).ok()?;
    let raw_items = resp.lyrics?;
    let mut raw_lines: Vec<(i64, Option<i64>, LyricLine)> = Vec::new();
    for item in raw_items {
        let Some(time) = item.time else { continue };
        let end = item.duration.map(|d| time + d.max(0));
        let words: Vec<WordSpan> = item
            .syllabus
            .unwrap_or_default()
            .into_iter()
            .filter(|w| !w.text.is_empty())
            .map(|w| WordSpan {
                text: w.text,
                start_ms: w.time,
                end_ms: w.time.saturating_add(w.duration.max(1)),
            })
            .collect();
        if !words.is_empty() {
            let text: String = words.iter().map(|w| w.text.as_str()).collect();
            if !text.trim().is_empty() {
                raw_lines.push((time, end, LyricLine { time_ms: time.max(0), text, mode: LyricMode::WordSynced(words) }));
            }
        } else if let Some(t) = item.text.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
            raw_lines.push((time, end, LyricLine { time_ms: time.max(0), text: t, mode: LyricMode::LineSynced }));
        }
    }
    raw_lines.sort_by_key(|(t, _, _)| *t);
    let mut lines = Vec::with_capacity(raw_lines.len());
    for i in 0..raw_lines.len() {
        let (_, end_ms, line) = raw_lines[i].clone();
        lines.push(line);
        if let Some(end) = end_ms {
            let next_start = raw_lines.get(i + 1).map(|(t, _, _)| *t);
            if next_start.is_none_or(|ns| ns - end > MIN_BREAK_GAP_MS) {
                lines.push(LyricLine { time_ms: end + LINE_END_HOLD_MS, text: String::new(), mode: LyricMode::LineSynced });
            }
        }
    }
    (!lines.is_empty()).then_some(SyncedLyrics { lines })
}

// --- LRC Parser & LRCLIB Fallback ---

/// Parse an `.lrc` string into sorted `LineSynced` lyrics.
pub fn parse_lrc(raw: &str) -> SyncedLyrics {
    let mut offset_ms: i64 = 0;
    let mut entries: Vec<(i64, String)> = Vec::new();

    for line in raw.lines() {
        let mut rest = line.trim();
        if rest.is_empty() {
            continue;
        }
        let mut times: Vec<i64> = Vec::new();
        while rest.starts_with('[') {
            let Some(close) = rest.find(']') else { break };
            let tag = &rest[1..close];
            if let Some(ms) = parse_lrc_timestamp(tag) {
                times.push(ms);
                rest = &rest[close + 1..];
            } else {
                if let Some(val) = tag.strip_prefix("offset:").or_else(|| tag.strip_prefix("OFFSET:")) {
                    if let Ok(parsed) = val.trim().parse::<i64>() {
                        offset_ms = parsed;
                    }
                }
                rest = &rest[close + 1..];
            }
        }
        if times.is_empty() {
            continue;
        }
        let text = rest.trim().to_string();
        for ts in times {
            entries.push((ts, text.clone()));
        }
    }

    let mut lines: Vec<LyricLine> = entries
        .into_iter()
        .map(|(ts, text)| LyricLine {
            time_ms: (ts - offset_ms).max(0),
            text,
            mode: LyricMode::LineSynced,
        })
        .collect();
    lines.sort_by_key(|l| l.time_ms);
    SyncedLyrics { lines }
}

fn parse_lrc_timestamp(tag: &str) -> Option<i64> {
    let tag = tag.trim();
    let colon = tag.find(':')?;
    let mins: i64 = tag[..colon].parse().ok()?;
    if mins < 0 {
        return None;
    }
    let after = &tag[colon + 1..];
    let (secs_str, frac_str) = match after.find(['.', ':']) {
        Some(i) => (&after[..i], Some(&after[i + 1..])),
        None => (after, None),
    };
    let secs: i64 = secs_str.parse().ok()?;
    if !(0..60).contains(&secs) {
        return None;
    }
    let frac_ms: i64 = match frac_str {
        None | Some("") => 0,
        Some(f) if !f.bytes().all(|b| b.is_ascii_digit()) => return None,
        Some(f) => match f.len() {
            1 => f.parse::<i64>().ok()? * 100,
            2 => f.parse::<i64>().ok()? * 10,
            3 => f.parse::<i64>().ok()?,
            _ => f[..3].parse::<i64>().ok()?,
        },
    };
    Some(mins * 60_000 + secs * 1_000 + frac_ms)
}

#[derive(Deserialize)]
struct LrcLibItem {
    #[serde(rename = "syncedLyrics")]
    synced_lyrics: Option<String>,
    duration: Option<f64>,
}

/// Parse a single `/api/get` response from LRCLIB.
pub fn parse_lrclib_get(json: &str) -> Option<SyncedLyrics> {
    let item: LrcLibItem = serde_json::from_str(json).ok()?;
    let raw = item.synced_lyrics.as_deref()?.trim();
    if raw.is_empty() {
        return None;
    }
    let parsed = parse_lrc(raw);
    (!parsed.lines.is_empty()).then_some(parsed)
}

/// Parse an `/api/search` array response from LRCLIB, preferring the closest duration match.
pub fn parse_lrclib_search(json: &str, duration_secs: f64) -> Option<SyncedLyrics> {
    let items: Vec<LrcLibItem> = serde_json::from_str(json).ok()?;
    let candidates: Vec<&LrcLibItem> = items
        .iter()
        .filter(|i| i.synced_lyrics.as_deref().is_some_and(|s| !s.trim().is_empty()))
        .collect();
    if candidates.is_empty() {
        return None;
    }
    let chosen = if duration_secs > 0.0 {
        candidates
            .iter()
            .filter_map(|i| {
                let d = i.duration?;
                let diff = (d - duration_secs).abs();
                (diff <= 5.0).then_some((diff, *i))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, i)| i)
            .unwrap_or(candidates[0])
    } else {
        candidates[0]
    };
    let parsed = parse_lrc(chosen.synced_lyrics.as_deref()?);
    (!parsed.lines.is_empty()).then_some(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_lines_in_order() {
        let l = parse("[ar:Somebody]\n[00:12.50] First\n[01:02.00][00:30:25] Again \n[00:20.00]\nno time\n[99] [00:61.0] odd\n[00:01.5");
        let want = [(12.5, "First"), (20.0, ""), (30.25, "Again"), (62.0, "Again")];
        assert_eq!(l, want.map(|(at, text)| Line { at, text: text.into() }));
        assert_eq!(parse("[offset:500]\n[00:02.00]a\n[00:00.10]b").iter().map(|l| l.at).collect::<Vec<_>>(), [0.0, 1.5]);
        assert_eq!([0.0, 12.5, 29.0, 500.0].map(|t| line_at(&l, t)), [None, Some(0), Some(1), Some(3)]);
    }
    #[test]
    fn asks_for_the_song_itself() {
        for (title, want) in [
            ("Song (feat. Other) [Official Video]", "Song"),
            ("Song - 2011 Remaster", "Song"),
            ("Song (Part 2)", "Song (Part 2)"),
            ("Song - Live", "Song - Live"),
            ("Canção (Clipe Oficial", "Canção"),
            ("(Official Video)", "(Official Video)"),
            ("Song (Defeated)", "Song (Defeated)"),
            ("Song (Remastered 2009) [HD]", "Song"),
        ] {
            assert_eq!(plain(title), want);
        }
        assert_eq!(address("Band - A Song (Official Audio)", "Band - Topic", 200.0).unwrap(), "https://lrclib.net/api/search?track_name=A%20Song&artist_name=Band");
        // The words that are cut away can also be a part of the song.
        assert_eq!(address("A Band - Video Games (Official Video)", "A Band", 200.0).unwrap(), "https://lrclib.net/api/search?track_name=Video%20Games&artist_name=A%20Band");
        // Such channels are written without spaces.
        assert_eq!(address("A Band - Song", "ABandVEVO", 200.0).unwrap(), "https://lrclib.net/api/search?track_name=Song&artist_name=A%20Band");
        assert_eq!((address("Talk", "", 200.0), address("Talk", "Channel", 5000.0), address(" ", "x", 200.0)), (None, None, None));
    }
    #[test]
    fn takes_the_recording_of_the_same_length() {
        let s = songs(
            r#"[{"duration":200.0,"syncedLyrics":"[00:01.00]a\n[00:02.00]b"},{"duration":203.4,"syncedLyrics":"[00:03.00]c\n[00:04.00]d"},{"duration":201,"syncedLyrics":null},{"duration":201,"syncedLyrics":""}]"#,
        );
        assert_eq!(s.len(), 2);
        assert_eq!([199.0, 202.9, 210.0, 0.0].map(|d| pick(&s, d).map(|s| s.lines[0].text.as_str())), [Some("a"), Some("c"), None, None]);
        assert!(songs("<html>").is_empty());
    }

    #[test]
    fn ttml_word_and_line_parsing() {
        let xml = r#"<tt><body><div>
            <p begin="27.395" end="28.960"><span begin="27.395" end="27.549">I</span> <span begin="27.549" end="27.740">been</span> <span begin="27.740" end="28.960">call&apos;d</span><span ttm:role="x-translation">ignored</span></p>
            <p begin="01:02.50" end="01:04.00">Plain line</p>
        </div></body></tt>"#;
        let l = parse_ttml(xml);
        assert!(l.is_word_synced());
        assert_eq!(l.lines[0].text, "I been call'd");
        match &l.lines[0].mode {
            LyricMode::WordSynced(w) => {
                assert_eq!(w.len(), 3);
                assert_eq!(w[0], WordSpan { text: "I ".into(), start_ms: 27395, end_ms: 27549 });
                assert_eq!(w[2], WordSpan { text: "call'd".into(), start_ms: 27740, end_ms: 28960 });
            }
            LyricMode::LineSynced => panic!("expected WordSynced"),
        }
        // Instrumental break inserted after 28960 because next line is at 62500.
        assert_eq!(l.line_at(35.0), None);
        assert_eq!(l.line_at(62.6), Some("Plain line"));
    }

    #[test]
    fn ttml_time_formats() {
        assert_eq!(parse_ttml_time("27.395"), Some(27395));
        assert_eq!(parse_ttml_time("01:02.50"), Some(62500));
        assert_eq!(parse_ttml_time("01:02:03.456"), Some(3723456));
    }

    #[test]
    fn lyricsplus_v2_and_lrcred_matching() {
        let lp = r#"{"type":"Word","lyrics":[{"time":1000,"duration":1500,"text":"Hi there","syllabus":[{"time":1000,"duration":500,"text":"Hi "},{"time":1500,"duration":1000,"text":"there"}]}]}"#;
        let parsed = parse_lyricsplus_v2(lp).unwrap();
        assert!(parsed.is_word_synced());
        assert_eq!(parsed.line_at(1.2), Some("Hi there"));

        let lr = r#"{"hits":[{"isrc":"USUG11904206","title":"Blinding Lights","artist":"The Weeknd","duration":200.046}]}"#;
        assert_eq!(pick_lrcred_isrc(lr, "The Weeknd", "Blinding Lights", 200.0), Some("USUG11904206".into()));
    }

    #[test]
    fn interlude_intro_outro_and_edge_cases() {
        let raw = "[00:10.00]First\n[00:12.00]\n[00:13.80]Second\n[00:20.00]\n[00:32.00]Chorus\n[00:40.00]\n";
        let l = parse_lrc(raw);
        // First 3s of intro -> Song Info (neither past_intro nor interlude)
        assert!(!l.past_intro(2.0));
        assert!(!l.is_interlude_at(2.0, 2.0, 60.0));
        assert!(!l.is_outro_info_at(2.0, 2.0, 60.0));
        // After 3s intro until Verse 1 (10s) -> intro equalizer
        assert!(!l.past_intro(5.0));
        assert!(l.is_interlude_at(5.0, 5.0, 60.0));
        // Short 1.8s pause between First and Second -> past_intro true, interlude false
        assert!(l.past_intro(12.8));
        assert!(!l.is_interlude_at(12.8, 12.8, 60.0));
        // Mid-song 12s break: enters interlude immediately without a 500ms gap
        assert!(l.is_interlude_at(20.2, 20.2, 60.0));
        assert!(l.is_interlude_at(20.6, 20.6, 60.0));
        assert!(l.is_interlude_at(24.0, 24.0, 60.0));
        // Singing again -> false
        assert!(!l.is_interlude_at(33.0, 33.0, 60.0));
        // Long outro (20s remaining): equalizer until last 3s, then Song Info
        assert!(l.is_interlude_at(42.0, 42.0, 60.0));
        assert!(!l.is_outro_info_at(42.0, 42.0, 60.0));
        assert!(!l.is_interlude_at(57.5, 57.5, 60.0));
        assert!(l.is_outro_info_at(57.5, 57.5, 60.0));
        // Short outro (4s remaining -> only 1s before 3s window < 2s) -> skip equalizer, straight to Song Info
        assert!(!l.is_interlude_at(41.0, 41.0, 44.0));
        assert!(l.is_outro_info_at(41.0, 41.0, 44.0));
        // Very short intro (Verse 1 at 3.8s -> only 0.8s after 3s) -> stay on Song Info, no flicker
        let short_intro = parse_lrc("[00:03.80]Quick verse\n[00:10.00]\n");
        assert!(!short_intro.is_interlude_at(3.2, 3.2, 30.0));
        // Very short track (< 6s) -> never show expanded equalizer
        assert!(!l.is_interlude_at(3.5, 3.5, 5.5));
        // Unknown duration (0s) -> intro equalizer still works, outro info stays false
        assert!(l.is_interlude_at(5.0, 5.0, 0.0));
        assert!(!l.is_outro_info_at(42.0, 42.0, 0.0));
    }

    #[test]
    fn lrc_parsing_and_lookup() {
        let raw = "[ar:Artist]\n[ti:Song]\n[offset:500]\n[00:01.00]First\n[00:05.250][00:10.00]Chorus\n[00:08.00]\n";
        let l = parse_lrc(raw);
        assert_eq!(l.lines.len(), 4);
        assert_eq!(l.line_at(0.5), Some("First"));
        assert_eq!(l.line_at(7.6), None);
        assert_eq!(l.line_at(9.5), Some("Chorus"));
    }
}
