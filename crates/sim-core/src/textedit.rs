//! Text editing from key presses (#1120): how `type` enters text (`mode`), and the chords behind
//! `clear` (Ctrl+A, Delete) and `select` (Shift with the arrow keys), and their Alt forms for a
//! keyboard with no Ctrl (Android before API 34, [`crate::goldfish::keyboard_has_ctrl`]). Pure:
//! callers send the key reports.
use crate::hid::{Direction, KEY_LEFT_SHIFT, KeyEvent};
use crate::paste::{self, Run};

const KEY_A: u32 = 0x04;
const KEY_DELETE: u32 = 0x4c;
const KEY_HOME: u32 = 0x4a;
const KEY_END: u32 = 0x4d;
const KEY_RIGHT: u32 = 0x4f;
const KEY_LEFT: u32 = 0x50;
const KEY_DOWN: u32 = 0x51;
const KEY_UP: u32 = 0x52;
const KEY_BACKSPACE: u32 = 0x2a;
const KEY_LEFT_CTRL: u32 = 0xe0;
const KEY_LEFT_ALT: u32 = 0xe2;
/// The most one `select` extends by: a runaway count would be thousands of key reports.
pub const MAX_SELECT_COUNT: u32 = 1000;

/// How `type` enters text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TypeMode {
    /// Every character is a key press; a character with no US key is an error.
    Keys,
    /// All of it goes through the clipboard as one paste.
    Paste,
    /// Key presses for text the US layout covers whole; text with any other character is pasted
    /// whole but its control keys, which are pressed ([`paste::split_runs_whole`]).
    #[default]
    Auto,
}

impl TypeMode {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "keys" => Ok(Self::Keys),
            "paste" => Ok(Self::Paste),
            "auto" => Ok(Self::Auto),
            other => Err(format!("`mode` is keys, paste or auto, not {other:?}")),
        }
    }

    /// Whether `text` can be entered this way at all: `keys` needs a US key for every character.
    /// Callers check before an action that must not run when the text then fails (a clear).
    pub fn check(self, text: &str) -> Result<(), String> {
        match (self, text.chars().find(|&c| crate::hid::keystroke(c).is_none())) {
            (Self::Keys, Some(c)) => Err(format!("no key for {c:?} on the US layout")),
            _ => Ok(()),
        }
    }

    /// The runs `text` is entered as. `keys` keeps the text whole as one typed run (a character
    /// with no key fails when typed, before anything is sent), `paste` is one pasted run, `auto`
    /// is [`paste::split_runs_whole`].
    pub fn runs(self, text: &str) -> Vec<Run> {
        match self {
            _ if text.is_empty() => Vec::new(),
            Self::Keys => vec![Run::Typed(text.into())],
            Self::Paste => vec![Run::Pasted(text.into())],
            Self::Auto => paste::split_runs_whole(text),
        }
    }
}

/// What `select` extends the selection over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Extent {
    /// The whole field (Ctrl+A).
    All,
    Left,
    Right,
    Up,
    Down,
    WordLeft,
    WordRight,
    /// To the start of the line (Shift+Home).
    LineStart,
    /// To the end of the line (Shift+End).
    LineEnd,
}

impl Extent {
    pub fn parse(s: &str) -> Result<Self, String> {
        Ok(match s {
            "all" => Self::All,
            "left" => Self::Left,
            "right" => Self::Right,
            "up" => Self::Up,
            "down" => Self::Down,
            "word_left" => Self::WordLeft,
            "word_right" => Self::WordRight,
            "line_start" => Self::LineStart,
            "line_end" => Self::LineEnd,
            other => {
                return Err(format!(
                    "`extent` is all, left, right, up, down, word_left, word_right, line_start or line_end, not {other:?}"
                ));
            }
        })
    }
}

fn tap(out: &mut Vec<KeyEvent>, usage: u32) {
    out.push(KeyEvent { usage, direction: Direction::Down });
    out.push(KeyEvent { usage, direction: Direction::Up });
}

/// The pause after each key stroke `type` sends to an Android guest (#1410). A burst of strokes
/// with no gap between them (one console session, written at once) loses whole stretches of
/// text on API 34 to 36 with Gboard: `mixed ASCII then ` came out as ` then `. Measured on
/// API 36 in Settings' search, 2026-12-01: strokes answered one at a time with no pause lost text
/// in 2 of 5 runs of a 64-character string, with a 3, 5 or 10 ms pause in none of 10 each. A
/// person types far slower than this.
pub const ANDROID_KEY_GAP: std::time::Duration = std::time::Duration::from_millis(5);

/// The pause on each side of a paste `type` makes on an Android guest (#1120): after the guest
/// has taken the text, before pressing Paste, and after Paste when more of the text follows.
/// Neither step tells the host when the guest caught up. The clipboard agent reads the text and
/// sets the guest's clip a moment after emu reports it `delivered` (about 10 ms after it on API
/// 36, measured with a clip listener in a test app), so a Paste pressed at once can paste the clip
/// before it. And `input keyevent` returns once the app handled Paste, while the input method
/// learns of the change later: an Enter right after it reached Gboard before that, and in a field
/// that autocorrects (Contacts' Notes, `inputType` 0x2c001) Gboard dropped the Enter or replaced
/// the pasted word. Measured on API 36, 2026-12-06, `olé\nnaïve` in `auto` mode there: with no
/// pause 0 of 8 runs came out right (`\nnaïve`, `olénaïve`), with 20 ms 8 of 8, with 50 ms 8 of 8.
pub const ANDROID_PASTE_SETTLE: std::time::Duration = std::time::Duration::from_millis(50);

/// Android's KEYCODE_PASTE.
const KEYCODE_PASTE: u16 = 279;

/// The guest shell command that pastes into the focused field on Android: KEYCODE_PASTE, which
/// TextView (API 24+) and Compose's text fields take as a paste. It is injected by the input
/// manager, not sent by the virtio keyboard, for two reasons (#1410). API 31 to 33's keyboard
/// has no Ctrl or Paste key ([`crate::goldfish::keyboard_has_ctrl`]), so a Ctrl+V types `v`. And
/// `input` waits until the app has handled the key, so the clip has been read when it returns:
/// the next clip can't replace it first, and keys sent after it can't overtake it.
pub fn android_paste_command() -> String {
    format!("input keyevent {KEYCODE_PASTE}")
}

/// Select-all with no Ctrl (Android before API 34): Alt+Right, Alt+Down, Shift+Alt+Up,
/// Shift+Alt+Left, as (Shift held, arrow key), each with Alt held. In AOSP's
/// `BaseMovementMethod.handleMovementKey` (frameworks/base, core/java/android/text/method/) Alt
/// with Left or Right is `lineStart`/`lineEnd` and Alt with Up or Down is `top`/`bottom`; Shift
/// is stripped from the movement meta state and makes `ArrowKeyMovementMethod` extend the
/// selection from its anchor instead of moving the caret. Compose's Android key mapping reads the
/// same chords (`SELECT_LINE_LEFT`, `SELECT_HOME`, ...).
///
/// Up and Down alone fail in a field with a dropdown (#1831): `AutoCompleteTextView.onKeyDown`
/// offers every key to its popup first, and while the popup shows `ListPopupWindow.onKeyDown`
/// keeps D-pad Up and Down (it returns true once its `ListView` takes them, and `ListView` takes
/// them with Alt as `fullScroll`), so Alt+Down then Shift+Alt+Up selected nothing and the
/// Backspace after deleted one character. The popup's `ListView` takes Left and Right only with
/// no modifier (`handleHorizontalFocusWithinListItem`), so Alt+Left and Alt+Right reach the text.
/// Hence the order: Alt+Right puts the caret, the selection's anchor, at the end of its screen
/// line (Alt+Left and Right are the layout's line ends, so wrapped text has several screen lines
/// per paragraph); Alt+Down moves it on to the end of a multi-line text; Shift+Alt+Up extends the
/// selection to the start of the text; Shift+Alt+Left extends it to the start of the screen line
/// its moving end is on, a no-op once Up reached the start, and the step that selects a one-line
/// dropdown field's text whole when its popup kept Up and Down. A multi-line field whose popup
/// shows (`MultiAutoCompleteTextView`) gets only the caret's screen line.
///
/// Some fields keep no key-extended selection at all, so no select-then-delete chord clears them:
/// Google Messages' Start chat (a chips/recipient `MultiAutoCompleteTextView`) on API 33 drops a
/// Shift+arrow selection even from adb's own key combos, and this chord leaves the caret at the
/// start, so its Backspace deletes nothing (#1831's device check). [`clear_rest`] finishes those
/// with [`LINE_DELETE`] where the field can be read back.
pub const ALL_WITHOUT_CTRL: [(bool, u32); 4] = [(false, KEY_RIGHT), (false, KEY_DOWN), (true, KEY_UP), (true, KEY_LEFT)];

/// Empties the focused field: Ctrl+A then Delete, or with no Ctrl (`ctrl` false) the selection
/// [`select_events`] makes for `all` then Backspace.
pub fn clear_events(ctrl: bool) -> Vec<KeyEvent> {
    let mut out = select_events(Extent::All, 1, ctrl).unwrap_or_default();
    tap(&mut out, if ctrl { KEY_DELETE } else { KEY_BACKSPACE });
    out
}

/// The most [`LINE_DELETE`] presses [`clear_rest`] makes: each empties one screen line, and a
/// recipient field or a short note is a few, so this bounds a field that never empties.
pub const MAX_LINE_DELETES: u32 = 16;

/// Delete one screen line with no Ctrl: Alt+Right (to the end of the caret's screen line), then
/// Alt+Backspace, which AOSP's `BaseKeyListener` takes as delete to the line's start. It needs no
/// selection, so it empties a field that keeps none (#1831), one screen line per press. A press on
/// an empty chips field can delete the previous chip, so [`clear_rest`] never presses past empty.
pub const LINE_DELETE: [KeyEvent; 6] = [
    KeyEvent { usage: KEY_LEFT_ALT, direction: Direction::Down },
    KeyEvent { usage: KEY_RIGHT, direction: Direction::Down },
    KeyEvent { usage: KEY_RIGHT, direction: Direction::Up },
    KeyEvent { usage: KEY_BACKSPACE, direction: Direction::Down },
    KeyEvent { usage: KEY_BACKSPACE, direction: Direction::Up },
    KeyEvent { usage: KEY_LEFT_ALT, direction: Direction::Up },
];

/// What a `clear` with no Ctrl left in the field, after [`clear_events`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClearOutcome {
    /// The field read back empty after `presses` [`LINE_DELETE`]s (0: the chord did it).
    Emptied { presses: u32 },
    /// The field still held `text` after `presses`: the bound, or a press that changed nothing.
    Kept { text: String, presses: u32 },
    /// The field couldn't be read back (`why`: no adb, no window dump, a password field, a
    /// timeout), so whether the chord emptied it is unknown.
    Unverified { why: String },
}

impl ClearOutcome {
    /// What a caller tells the user, or `None` when the field is known to be empty.
    pub fn warning(&self) -> Option<String> {
        const WHY: &str = "below API 34 `clear` selects with Alt and Shift arrows, and a field that keeps no key-extended selection (a chips or recipient field such as Google Messages' Start chat, #1831) ignores it";
        match self {
            Self::Emptied { .. } => None,
            Self::Kept { text, presses } => Some(format!(
                "the field kept {} characters after `clear` and {presses} line deletes (Alt+Backspace): {WHY}; the new text was typed after them",
                text.chars().count()
            )),
            Self::Unverified { why } => Some(format!(
                "`clear` couldn't read the field back ({why}), so it may have kept its text: {WHY}; check the screen, and clear such a field another way before typing"
            )),
        }
    }
}

/// Finishes a `clear` the select chord may not have done: reads the field (`read`) and, while it
/// isn't empty, presses [`LINE_DELETE`] (`press`), at most [`MAX_LINE_DELETES`] times. It reads
/// before every press, so it never presses on an empty field (a chips field's Backspace then
/// deletes the previous chip), and it stops when a press changed nothing. A read that fails (no
/// dump, a password field) makes it [`ClearOutcome::Unverified`] with no further press; a press
/// that fails is the error.
pub fn clear_rest(
    mut read: impl FnMut() -> Result<String, String>,
    mut press: impl FnMut() -> Result<(), String>,
) -> Result<ClearOutcome, String> {
    let mut text = match read() {
        Ok(t) => t,
        Err(why) => return Ok(ClearOutcome::Unverified { why }),
    };
    let mut presses = 0;
    while !text.is_empty() {
        if presses == MAX_LINE_DELETES {
            return Ok(ClearOutcome::Kept { text, presses });
        }
        press()?;
        presses += 1;
        let after = match read() {
            Ok(t) => t,
            Err(why) => return Ok(ClearOutcome::Unverified { why }),
        };
        if after == text {
            return Ok(ClearOutcome::Kept { text, presses });
        }
        text = after;
    }
    Ok(ClearOutcome::Emptied { presses })
}

/// The line between the window dump and the input method's dump in
/// [`android_focused_text_command`]'s answer.
pub const IME_MARK: &str = "@simee:ime";

/// The guest shell command whose answer [`focused_text`] reads: a `uiautomator dump` through
/// `file` (`/dev/tty` isn't there without a pty), removed after, then [`IME_MARK`] and the served
/// field's EditorInfo from `dumpsys input_method`, which names its hint. uiautomator's own
/// message comes along (why a dump failed), and it ends with `true`: the exit status would
/// otherwise be grep's, and an answer with no EditorInfo still carries a good dump.
pub fn android_focused_text_command(file: &str) -> String {
    format!(
        "uiautomator dump {file} 2>&1 && cat {file}; rm -f {file}; echo; echo {IME_MARK}; dumpsys input_method | grep -A8 mCurrentTextBoxAttribute; true"
    )
}

/// The focused field's text from [`android_focused_text_command`]'s answer: what [`clear_rest`]
/// reads on Android before API 34 ([`focused_text_with_hint`], with the hint from
/// [`ime_hint`]).
pub fn focused_text(answer: &str) -> Result<String, String> {
    let (dump, ime) = answer.split_once(IME_MARK).unwrap_or((answer, ""));
    focused_text_with_hint(dump, ime_hint(ime).as_deref())
}

/// The served field's hint in `dumpsys input_method` (its `mCurrentTextBoxAttribute`'s
/// `hintText`), `None` with no served field or no hint.
pub fn ime_hint(ime: &str) -> Option<String> {
    let (_, block) = ime.split_once("mCurrentTextBoxAttribute:")?;
    let line = block.lines().take(9).find_map(|l| l.trim_start().strip_prefix("hintText="))?;
    let hint = line.rsplit_once(" label=").map_or(line, |(h, _)| h);
    (!hint.is_empty() && hint != "null").then(|| hint.to_owned())
}

/// Whether a dump node is a text field: an `EditText` (AutoCompleteTextView and the chips fields
/// extend it) or a text-field class of another toolkit.
fn editable(attrs: &[(&str, &str)]) -> bool {
    attr(attrs, "class").is_some_and(|c| c.contains("EditText") || c.contains("AutoCompleteTextView") || c.contains("TextField"))
}

/// The text of the focused field in a `uiautomator dump`: the last node with `focused="true"`
/// that is a text field, else the last focused node (a node follows its parent, so the last is
/// the deepest: a WebView's page input, not the WebView). An empty field that shows its hint
/// gives the hint as its text (API 26+) and API 33's dump has no hint attribute, so text equal to
/// `hint` (the field's, from [`ime_hint`]) reads as empty; with no such hint, a `hint` attribute
/// on the node (later dumps write one) does. A field holding exactly its hint reads empty too. A
/// password field's text is masked, and no focused node or no dump at all is an error carrying
/// the reason: the caller then can't tell whether the field emptied.
pub fn focused_text_with_hint(dump: &str, hint: Option<&str>) -> Result<String, String> {
    if !dump.contains("<hierarchy") {
        let first = dump.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("it printed nothing");
        return Err(format!("uiautomator gave no window dump: {first}"));
    }
    let focused: Vec<_> = dump.split("<node ").skip(1).map(node_attrs).filter(|a| attr(a, "focused") == Some("true")).collect();
    let attrs = focused.iter().rev().find(|a| editable(a)).or(focused.last()).ok_or("the dump has no focused node")?;
    if attr(attrs, "password") == Some("true") {
        return Err("the focused field is a password field, whose text reads masked".into());
    }
    let text = xml_unescape(attr(attrs, "text").unwrap_or(""));
    let hint = hint.map(str::to_owned).or_else(|| attr(attrs, "hint").map(xml_unescape));
    Ok(if hint.is_some_and(|h| !h.is_empty() && h == text) { String::new() } else { text })
}

/// A start tag's attributes, `name="value"` up to its closing `>` (values still escaped).
fn node_attrs(tag: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut rest = tag;
    loop {
        rest = rest.trim_start();
        if rest.is_empty() || rest.starts_with('>') || rest.starts_with("/>") {
            return out;
        }
        let Some((name, after)) = rest.split_once("=\"") else { return out };
        let Some((value, after)) = after.split_once('"') else { return out };
        out.push((name.trim(), value));
        rest = after;
    }
}

fn attr<'a>(attrs: &[(&str, &'a str)], name: &str) -> Option<&'a str> {
    attrs.iter().find(|(n, _)| *n == name).map(|&(_, v)| v)
}

/// XML attribute text: the five named entities and numeric references, a UTF-16 surrogate pair
/// written as two references joined (KXmlSerializer writes non-BMP characters that way).
fn xml_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut units: Vec<u16> = Vec::new();
    let flush = |units: &mut Vec<u16>, out: &mut String| {
        out.extend(char::decode_utf16(units.drain(..)).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)));
    };
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        let Some(len) = rest[i..].find(';') else { break };
        let entity = &rest[i + 1..i + len];
        let code = match entity {
            "amp" => Some(u32::from('&')),
            "lt" => Some(u32::from('<')),
            "gt" => Some(u32::from('>')),
            "quot" => Some(u32::from('"')),
            "apos" => Some(u32::from('\'')),
            _ => entity.strip_prefix("#x").map_or_else(|| entity.strip_prefix('#')?.parse().ok(), |h| u32::from_str_radix(h, 16).ok()),
        };
        let Some(code) = code else {
            flush(&mut units, &mut out);
            out.push_str(&rest[..=i]);
            rest = &rest[i + 1..];
            continue;
        };
        if i > 0 {
            flush(&mut units, &mut out);
            out.push_str(&rest[..i]);
        }
        match u16::try_from(code) {
            Ok(unit) => units.push(unit),
            Err(_) => {
                flush(&mut units, &mut out);
                out.push(char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER));
            }
        }
        rest = &rest[i + len + 1..];
    }
    flush(&mut units, &mut out);
    out.push_str(rest);
    out
}

/// The key reports that extend the selection by `count` steps of `extent` (`count` is ignored
/// for `All`, `LineStart` and `LineEnd`, and clamped to `1..=MAX_SELECT_COUNT`). Modifiers are
/// held across the repeats and released last.
///
/// `ctrl` false is a keyboard with no Ctrl (#1410), where the Alt forms TextView and Compose both
/// take stand in: the line ends are Shift+Alt+Left and Right, since that keyboard's Home and End
/// codes are the Home button and End Call, and `all` is [`ALL_WITHOUT_CTRL`]. Word steps need
/// Ctrl and have no stand-in: an error.
pub fn select_events(extent: Extent, count: u32, ctrl: bool) -> Result<Vec<KeyEvent>, String> {
    let count = count.clamp(1, MAX_SELECT_COUNT);
    let mut out = Vec::new();
    let (mods, key, repeat): (&[u32], u32, u32) = match (extent, ctrl) {
        (Extent::All, true) => (&[KEY_LEFT_CTRL], KEY_A, 1),
        (Extent::All, false) => {
            for &(shift, key) in &ALL_WITHOUT_CTRL {
                let mods: &[u32] = if shift { &[KEY_LEFT_SHIFT, KEY_LEFT_ALT] } else { &[KEY_LEFT_ALT] };
                out.extend(mods.iter().map(|&usage| KeyEvent { usage, direction: Direction::Down }));
                tap(&mut out, key);
                out.extend(mods.iter().rev().map(|&usage| KeyEvent { usage, direction: Direction::Up }));
            }
            return Ok(out);
        }
        (Extent::Left, _) => (&[KEY_LEFT_SHIFT], KEY_LEFT, count),
        (Extent::Right, _) => (&[KEY_LEFT_SHIFT], KEY_RIGHT, count),
        (Extent::Up, _) => (&[KEY_LEFT_SHIFT], KEY_UP, count),
        (Extent::Down, _) => (&[KEY_LEFT_SHIFT], KEY_DOWN, count),
        (Extent::WordLeft, true) => (&[KEY_LEFT_CTRL, KEY_LEFT_SHIFT], KEY_LEFT, count),
        (Extent::WordRight, true) => (&[KEY_LEFT_CTRL, KEY_LEFT_SHIFT], KEY_RIGHT, count),
        (Extent::WordLeft | Extent::WordRight, false) => {
            return Err("selecting by word needs Ctrl, which this device's keyboard doesn't map (Android before API 34); select left or right by characters".into());
        }
        (Extent::LineStart, true) => (&[KEY_LEFT_SHIFT], KEY_HOME, 1),
        (Extent::LineEnd, true) => (&[KEY_LEFT_SHIFT], KEY_END, 1),
        (Extent::LineStart, false) => (&[KEY_LEFT_SHIFT, KEY_LEFT_ALT], KEY_LEFT, 1),
        (Extent::LineEnd, false) => (&[KEY_LEFT_SHIFT, KEY_LEFT_ALT], KEY_RIGHT, 1),
    };
    out.extend(mods.iter().map(|&usage| KeyEvent { usage, direction: Direction::Down }));
    for _ in 0..repeat {
        tap(&mut out, key);
    }
    out.extend(mods.iter().rev().map(|&usage| KeyEvent { usage, direction: Direction::Up }));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Run {
        Run::Typed(s.into())
    }
    fn p(s: &str) -> Run {
        Run::Pasted(s.into())
    }
    fn shape(events: &[KeyEvent]) -> Vec<(u32, bool)> {
        events.iter().map(|e| (e.usage, e.direction == Direction::Down)).collect()
    }

    #[test]
    fn modes_parse_and_reject_the_unknown() {
        assert_eq!(TypeMode::parse("keys"), Ok(TypeMode::Keys));
        assert_eq!(TypeMode::parse("paste"), Ok(TypeMode::Paste));
        assert_eq!(TypeMode::parse("auto"), Ok(TypeMode::Auto));
        assert_eq!(TypeMode::default(), TypeMode::Auto);
        assert!(TypeMode::parse("ime").expect_err("unknown").contains("keys, paste or auto"));
    }

    #[test]
    fn keys_and_paste_do_not_split_and_auto_splits_at_control_keys() {
        assert_eq!(TypeMode::Keys.runs("na\u{ef}ve"), [t("na\u{ef}ve")]);
        assert_eq!(TypeMode::Paste.runs("abc\n"), [p("abc\n")]);
        assert_eq!(TypeMode::Auto.runs("na\u{ef}ve\n"), [p("na\u{ef}ve"), t("\n")], "whole, but Return is a key");
        assert_eq!(TypeMode::Auto.runs("abc"), [t("abc")]);
        for mode in [TypeMode::Keys, TypeMode::Paste, TypeMode::Auto] {
            assert!(mode.runs("").is_empty());
        }
    }

    #[test]
    fn keys_mode_checks_for_a_key_per_character() {
        assert_eq!(TypeMode::Keys.check("Hi!\n"), Ok(()));
        assert!(TypeMode::Keys.check("a\u{e9}").expect_err("no key").contains("no key for"));
        assert_eq!(TypeMode::Paste.check("a\u{e9}"), Ok(()));
        assert_eq!(TypeMode::Auto.check("a\u{e9}"), Ok(()));
    }

    #[test]
    fn clear_is_ctrl_a_then_delete() {
        assert_eq!(
            shape(&clear_events(true)),
            [(KEY_LEFT_CTRL, true), (KEY_A, true), (KEY_A, false), (KEY_LEFT_CTRL, false), (KEY_DELETE, true), (KEY_DELETE, false)]
        );
    }

    #[test]
    fn select_holds_shift_across_the_repeats() {
        assert_eq!(
            shape(&select_events(Extent::Right, 2, true).expect("right")),
            [(KEY_LEFT_SHIFT, true), (KEY_RIGHT, true), (KEY_RIGHT, false), (KEY_RIGHT, true), (KEY_RIGHT, false), (KEY_LEFT_SHIFT, false)]
        );
    }

    #[test]
    fn word_and_line_extents_and_clamped_counts() {
        let word = shape(&select_events(Extent::WordLeft, 1, true).expect("word"));
        assert_eq!(word.first(), Some(&(KEY_LEFT_CTRL, true)));
        assert_eq!(word.last(), Some(&(KEY_LEFT_CTRL, false)), "modifiers release in reverse");
        assert_eq!(select_events(Extent::LineEnd, 7, true).expect("line").len(), 4, "a line extent ignores the count");
        assert_eq!(select_events(Extent::Left, 0, true).expect("left").len(), 4, "a zero count is one step");
        assert_eq!(select_events(Extent::Left, 1_000_000, true).expect("left").len(), 2 * MAX_SELECT_COUNT as usize + 2);
        assert!(Extent::parse("sideways").expect_err("unknown").contains("word_left"));
        assert_eq!(Extent::parse("line_start"), Ok(Extent::LineStart));
    }

    #[test]
    fn without_ctrl_clear_and_select_use_alt() {
        let (sh, alt) = (KEY_LEFT_SHIFT, KEY_LEFT_ALT);
        let all = [
            (alt, true),
            (KEY_RIGHT, true),
            (KEY_RIGHT, false),
            (alt, false),
            (alt, true),
            (KEY_DOWN, true),
            (KEY_DOWN, false),
            (alt, false),
            (sh, true),
            (alt, true),
            (KEY_UP, true),
            (KEY_UP, false),
            (alt, false),
            (sh, false),
            (sh, true),
            (alt, true),
            (KEY_LEFT, true),
            (KEY_LEFT, false),
            (alt, false),
            (sh, false),
        ];
        assert_eq!(shape(&select_events(Extent::All, 1, false).expect("all")), all);
        let clear = shape(&clear_events(false));
        assert_eq!(clear[..all.len()], all);
        assert_eq!(clear[all.len()..], [(KEY_BACKSPACE, true), (KEY_BACKSPACE, false)], "Backspace: Delete isn't in qwerty.kl");
        // Home and End would press the Home button and End Call.
        let line = shape(&select_events(Extent::LineStart, 1, false).expect("line start"));
        assert_eq!(line, [(sh, true), (alt, true), (KEY_LEFT, true), (KEY_LEFT, false), (alt, false), (sh, false)]);
        assert_eq!(shape(&select_events(Extent::LineEnd, 1, false).expect("line end"))[2], (KEY_RIGHT, true));
        for e in [Extent::LineStart, Extent::LineEnd, Extent::All, Extent::Left, Extent::Up] {
            let events = select_events(e, 3, false).expect("no Ctrl needed");
            assert!(events.iter().all(|k| k.usage != KEY_LEFT_CTRL && k.usage != KEY_HOME && k.usage != KEY_END), "{e:?}");
        }
        for e in [Extent::WordLeft, Extent::WordRight] {
            assert!(select_events(e, 1, false).expect_err("no Ctrl").contains("needs Ctrl"));
        }
        assert_eq!(select_events(Extent::Right, 2, false), select_events(Extent::Right, 2, true), "Shift alone is the same");
    }

    /// A text field as AOSP's movement methods treat the Alt chords (see [`ALL_WITHOUT_CTRL`]),
    /// with `popup` standing for a dropdown that keeps D-pad Up and Down. Returns the text left
    /// after `events`.
    fn edit(text: &str, caret: usize, popup: bool, events: &[KeyEvent]) -> String {
        let mut text = text.to_owned();
        let (mut anchor, mut focus) = (caret, caret);
        let (mut shift, mut alt) = (false, false);
        for e in events {
            let down = e.direction == Direction::Down;
            match e.usage {
                KEY_LEFT_SHIFT => shift = down,
                KEY_LEFT_ALT => alt = down,
                KEY_UP | KEY_DOWN if popup => {}
                KEY_LEFT | KEY_RIGHT | KEY_UP | KEY_DOWN if down => {
                    assert!(alt, "only the Alt forms are modeled");
                    let start = text[..focus].rfind('\n').map_or(0, |i| i + 1);
                    let end = text[focus..].find('\n').map_or(text.len(), |i| focus + i);
                    let to = match e.usage {
                        KEY_LEFT => start,
                        KEY_RIGHT => end,
                        KEY_UP => 0,
                        _ => text.len(),
                    };
                    focus = to;
                    if !shift {
                        anchor = to;
                    }
                }
                KEY_BACKSPACE if down => {
                    let (a, b) = (anchor.min(focus), anchor.max(focus));
                    let a = if a == b { a.saturating_sub(1) } else { a };
                    text.replace_range(a..b, "");
                    (anchor, focus) = (a, a);
                }
                _ => {}
            }
        }
        text
    }

    #[test]
    fn without_ctrl_clear_empties_a_dropdown_field_and_a_multi_line_one() {
        let clear = clear_events(false);
        for caret in 0..=3 {
            assert_eq!(edit("abc", caret, false, &clear), "", "one line, caret at {caret}");
            assert_eq!(edit("abc", caret, true, &clear), "", "a popup keeps Up and Down (#1831), caret at {caret}");
        }
        for caret in [0, 2, 3, 4, 6, 9] {
            assert_eq!(edit("ab\ncd\nefg", caret, false, &clear), "", "multi-line, caret at {caret}");
        }
        // What #1831 saw: the old chord, Alt+Down then Shift+Alt+Up, kept by the popup.
        let mut old = Vec::new();
        old.push(KeyEvent { usage: KEY_LEFT_ALT, direction: Direction::Down });
        tap(&mut old, KEY_DOWN);
        old.push(KeyEvent { usage: KEY_LEFT_ALT, direction: Direction::Up });
        for usage in [KEY_LEFT_SHIFT, KEY_LEFT_ALT] {
            old.push(KeyEvent { usage, direction: Direction::Down });
        }
        tap(&mut old, KEY_UP);
        for usage in [KEY_LEFT_ALT, KEY_LEFT_SHIFT] {
            old.push(KeyEvent { usage, direction: Direction::Up });
        }
        tap(&mut old, KEY_BACKSPACE);
        assert_eq!(edit("abc", 3, true, &old), "ab");
    }

    #[test]
    fn select_all_per_api_level() {
        let ctrl_a = [(KEY_LEFT_CTRL, true), (KEY_A, true), (KEY_A, false), (KEY_LEFT_CTRL, false)];
        for api in [31, 32, 33] {
            let all = select_events(Extent::All, 1, crate::goldfish::keyboard_has_ctrl(Some(api))).expect("all");
            assert!(all.iter().all(|k| k.usage != KEY_LEFT_CTRL), "API {api}: no Ctrl key");
            assert_eq!(
                all[..4],
                [
                    KeyEvent { usage: KEY_LEFT_ALT, direction: Direction::Down },
                    KeyEvent { usage: KEY_RIGHT, direction: Direction::Down },
                    KeyEvent { usage: KEY_RIGHT, direction: Direction::Up },
                    KeyEvent { usage: KEY_LEFT_ALT, direction: Direction::Up },
                ],
                "API {api}: Alt+Right first, which a dropdown doesn't keep"
            );
            assert_eq!(edit("abc", 1, true, &all), "abc", "selecting removes nothing");
        }
        for api in [34, 35, 36] {
            let all = select_events(Extent::All, 1, crate::goldfish::keyboard_has_ctrl(Some(api))).expect("all");
            assert_eq!(shape(&all), ctrl_a, "API {api}: Ctrl+A unchanged");
        }
        assert_ne!(
            shape(&select_events(Extent::All, 1, crate::goldfish::keyboard_has_ctrl(None)).expect("all")),
            ctrl_a,
            "unknown level: the Alt form"
        );
    }

    /// A chips field as #1831's device check found it: it keeps no selection, and each
    /// [`LINE_DELETE`] empties its last screen line; one on an empty field deletes a chip.
    struct Chips {
        lines: Vec<String>,
        chips: u32,
        reads: u32,
    }

    impl Chips {
        fn new(lines: &[&str]) -> Self {
            Self { lines: lines.iter().map(|&l| l.to_owned()).collect(), chips: 1, reads: 0 }
        }
        fn run(&mut self) -> Result<ClearOutcome, String> {
            let cell = std::cell::RefCell::new(self);
            clear_rest(
                || {
                    let mut f = cell.borrow_mut();
                    f.reads += 1;
                    Ok(f.lines.concat())
                },
                || {
                    let mut f = cell.borrow_mut();
                    if f.lines.pop().is_none() {
                        f.chips -= 1;
                    }
                    Ok(())
                },
            )
        }
    }

    #[test]
    fn clear_rest_deletes_a_screen_line_a_press_and_stops_when_empty() {
        let mut f = Chips::new(&[]);
        assert_eq!(f.run(), Ok(ClearOutcome::Emptied { presses: 0 }), "the chord emptied it");
        assert_eq!((f.chips, f.reads), (1, 1), "no press on an empty field: the chip stays");
        let mut f = Chips::new(&["abc"]);
        assert_eq!(f.run(), Ok(ClearOutcome::Emptied { presses: 1 }));
        assert_eq!(f.chips, 1);
        let mut f = Chips::new(&["someone@exampl", "e-subdomain.ex", "ample.com"]);
        assert_eq!(f.run(), Ok(ClearOutcome::Emptied { presses: 3 }), "a recipient wrapped to 3 screen lines");
        assert_eq!(f.chips, 1, "never a press past empty");
        assert_eq!(ClearOutcome::Emptied { presses: 3 }.warning(), None);
        assert_eq!(LINE_DELETE.iter().filter(|e| e.usage == KEY_BACKSPACE).count(), 2, "one Backspace tap");
    }

    #[test]
    fn clear_rest_is_bounded_and_stops_when_a_press_changes_nothing() {
        let long: Vec<String> = (0..40).map(|i| format!("line {i}")).collect();
        let mut f = Chips::new(&long.iter().map(String::as_str).collect::<Vec<_>>());
        let Ok(ClearOutcome::Kept { text, presses }) = f.run() else { panic!("bounded") };
        assert_eq!(presses, MAX_LINE_DELETES);
        assert_eq!(f.lines.len(), 40 - MAX_LINE_DELETES as usize);
        assert_eq!(text, f.lines.concat());
        let mut presses = 0;
        let stuck = clear_rest(
            || Ok("abc".into()),
            || {
                presses += 1;
                Ok(())
            },
        );
        assert_eq!(stuck, Ok(ClearOutcome::Kept { text: "abc".into(), presses: 1 }));
        assert_eq!(presses, 1, "no second press when the first changed nothing");
        let warning = stuck.expect("kept").warning().expect("warns");
        assert!(warning.contains("kept 3 characters") && warning.contains("#1831"), "{warning}");
        let unverified = ClearOutcome::Unverified { why: "the focused field is a password field".into() }.warning().expect("warns");
        assert!(
            unverified.contains("may have kept its text") && unverified.contains("(the focused field is a password field)"),
            "{unverified}"
        );
    }

    #[test]
    fn clear_rest_is_unverified_when_the_field_cannot_be_read_and_fails_when_a_press_does() {
        let mut presses = 0;
        let out = clear_rest(
            || Err("no dump".into()),
            || {
                presses += 1;
                Ok(())
            },
        );
        assert_eq!(
            out,
            Ok(ClearOutcome::Unverified { why: "no dump".into() }),
            "no read: a warning with the reason, never an error that hides the typing"
        );
        assert_eq!(presses, 0, "no press on a field it can't see");
        // Read once, then the read fails: still unverified, one press made.
        let mut reads = 0;
        let out = clear_rest(
            || {
                reads += 1;
                if reads == 1 { Ok("abc".into()) } else { Err("gone".into()) }
            },
            || Ok(()),
        );
        assert_eq!(out, Ok(ClearOutcome::Unverified { why: "gone".into() }));
        assert_eq!(clear_rest(|| Ok("abc".into()), || Err("console closed".into())), Err("console closed".into()));
    }

    /// One `<node>` as API 33's `uiautomator dump` writes it.
    fn node(text: &str, focused: bool, extra: &str) -> String {
        format!(
            r#"<node index="1" text="{text}" resource-id="com.l1c.ac:id/f" class="android.widget.AutoCompleteTextView" package="com.l1c.ac" content-desc="" checkable="false" checked="false" clickable="true" enabled="true" focusable="true" focused="{focused}" scrollable="false" long-clickable="true" password="false" selected="false" bounds="[0,63][1080,181]"{extra} />"#
        )
    }

    fn dump(nodes: &[String]) -> String {
        format!(
            r#"<?xml version='1.0' encoding='UTF-8' standalone='yes' ?><hierarchy rotation="0"><node index="0" text="" class="android.widget.FrameLayout" focused="false" bounds="[0,0][1080,2400]">{}</node></hierarchy>"#,
            nodes.concat()
        )
    }

    #[test]
    fn focused_text_reads_the_focused_field_from_a_dump() {
        let xml = dump(&[node("other", false, ""), node("ab &amp; &lt;c&gt; &quot;d&quot;&#10;e", true, "")]);
        assert_eq!(focused_text(&xml), Ok("ab & <c> \"d\"\ne".into()));
        assert_eq!(focused_text(&dump(&[node("", true, "")])), Ok(String::new()), "an empty field");
        // KXmlSerializer writes a character outside the BMP as its two surrogates.
        assert_eq!(focused_text(&dump(&[node("Zo&#235; &#55356;&#57225;", true, "")])), Ok("Zoë 🎉".into()));
        assert_eq!(focused_text(&dump(&[node("東京", true, "")])), Ok("東京".into()));
        let none = focused_text(&dump(&[node("abc", false, "")])).expect_err("nothing focused");
        assert!(none.contains("no focused"), "{none}");
        let pw = node("•••", true, "").replace(r#"password="false""#, r#"password="true""#);
        assert!(focused_text(&dump(&[pw])).expect_err("password").contains("password"));
        assert!(focused_text("ERROR: could not get idle state.").is_err());
    }

    /// What API 33's `dumpsys input_method` prints around the served field's EditorInfo (trimmed),
    /// with an earlier client's EditorInfo first.
    fn ime(hint: &str) -> String {
        format!(
            "  Client #0:\n    editorInfo:  inputType=65537 privateImeOptions=null fieldId (viewId)=-1\n    hintText=Search label=null\n  mServedView=android.widget.AutoCompleteTextView{{5218df2 VFED..CL. .F...... 0,91-720,182 aid=1073741824}}\n  mCurrentTextBoxAttribute:\n    inputType=0x10001 imeOptions=0xc000005 privateImeOptions=null\n    initialSelStart=0 initialSelEnd=0 initialCapsMode=0x0\n    hintText={hint} label=null\n    packageName=com.l1c.ac fieldId=-1 fieldName=null\n"
        )
    }

    #[test]
    fn the_served_fields_hint_comes_from_the_input_method_dump() {
        assert_eq!(ime_hint(&ime("Type name, phone number, or email")), Some("Type name, phone number, or email".into()));
        assert_eq!(ime_hint(&ime("null")), None, "no hint");
        assert_eq!(ime_hint("  mCurrentTextBoxAttribute: null\n"), None, "no served field");
        assert_eq!(ime_hint(""), None);
    }

    #[test]
    fn the_read_command_always_succeeds_so_a_good_dump_is_parsed() {
        // grep finding no EditorInfo would otherwise fail the shell and drop the dump with it.
        let cmd = android_focused_text_command("/data/local/tmp/f.xml");
        assert!(cmd.trim_end().ends_with("; true"), "{cmd}");
        assert!(cmd.contains("uiautomator dump /data/local/tmp/f.xml 2>&1"), "uiautomator's own error reaches the answer: {cmd}");
        let no_ime = format!("UI hierchary dumped to: /data/local/tmp/f.xml\n{}\n{IME_MARK}\n", dump(&[node("abc", true, "")]));
        assert_eq!(focused_text(&no_ime), Ok("abc".into()));
        let failed = focused_text(&format!("ERROR: could not get idle state.\n\n{IME_MARK}\n")).expect_err("no dump");
        assert!(failed.contains("could not get idle state"), "the reason is kept: {failed}");
    }

    #[test]
    fn focused_text_prefers_the_deepest_focused_editable_node() {
        // A WebView: the host view and the page's input both report focus, host first.
        let web = format!(
            r#"<node index="0" text="" class="android.webkit.WebView" focused="true" focusable="true" bounds="[0,0][9,9]">{}{}</node>"#,
            r#"<node index="0" text="page title" class="android.view.View" focused="false" bounds="[0,0][9,9]" />"#,
            r#"<node index="1" text="typed" class="android.widget.EditText" focused="true" focusable="true" bounds="[0,0][9,9]" />"#
        );
        assert_eq!(focused_text(&dump(&[web])), Ok("typed".into()));
        // With no editable node focused, the deepest focused one.
        let nested = r#"<node index="0" text="outer" class="android.widget.FrameLayout" focused="true"><node index="0" text="inner" class="android.view.View" focused="true" /></node>"#;
        assert_eq!(focused_text(&dump(&[nested.to_owned()])), Ok("inner".into()));
    }

    #[test]
    fn with_no_hint_from_the_input_method_the_dumps_hint_attribute_counts() {
        let shows_hint = format!("{}\n{IME_MARK}\n", dump(&[node("To", true, r#" hint="To""#)]));
        assert_eq!(focused_text(&shows_hint), Ok(String::new()), "the hint, not text: no press on it");
        let typed = format!("{}\n{IME_MARK}\n", dump(&[node("Tom", true, r#" hint="To""#)]));
        assert_eq!(focused_text(&typed), Ok("Tom".into()));
        assert_eq!(focused_text(&format!("{}\n{IME_MARK}\n", dump(&[node("To", true, "")]))), Ok("To".into()), "no hint anywhere");
    }

    #[test]
    fn focused_text_is_empty_when_the_field_shows_its_hint() {
        // API 26+ gives an empty field's hint as its accessibility text, and the dump has no hint
        // attribute (API 33, checked on a device): the input method's EditorInfo names it.
        assert_eq!(focused_text_with_hint(&dump(&[node("To", true, "")]), Some("To")), Ok(String::new()));
        assert_eq!(focused_text_with_hint(&dump(&[node("Tom", true, "")]), Some("To")), Ok("Tom".into()));
        assert_eq!(focused_text_with_hint(&dump(&[node("To", true, "")]), None), Ok("To".into()));
        let both = format!("{}\n{IME_MARK}\n{}", dump(&[node("To", true, "")]), ime("To"));
        assert_eq!(focused_text(&both), Ok(String::new()), "the dump and the EditorInfo in one answer");
        let typed = format!("{}\n{IME_MARK}\n{}", dump(&[node("abc", true, "")]), ime("To"));
        assert_eq!(focused_text(&typed), Ok("abc".into()));
    }

    #[test]
    fn android_pastes_with_keycode_paste() {
        assert_eq!(android_paste_command(), "input keyevent 279");
    }
}
