//! `dumpsys media_session` (#3638, part of #2520): each session's package, tag, user, active flag,
//! playback state, position, speed, actions and metadata description, and which session is the
//! media button session; and what a transport key did to the session that handled it.
//!
//! API 30 prints bare numbers (`state=3`); API 33 and later print names (`PLAYING(3)`). The code
//! is authoritative either way. A line this parser doesn't know is ignored, so fields later
//! releases add don't break it. Values are what the session last reported, not what the speaker is
//! doing: `position_ms` is the position at `position_updated_at_ms` (the device's
//! `elapsedRealtime`), like `PlaybackState.getPosition()`. No I/O.
//!
//! Ported from AutoMobile's `MediaSessionDumpParser` and `MediaSessionController` at `70ee1eb20e`;
//! the captures in `testdata/media_session/` are its fixtures.

use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a fixed pattern")
}

/// `PlaybackState.STATE_*`. `Unknown` is a code this parser doesn't know.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackState {
    None,
    Stopped,
    Paused,
    Playing,
    FastForwarding,
    Rewinding,
    Buffering,
    Error,
    Connecting,
    SkippingToPrevious,
    SkippingToNext,
    SkippingToQueueItem,
    Unknown,
}

/// The transport keys `cmd media_session dispatch` takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DispatchKey {
    Play,
    Pause,
    PlayPause,
    Next,
    Previous,
    Stop,
    FastForward,
    Rewind,
}

impl DispatchKey {
    /// Every key, in the order `cmd media_session dispatch` is documented.
    pub const ALL: [DispatchKey; 8] = [
        DispatchKey::Play,
        DispatchKey::Pause,
        DispatchKey::PlayPause,
        DispatchKey::Next,
        DispatchKey::Previous,
        DispatchKey::Stop,
        DispatchKey::FastForward,
        DispatchKey::Rewind,
    ];

    /// The argument `cmd media_session dispatch` takes.
    pub fn name(self) -> &'static str {
        match self {
            DispatchKey::Play => "play",
            DispatchKey::Pause => "pause",
            DispatchKey::PlayPause => "play-pause",
            DispatchKey::Next => "next",
            DispatchKey::Previous => "previous",
            DispatchKey::Stop => "stop",
            DispatchKey::FastForward => "fast-forward",
            DispatchKey::Rewind => "rewind",
        }
    }
}

/// `PlaybackState.STATE_*` codes, indexed by code.
const STATES_BY_CODE: [PlaybackState; 12] = [
    PlaybackState::None,
    PlaybackState::Stopped,
    PlaybackState::Paused,
    PlaybackState::Playing,
    PlaybackState::FastForwarding,
    PlaybackState::Rewinding,
    PlaybackState::Buffering,
    PlaybackState::Error,
    PlaybackState::Connecting,
    PlaybackState::SkippingToPrevious,
    PlaybackState::SkippingToNext,
    PlaybackState::SkippingToQueueItem,
];

/// `PlaybackState.ACTION_*` (and `PlaybackStateCompat`, bits 18 to 21), indexed by bit. The
/// framework writes the bitmask as a decimal long.
const ACTIONS_BY_BIT: [&str; 23] = [
    "stop",
    "pause",
    "play",
    "rewind",
    "skip_to_previous",
    "skip_to_next",
    "fast_forward",
    "set_rating",
    "seek_to",
    "play_pause",
    "play_from_media_id",
    "play_from_search",
    "skip_to_queue_item",
    "play_from_uri",
    "prepare",
    "prepare_from_media_id",
    "prepare_from_search",
    "prepare_from_uri",
    "set_repeat_mode",
    "set_shuffle_mode_enabled",
    "set_captioning_enabled",
    "set_shuffle_mode",
    "set_playback_speed",
];

/// The state a `PlaybackState` code names; `Unknown` (also for a negative code) when it names none.
pub fn playback_state_for_code(code: i64) -> PlaybackState {
    usize::try_from(code).ok().and_then(|code| STATES_BY_CODE.get(code).copied()).unwrap_or(PlaybackState::Unknown)
}

/// The names of the `ACTION_*` bits set in a mask. Bits above 2^31 are read from a `u64`.
pub fn decode_playback_actions(mask: u64) -> Vec<&'static str> {
    ACTIONS_BY_BIT.iter().enumerate().filter(|(bit, _)| mask >> bit & 1 == 1).map(|(_, name)| *name).collect()
}

/// One `MediaSession`: its owning package, tag and Android user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Identity {
    pub package: String,
    pub tag: String,
    pub user_id: i64,
}

/// What the dump shows of `MediaMetadata`: its size and its `MediaDescription`. For metadata with
/// no display fields the description is the first three of title, artist and album, so `artist`
/// and `album` are positional and best effort. The duration isn't in the dump.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Metadata {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    /// The raw `description=` text, kept because a comma in a title makes the split ambiguous.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// How many metadata keys the app set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<i64>,
}

impl Metadata {
    fn is_empty(&self) -> bool {
        *self == Metadata::default()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Session {
    #[serde(flatten)]
    pub identity: Identity,
    /// `MediaSession.setActive`.
    pub active: bool,
    pub state: PlaybackState,
    /// The raw `PlaybackState` code; absent when the session never set a playback state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_code: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position_ms: Option<i64>,
    /// The device's `elapsedRealtime` when `position_ms` was reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position_updated_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<f64>,
    /// `PlaybackState.ACTION_*` names, lower case, from the actions bitmask.
    pub actions: Vec<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    /// The session hardware media keys (headset, Bluetooth, `dispatch`) go to.
    pub is_media_button_session: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Dump {
    pub sessions: Vec<Session>,
    /// The session that receives media button events now; `None` when the dump names none.
    pub media_button_session: Option<Identity>,
}

impl Dump {
    /// The session with this identity, if the dump lists it.
    pub fn find(&self, identity: &Identity) -> Option<&Session> {
        self.sessions.iter().find(|s| &s.identity == identity)
    }
}

/// `MediaSessionRecord.toString()`: `<package>/<tag> (userId=<n>)`.
fn parse_identity(text: &str) -> Option<Identity> {
    static IDENTITY: LazyLock<Regex> = LazyLock::new(|| re(r"([A-Za-z][\w.]*)/(.*) \(userId=(\d+)\)$"));
    let caps = IDENTITY.captures(text.trim())?;
    Some(Identity { package: caps[1].to_string(), tag: caps[2].to_string(), user_id: caps[3].parse().ok()? })
}

/// The first integer a pattern's first group captures.
fn int_field(text: &str, pattern: &Regex) -> Option<i64> {
    pattern.captures(text)?[1].parse().ok()
}

struct Playback {
    state: PlaybackState,
    state_code: Option<i64>,
    position_ms: Option<i64>,
    position_updated_at_ms: Option<i64>,
    speed: Option<f64>,
    actions: Vec<&'static str>,
}

const NO_PLAYBACK: Playback = Playback {
    state: PlaybackState::None,
    state_code: None,
    position_ms: None,
    position_updated_at_ms: None,
    speed: None,
    actions: Vec::new(),
};

/// `PlaybackState.toString()`. API 33 and later write `state=PLAYING(3)`, earlier releases the
/// bare code, `state=3`.
fn parse_playback(value: &str) -> Playback {
    static STATE: LazyLock<Regex> = LazyLock::new(|| re(r"\{state=(?:[A-Z_]+\()?(-?\d+)"));
    static POSITION: LazyLock<Regex> = LazyLock::new(|| re(r"[{,] position=(-?\d+)"));
    static UPDATED: LazyLock<Regex> = LazyLock::new(|| re(r"[{,] updated=(-?\d+)"));
    static SPEED: LazyLock<Regex> = LazyLock::new(|| re(r"[{,] speed=(-?[\d.]+(?:[eE]-?\d+)?)"));
    static ACTIONS: LazyLock<Regex> = LazyLock::new(|| re(r"[{,] actions=(\d+)"));
    let Some(code) = int_field(value, &STATE) else {
        return NO_PLAYBACK;
    };
    Playback {
        state: playback_state_for_code(code),
        state_code: Some(code),
        position_ms: int_field(value, &POSITION),
        position_updated_at_ms: int_field(value, &UPDATED),
        speed: SPEED.captures(value).and_then(|c| c[1].parse().ok()),
        actions: ACTIONS.captures(value).and_then(|c| c[1].parse().ok()).map(decode_playback_actions).unwrap_or_default(),
    }
}

fn nullable(part: &str) -> Option<String> {
    let part = part.trim();
    (!part.is_empty() && part != "null").then(|| part.to_string())
}

/// `metadata: size=<n>, description=<title>, <subtitle>, <description>` (older releases leave out
/// the space after the colon). The description is split only when it has exactly three fields,
/// since a comma in a title looks like the separator.
fn parse_metadata(value: &str) -> Option<Metadata> {
    static SIZE: LazyLock<Regex> = LazyLock::new(|| re(r"size=(\d+)"));
    if value.trim() == "null" {
        return None;
    }
    let description = value.find("description=").map(|at| &value[at + "description=".len()..]);
    let parts: Vec<&str> = description.map(|d| d.split(", ").collect()).unwrap_or_default();
    let mut metadata = Metadata::default();
    if parts.len() == 3 {
        metadata.title = nullable(parts[0]);
        metadata.artist = nullable(parts[1]);
        metadata.album = nullable(parts[2]);
    }
    metadata.description = description.filter(|d| nullable(d).is_some()).map(str::to_string);
    metadata.size = int_field(value, &SIZE);
    (!metadata.is_empty()).then_some(metadata)
}

struct Block {
    header: Identity,
    lines: Vec<String>,
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// Session records: a header line followed (past blank lines) by an `ownerPid=` line, and the more
/// deeply indented lines after it.
fn session_blocks(lines: &[&str]) -> Vec<Block> {
    static HEADER: LazyLock<Regex> = LazyLock::new(|| re(r"^(\s+)\S.* ([A-Za-z][\w.]*)/(.*) \(userId=(\d+)\)$"));
    let mut blocks: Vec<Block> = Vec::new();
    // The open block's index and its header's indent.
    let mut current: Option<(usize, usize)> = None;
    for (index, line) in lines.iter().enumerate() {
        let blank = line.trim().is_empty();
        let header = HEADER
            .captures(line)
            .filter(|_| lines[index + 1..].iter().find(|l| !l.trim().is_empty()).is_some_and(|l| l.trim().starts_with("ownerPid=")));
        if let Some(caps) = header {
            let Ok(user_id) = caps[4].parse() else {
                continue;
            };
            blocks.push(Block { header: Identity { package: caps[2].to_string(), tag: caps[3].to_string(), user_id }, lines: Vec::new() });
            current = Some((blocks.len() - 1, caps[1].len()));
        } else if let Some((block, indent)) = current {
            if blank {
                continue;
            }
            if indent_of(line) > indent {
                blocks[block].lines.push(line.trim().to_string());
            } else {
                current = None;
            }
        }
    }
    blocks
}

/// The first capture of a pattern over a block's lines.
fn field<'a>(lines: &'a [String], pattern: &Regex) -> Option<&'a str> {
    lines.iter().find_map(|l| pattern.captures(l).and_then(|c| c.get(1)).map(|m| &l[m.range()]))
}

fn to_session(block: Block, media_button: Option<&Identity>) -> Session {
    static PACKAGE: LazyLock<Regex> = LazyLock::new(|| re(r"^package=(\S+)$"));
    static ACTIVE: LazyLock<Regex> = LazyLock::new(|| re(r"^active=(\w+)$"));
    static STATE: LazyLock<Regex> = LazyLock::new(|| re(r"^state=(.*)$"));
    static METADATA: LazyLock<Regex> = LazyLock::new(|| re(r"^metadata:\s*(.*)$"));
    let mut identity = block.header;
    if let Some(package) = field(&block.lines, &PACKAGE) {
        identity.package = package.to_string();
    }
    let playback = field(&block.lines, &STATE).map_or(NO_PLAYBACK, parse_playback);
    let metadata = field(&block.lines, &METADATA).and_then(parse_metadata);
    Session {
        active: field(&block.lines, &ACTIVE) == Some("true"),
        state: playback.state,
        state_code: playback.state_code,
        position_ms: playback.position_ms,
        position_updated_at_ms: playback.position_updated_at_ms,
        speed: playback.speed,
        actions: playback.actions,
        metadata,
        is_media_button_session: media_button == Some(&identity),
        identity,
    }
}

/// Reads `dumpsys media_session`: each user record's `Media button session is ...` line and its
/// `Sessions Stack` of `MediaSessionRecord` dumps. Output with no session record (an error, a
/// release without the service) gives an empty dump.
pub fn parse(output: &str) -> Dump {
    static MEDIA_BUTTON: LazyLock<Regex> = LazyLock::new(|| re(r"Media button session is (.+)$"));
    let lines: Vec<&str> = output.lines().collect();
    let media_button_session = lines.iter().filter_map(|l| MEDIA_BUTTON.captures(l)).find_map(|c| parse_identity(&c[1]));
    let sessions = session_blocks(&lines).into_iter().map(|block| to_session(block, media_button_session.as_ref())).collect();
    Dump { sessions, media_button_session }
}

/// The key that puts a session back in the state it was in: playing gives `play`, paused `pause`,
/// stopped `stop`; any other state has none.
fn restoring_key(state: PlaybackState) -> Option<DispatchKey> {
    match state {
        PlaybackState::Playing => Some(DispatchKey::Play),
        PlaybackState::Paused => Some(DispatchKey::Pause),
        PlaybackState::Stopped => Some(DispatchKey::Stop),
        _ => None,
    }
}

/// What a dispatched key did to the session that handled it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DispatchOutcome {
    pub key: DispatchKey,
    /// The media button session the key went to; `None` when Android routed it to no session.
    pub handled_by: Option<Identity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_state: Option<PlaybackState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<PlaybackState>,
    pub state_changed: bool,
    /// The key that undoes the change, when the state changed and one can.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restore: Option<DispatchKey>,
}

/// Compares the handling session's state before the key with its state in `after`. `next` and
/// `previous` carry no undo key even when the player briefly reports a skipping or buffering
/// state: a transport key can't take a track change back.
pub fn dispatch_outcome(
    key: DispatchKey,
    handled_by: Option<&Identity>,
    previous_state: Option<PlaybackState>,
    after: &Dump,
) -> DispatchOutcome {
    let state = handled_by.and_then(|id| after.find(id)).map(|s| s.state);
    let state_changed = previous_state.is_some() && state != previous_state;
    let track_change = matches!(key, DispatchKey::Next | DispatchKey::Previous);
    let restore = previous_state.filter(|_| state_changed && !track_change).and_then(restoring_key);
    DispatchOutcome { key, handled_by: handled_by.cloned(), previous_state, state, state_changed, restore }
}

/// Whether `cmd media_session` printed that the release has no such command.
pub fn command_unavailable(output: &str) -> bool {
    ["No shell command implementation", "Can't find service", "Unknown command"].iter().any(|marker| output.contains(marker))
}

#[cfg(test)]
mod tests;
