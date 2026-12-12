//! What is in front of a device (#2447): the foreground app (bundle id or package, pid), on
//! Android its resumed activity, task and user, whether the screen is on and the device locked,
//! how the display is turned, and on iOS whether the App Switcher is up. One result type,
//! [`Foreground`], for both platforms; a field a platform can't read stays `None` (null).
//!
//! Android reads one `adb shell` ([`ANDROID_COMMAND`]): `dumpsys activity activities` (the
//! resumed activity on display 0 and the pid of its process), `dumpsys window policy` (the
//! keyguard: showing, occluded, secure, and the screen's state), `dumpsys power`'s wakefulness
//! and `dumpsys window displays` (the rotation, [`crate::window::WindowState`]). iOS's native path
//! is put together from the accessibility helper's apps on screen ([`ios_front`], [`app_switcher`])
//! and SpringBoard's Darwin notification states ([`IOS_LOCKSTATE`], [`IOS_BLANKED`]); its stock
//! path ([`ios_stock`]) reads the same states with `notifyutil -g` ([`notify_states`]), the running
//! apps from `launchctl list` ([`launchd_apps`]) and which of them RunningBoard made the focal one
//! from the host's `ps -o pid=,pri=` ([`ps_priorities`], [`ios_focal`]: a heuristic).

use serde::Serialize;
use serde_json::Value;

use crate::a11y::ios_ax::{Observation, Window, WindowKind};
use crate::a11y::{A11yNode, Bounds, Role};

/// What is in front of a device. `None` is "this platform doesn't say" or "the read didn't say".
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Foreground {
    /// The foreground app: an iOS bundle id or an Android package (the launcher's or
    /// SpringBoard's when no app is in front).
    pub bundle_id: Option<String>,
    /// Its process.
    pub pid: Option<i32>,
    /// Android: the resumed activity, its class fully qualified (`com.android.settings.Settings`).
    pub activity: Option<String>,
    /// Android: the resumed activity's task id.
    pub task_id: Option<i64>,
    /// Android: the user the activity runs as.
    pub user: Option<u32>,
    /// Whether the screen is on (Android: awake or dreaming; iOS: SpringBoard hasn't blanked it).
    pub screen_on: Option<bool>,
    /// Whether the lock screen is in front: the keyguard is showing and no app shows over it.
    pub locked: Option<bool>,
    /// Whether the keyguard (iOS: SpringBoard's `lockstate`) is showing at all; an app may show
    /// over it (Camera), and `locked` is then false.
    pub keyguard_showing: Option<bool>,
    /// Android: whether unlocking needs a PIN, pattern or password.
    pub secure: Option<bool>,
    /// Android: the display's rotation in degrees (0, 90, 180, 270), as `rotate` reports it.
    pub rotation: Option<u32>,
    /// iOS: the interface orientation (`portrait`, `landscape-left`, `landscape-right`,
    /// `portrait-upside-down`), as `rotate` takes it.
    pub orientation: Option<String>,
    /// iOS: whether the App Switcher is up.
    pub app_switcher: Option<bool>,
}

impl Foreground {
    /// The result as the API answers it: every field, null where unknown.
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// The marker line before each section of [`ANDROID_COMMAND`]'s output after the first.
const MARK: &str = "@@simee-foreground:";

/// The one shell [`android`] reads: four dumps, each after a marker line. Every part runs
/// whatever the one before it did (`;`), and the last is an `echo`, so the shell succeeds. Each
/// `dumpsys` has its own 3 s limit (`-t`), so one hung service costs its section, not the read.
pub const ANDROID_COMMAND: &str = "dumpsys -t 3 activity activities; echo @@simee-foreground:policy; dumpsys -t 3 window policy; \
     echo @@simee-foreground:power; dumpsys -t 3 power | grep -E 'mWakefulness=|Display Power: state='; \
     echo @@simee-foreground:displays; dumpsys -t 3 window displays; echo @@simee-foreground:end";

/// Reads [`ANDROID_COMMAND`]'s output.
pub fn android(out: &str) -> Foreground {
    let section = |name: &str| -> &str {
        let marker = format!("{MARK}{name}");
        let Some(at) = out.find(&marker) else { return "" };
        let rest = &out[at + marker.len()..];
        rest.find(MARK).map_or(rest, |end| &rest[..end])
    };
    let activities = out.find(MARK).map_or(out, |end| &out[..end]);
    let mut f = Foreground::default();
    if let Some(r) = resumed(activities, 0) {
        f.pid = process_of(activities, &r.record);
        f.bundle_id = Some(r.package);
        f.activity = Some(r.activity);
        f.task_id = r.task_id;
        f.user = Some(r.user);
    }
    let keyguard = keyguard(section("policy"));
    if let Some(k) = keyguard {
        f.keyguard_showing = Some(k.showing);
        // The policy's delegate and `KeyguardController` (in the activities dump) each say
        // whether an activity occludes the keyguard; either one is enough.
        let occluded = k.occluded || controller_occluded(activities, 0) == Some(true);
        f.locked = Some(k.showing && !occluded);
        f.secure = k.secure;
    }
    f.screen_on = awake(section("power")).or(keyguard.and_then(|k| k.screen_on));
    f.rotation = crate::window::WindowState::parse(section("displays")).rotation.map(crate::rotation::Rotation::degrees);
    f
}

/// An activity `dumpsys activity activities` reports as resumed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resumed {
    /// The `ActivityRecord`'s hash, which its `Hist` entry carries too.
    pub record: String,
    pub package: String,
    /// The class, fully qualified.
    pub activity: String,
    pub user: u32,
    pub task_id: Option<i64>,
}

/// The resumed activity of display `display` in `dumpsys activity activities`, by the strongest
/// line that names one: `topResumedActivity=` (API 32+), then `mResumedActivity:` (up to API 31),
/// then the summary's `ResumedActivity:` and `Resumed:`. A line outside any display's section
/// (output with no `Display #` headers) counts for display 0 only.
pub fn resumed(text: &str, display: u32) -> Option<Resumed> {
    let mut current: Option<u32> = None;
    let mut sections = false;
    let mut best: Option<(u8, Resumed)> = None;
    let mut legacy: Option<Resumed> = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Display #") {
            current = rest.split(|c: char| !c.is_ascii_digit()).next().and_then(|n| n.parse().ok());
            sections = true;
            continue;
        }
        if line.starts_with(|c: char| !c.is_whitespace()) {
            current = None;
        }
        let Some((rank, r)) = resumed_line(line) else { continue };
        match current {
            None => {
                if legacy.is_none() {
                    legacy = Some(r);
                }
            }
            Some(d) if d == display && best.as_ref().is_none_or(|(b, _)| rank > *b) => best = Some((rank, r)),
            Some(_) => {}
        }
    }
    if sections { best.map(|(_, r)| r) } else { legacy.filter(|_| display == 0) }
}

/// One line naming a resumed `ActivityRecord`, with how strongly it says so.
fn resumed_line(line: &str) -> Option<(u8, Resumed)> {
    let line = line.trim_start();
    let (rank, rest) = [("topResumedActivity", 3), ("mResumedActivity", 2), ("ResumedActivity", 1), ("Resumed", 1)]
        .into_iter()
        .find_map(|(key, rank)| line.strip_prefix(key).map(|rest| (rank, rest)))?;
    let rest = rest.trim_start().strip_prefix([':', '='])?.trim_start();
    activity_record(rest).map(|r| (rank, r))
}

/// `ActivityRecord{<hash> u<user> <package>/<class>[}] t<task>[ ...]}`.
fn activity_record(text: &str) -> Option<Resumed> {
    let body = text.strip_prefix("ActivityRecord{")?;
    let mut words = body.split_whitespace();
    let record = words.next()?.to_owned();
    let user = words.next()?.strip_prefix('u')?.parse().ok()?;
    let component = words.next()?.trim_end_matches('}');
    let (package, class) = component.split_once('/')?;
    if package.is_empty() || class.is_empty() {
        return None;
    }
    let activity = if class.starts_with('.') { format!("{package}{class}") } else { class.to_owned() };
    let task_id = words.find_map(|w| w.trim_end_matches('}').strip_prefix('t').and_then(|t| t.parse().ok()));
    Some(Resumed { record, package: package.to_owned(), activity, user, task_id })
}

/// The pid of the process the `ActivityRecord` `record` runs in: the `app=ProcessRecord{<hash>
/// <pid>:<name>/<uid>}` of its `Hist` entry.
pub fn process_of(text: &str, record: &str) -> Option<i32> {
    let head = format!("ActivityRecord{{{record} ");
    let mut lines = text.lines().skip_while(|l| !(l.contains("Hist") && l.contains(&head)));
    lines.next()?;
    for line in lines {
        let line = line.trim_start();
        if line.starts_with("* ") || line.contains("Hist ") || line.contains("Hist #") {
            return None;
        }
        if let Some(rest) = line.strip_prefix("app=ProcessRecord{") {
            return rest.split_whitespace().nth(1)?.split_once(':')?.0.parse().ok();
        }
    }
    None
}

/// The keyguard as `dumpsys window policy`'s `KeyguardServiceDelegate` block has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keyguard {
    pub showing: bool,
    pub occluded: bool,
    pub secure: Option<bool>,
    /// From `screenState=` (`SCREEN_STATE_ON`, or its number on older images) and
    /// `interactiveState=`: on while turning on or on, and awake or waking.
    pub screen_on: Option<bool>,
}

/// Reads the `KeyguardServiceDelegate` block of `dumpsys window policy`. Only that block's
/// lowercase fields count (the dump's `mKeyguardOccluded=`, `mIsShowing=` and `mSimSecure=` are
/// others'); `None` without a `showing=`.
pub fn keyguard(policy: &str) -> Option<Keyguard> {
    let block = policy.find("KeyguardServiceDelegate").map_or(policy, |at| &policy[at..]);
    let field =
        |name: &str| -> Option<&str> { block.lines().map(str::trim).find_map(|l| l.strip_prefix(name).and_then(|r| r.strip_prefix('='))) };
    let flag = |name: &str| field(name).and_then(|v| v.parse::<bool>().ok());
    let showing = flag("showing")?;
    // SCREEN_STATE_OFF 0, TURNING_ON 1, ON 2, TURNING_OFF 3; INTERACTIVE_STATE_SLEEP 0, WAKING 1,
    // AWAKE 2, GOING_TO_SLEEP 3.
    let screen = field("screenState").and_then(|v| match v.trim_start_matches("SCREEN_STATE_") {
        "ON" | "TURNING_ON" | "1" | "2" => Some(true),
        "OFF" | "TURNING_OFF" | "0" | "3" => Some(false),
        _ => None,
    });
    let interactive = field("interactiveState").and_then(|v| match v.trim_start_matches("INTERACTIVE_STATE_") {
        "AWAKE" | "WAKING" | "1" | "2" => Some(true),
        "SLEEP" | "GOING_TO_SLEEP" | "0" | "3" => Some(false),
        _ => None,
    });
    let screen_on = match (screen, interactive) {
        (Some(s), Some(i)) => Some(s && i),
        (s, i) => s.or(i),
    };
    Some(Keyguard { showing, occluded: flag("occluded").unwrap_or(false), secure: flag("secure"), screen_on })
}

/// `Occluded=` of display `display` in `KeyguardController`'s part of `dumpsys activity
/// activities` (API 29 and later print it on the line with `at display=N`; the dump's
/// `mKeyguardOccluded=` is another field). `None` when the dump has no such line.
pub fn controller_occluded(activities: &str, display: u32) -> Option<bool> {
    let tail = format!("at display={display}");
    activities
        .lines()
        .map(str::trim)
        .filter(|l| l.ends_with(&tail))
        .find_map(|l| l.split_whitespace().find_map(|t| t.strip_prefix("Occluded=")).and_then(|v| v.parse::<bool>().ok()))
}

/// Whether the screen is on by `dumpsys power`'s `mWakefulness=` (`Awake` or `Dreaming`: on;
/// `Asleep` or `Dozing`: off), else its `Display Power: state=`.
pub fn awake(power: &str) -> Option<bool> {
    let value = |key: &str| power.lines().find_map(|l| l.trim().strip_prefix(key).map(str::trim));
    match value("mWakefulness=") {
        Some("Awake" | "Dreaming") => Some(true),
        Some("Asleep" | "Dozing") => Some(false),
        _ => match value("Display Power: state=") {
            Some("ON" | "VR") => Some(true),
            Some("OFF" | "DOZE" | "DOZE_SUSPEND" | "ON_SUSPEND") => Some(false),
            _ => None,
        },
    }
}

/// SpringBoard's lock state, a Darwin notification state: 1 while the lock screen is up.
pub const IOS_LOCKSTATE: &str = "com.apple.springboard.lockstate";
/// SpringBoard's screen blanking, a Darwin notification state: 1 while the screen is off.
pub const IOS_BLANKED: &str = "com.apple.springboard.hasBlankedScreen";
/// SpringBoard's bundle id: the foreground app when no app is in front.
pub use crate::a11y::ios_ax::SPRINGBOARD;

/// The app in front of an iOS observation whose windows are front to back
/// ([`crate::a11y::ios_ax::AppOrder::apply`]): the first app window's process, else an app on
/// screen whose read failed, else SpringBoard's (home screen, lock screen). The helper reads only
/// the apps on screen, and on iOS 26.5 an app just launched answers `AX 5` for its first seconds
/// (#2898): it is in front, though none of its windows were read.
pub fn ios_front(o: &Observation) -> Option<(String, i32)> {
    let app = o.windows.iter().find(|w| w.kind == WindowKind::Application && !w.bundle_id.as_deref().is_some_and(springboard_hosted));
    if app.is_none()
        && let Some((bundle, pid)) = o.errors.iter().find_map(|e| {
            let bundle = e.bundle_id.as_deref().filter(|b| *b != SPRINGBOARD && !springboard_hosted(b))?;
            Some((bundle.to_owned(), e.pid))
        })
    {
        return Some((bundle, pid));
    }
    let front = app.or_else(|| o.windows.iter().find(|w| w.bundle_id.as_deref() == Some(SPRINGBOARD)))?;
    let bundle = front.bundle_id.clone().or_else(|| app.is_none().then(|| SPRINGBOARD.to_owned()))?;
    Some((bundle, front.pid))
}

/// `a11y_tree`'s iOS tree from observe's helper (#2746), shaped as the host's accessibility
/// translator reads the frontmost app: one application node the size of `screen` (pixels), with
/// the front app's windows ([`ios_front`]: its own, its keyboard and its alerts, as the helper
/// listed them) as its children, then SpringBoard's alerts over it, last because they are on top.
/// SpringBoard in front brings the windows it hosts (the home screen's widgets). The application
/// node carries `native.bundle_id` and `native.pid`; each window's root its `native.window_kind`
/// (and `window_class`). Empty layout views and windows are dropped (`drop_empty`). The tree is numbered
/// as one ([`crate::a11y::finish`]), in the helper's order. An error says why there is no tree: nothing on screen, or the front app's read failed.
pub fn ios_front_tree(o: &Observation, screen: Bounds) -> Result<A11yNode, String> {
    let (bundle, pid) = ios_front(o).ok_or("nothing is on screen: the helper read no windows")?;
    let springboard = bundle == SPRINGBOARD;
    let own = |w: &&Window| {
        if springboard { w.bundle_id.as_deref().is_some_and(|b| b == SPRINGBOARD || springboard_hosted(b)) } else { w.pid == pid }
    };
    let mut windows: Vec<&Window> = o.windows.iter().filter(own).collect();
    if windows.is_empty() {
        let why = o.errors.iter().find(|e| e.pid == pid).map_or("no windows", |e| e.error.as_str());
        return Err(format!("{bundle} (pid {pid}) is in front but its accessibility tree couldn't be read: {why}"));
    }
    windows.extend(o.windows.iter().filter(|w| w.kind == WindowKind::Alert && !own(w)));
    let mut root = A11yNode::new(Role::Application);
    root.bounds = Some(screen);
    root.native.insert("bundle_id".into(), Value::from(bundle));
    root.native.insert("pid".into(), Value::from(pid));
    root.children = windows
        .into_iter()
        .map(|w| {
            let mut n = w.root.clone();
            n.native.insert("window_kind".into(), Value::from(w.kind.as_str()));
            if let Some(class) = &w.class {
                n.native.insert("window_class".into(), Value::from(class.as_str()));
            }
            n
        })
        .collect();
    drop_empty(&mut root);
    crate::a11y::finish(&mut root, false);
    Ok(root)
}

/// Drops `node`'s descendants that are empty layout views: a group (or a view of no known kind)
/// left with no children that has no label, value, hint, identifier or action. The helper lists
/// them (UIKit's containers, some the size of the screen over the content); the translator leaves
/// them out, and one drawn last would otherwise take every hit-test under it.
fn drop_empty(node: &mut A11yNode) {
    for child in &mut node.children {
        drop_empty(child);
    }
    node.children.retain(|c| {
        let empty = matches!(c.role, Role::Group | Role::Other)
            && c.children.is_empty()
            && c.actions.is_empty()
            && [&c.label, &c.value, &c.hint, &c.identifier].iter().all(|f| f.is_none());
        !empty
    });
}

/// Whether SpringBoard shows the App Switcher: its `AppSwitcherContentView` holds a scaled-down
/// card (`card:<...>`). SpringBoard keeps full-size cards behind a foreground app, so only a card
/// narrower than nine tenths of the content view counts. Two kinds of iPad card don't:
///
/// - a card whose value is `Stashed`: a window Home parked (Windowed Apps), scaled like a
///   switcher card;
/// - iPad Stage Manager's strip. With no switcher open it keeps scaled cards, the strip's under
///   0.15 of the content view's width and wholly inside it; opening the switcher moves them partly
///   off screen and enlarges them. A content view showing a strip card isn't the switcher.
///
/// The rules follow AutoMobile's App Switcher classifier and its captures
/// (`testdata/app-switcher/`).
pub fn app_switcher(o: &Observation) -> bool {
    let mut content: Vec<Bounds> = Vec::new();
    let mut cards: Vec<Bounds> = Vec::new();
    for w in o.windows.iter().filter(|w| w.kind != WindowKind::Application) {
        collect(&w.root, &mut content, &mut cards);
    }
    content.iter().any(|c| !stage_manager_strip(c, &cards) && cards.iter().any(|k| k.width * 10 < c.width * 9))
}

/// The value of a card whose window Home parked.
const STASHED: &str = "Stashed";

/// Whether a Stage Manager strip card, narrower than 0.15 of `content`, lies wholly inside it.
fn stage_manager_strip(content: &Bounds, cards: &[Bounds]) -> bool {
    cards.iter().any(|k| k.x >= content.x && k.x + k.width <= content.x + content.width && k.width * 20 < content.width * 3)
}

fn collect(n: &A11yNode, content: &mut Vec<Bounds>, cards: &mut Vec<Bounds>) {
    if let (Some(id), Some(b)) = (n.identifier.as_deref(), n.bounds)
        && b.width > 0
        && b.height > 0
    {
        if id == "AppSwitcherContentView" {
            content.push(b);
        } else if id.starts_with("card:") && n.value.as_deref() != Some(STASHED) {
            cards.push(b);
        }
    }
    for c in &n.children {
        collect(c, content, cards);
    }
}

/// An iOS device's [`Foreground`]: SpringBoard's `lockstate` and `hasBlankedScreen` states, the
/// interface orientation, and the observation's apps (`None`: not read).
pub fn ios(lockstate: Option<u64>, blanked: Option<u64>, orientation: Option<&str>, o: Option<&Observation>) -> Foreground {
    let mut f = Foreground { orientation: orientation.map(str::to_owned), ..Foreground::default() };
    if let Some(o) = o {
        if let Some((bundle, pid)) = ios_front(o) {
            f.bundle_id = Some(bundle);
            f.pid = Some(pid);
        }
        f.app_switcher = Some(app_switcher(o));
    }
    ios_lock(&mut f, lockstate, blanked);
    f
}

/// The lock and screen fields from SpringBoard's states, once the front app is known: the lock
/// screen is in front (`locked`) while `lockstate` is set and no app shows over it (Camera from
/// the lock screen); `keyguard_showing` is `lockstate` alone. Without a front app, a set
/// `lockstate` counts as locked.
fn ios_lock(f: &mut Foreground, lockstate: Option<u64>, blanked: Option<u64>) {
    let over = f.bundle_id.as_deref().is_some_and(|b| b != SPRINGBOARD);
    f.keyguard_showing = lockstate.map(|s| s != 0);
    f.locked = f.keyguard_showing.map(|showing| showing && !over);
    f.screen_on = blanked.map(|s| s == 0);
}

/// Processes SpringBoard runs as apps for its own UI, which RunningBoard makes focal on the home
/// screen: the home screen's widgets (`com.apple.chrono.WidgetRenderer-Default`, iOS 26.5 and
/// 27.2). They are SpringBoard in front, not an app.
pub fn springboard_hosted(bundle: &str) -> bool {
    bundle.starts_with("com.apple.chrono.WidgetRenderer")
}

/// The priority band of an app RunningBoard gave the darwin role `UserInteractiveFocal`: the
/// kernel's foreground-application band. A visible but not focal app is 46, a default one 31, a
/// background one 4 (measured on iOS 26.5 and 27.2). `ps -o pri` isn't that base priority but the
/// current priority of the process's highest thread: a busy main thread decays below 47, a
/// display-link or audio thread reads above it.
pub const FOCAL_PRIORITY: i32 = 47;

/// The default band (`ps -o pri` 31): an app at or below it isn't in front.
pub const DEFAULT_PRIORITY: i32 = 31;

/// The highest timesharing priority (the kernel's `MAXPRI_USER`): above it, `ps -o pri` is a
/// real-time thread's (an audio IO thread, also in a background app), which says nothing of the band.
pub const MAX_USER_PRIORITY: i32 = 63;

/// The states `notifyutil -g <name>...` prints, one `<name> <value>` per line.
pub fn notify_states(out: &str) -> Vec<(String, u64)> {
    out.lines()
        .filter_map(|l| {
            let (name, value) = l.trim().rsplit_once(char::is_whitespace)?;
            Some((name.trim().to_owned(), value.parse().ok()?))
        })
        .collect()
}

/// The running apps and SpringBoard of a simulator's `launchctl list` (`PID\tStatus\tLabel`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchdApps {
    /// Each running `UIKitApplication:<bundle id>[<hash>][...]` job: its pid and bundle id.
    pub apps: Vec<(i32, String)>,
    /// `com.apple.SpringBoard`'s pid.
    pub springboard: Option<i32>,
}

/// Every job of `launchctl list`: its label and pid (`None` for `-`, loaded and not running).
pub fn launchd_jobs(out: &str) -> Vec<(String, Option<i32>)> {
    out.lines()
        .filter_map(|line| {
            let mut cols = line.split('\t');
            let (pid, _, label) = (cols.next()?, cols.next()?, cols.next()?);
            let pid = pid.trim();
            let pid = if pid == "-" { None } else { Some(pid.parse().ok()?) };
            Some((label.trim().to_owned(), pid))
        })
        .collect()
}

/// Reads `launchctl list`; a job with no pid (`-`) isn't running and is left out.
pub fn launchd_apps(out: &str) -> LaunchdApps {
    let mut found = LaunchdApps::default();
    for line in out.lines() {
        let mut cols = line.split('\t');
        let (Some(pid), Some(_), Some(label)) = (cols.next(), cols.next(), cols.next()) else { continue };
        let Ok(pid) = pid.trim().parse::<i32>() else { continue };
        let label = label.trim();
        if label == "com.apple.SpringBoard" {
            found.springboard = Some(pid);
        } else if let Some(rest) = label.strip_prefix("UIKitApplication:") {
            let bundle = rest.split('[').next().unwrap_or(rest);
            if !bundle.is_empty() {
                found.apps.push((pid, bundle.to_owned()));
            }
        }
    }
    found
}

/// Reads `ps -o pid=,pri=`: each process's pid and the current priority of its highest thread.
pub fn ps_priorities(out: &str) -> Vec<(i32, i32)> {
    out.lines()
        .filter_map(|l| {
            let mut words = l.split_whitespace();
            Some((words.next()?.parse().ok()?, words.next()?.parse().ok()?))
        })
        .collect()
}

/// The app RunningBoard made focal, a heuristic over `ps -o pri` ([`FOCAL_PRIORITY`]): among the
/// running apps (not [`springboard_hosted`]) above [`DEFAULT_PRIORITY`], the only one (a focal app
/// whose busy main thread decayed to 44 still counts), or the highest when it is at least
/// [`FOCAL_PRIORITY`] and no other is (a focal 47 over a visible 46). SpringBoard when no app is
/// above the default band. Anything else can't be told apart and is `None`: two apps in the focal
/// band, a busy app beside a visible one, an app above [`MAX_USER_PRIORITY`] (a real-time thread).
pub fn ios_focal(apps: &LaunchdApps, priorities: &[(i32, i32)]) -> Option<(String, Option<i32>)> {
    let pri = |pid: i32| priorities.iter().find(|(p, _)| *p == pid).map(|(_, pri)| *pri);
    let mut up: Vec<(i32, i32, &str)> = apps
        .apps
        .iter()
        .filter(|(_, b)| !springboard_hosted(b))
        .filter_map(|(pid, b)| pri(*pid).filter(|p| *p > DEFAULT_PRIORITY).map(|p| (p, *pid, b.as_str())))
        .collect();
    if up.is_empty() {
        return Some((SPRINGBOARD.to_owned(), apps.springboard));
    }
    if up.iter().any(|(p, _, _)| *p > MAX_USER_PRIORITY) {
        return None;
    }
    up.sort_by_key(|a| std::cmp::Reverse(a.0));
    let (top, pid, bundle) = up[0];
    let clear = match up.get(1) {
        None => true,
        Some((second, _, _)) => top >= FOCAL_PRIORITY && *second < FOCAL_PRIORITY,
    };
    clear.then(|| (bundle.to_owned(), Some(pid)))
}

/// An iOS device's [`Foreground`] from the stock tools: `notifyutil -g`'s states
/// ([`notify_states`]), `launchctl list` ([`launchd_apps`]) and `ps -o pid=,pri=` of its apps
/// ([`ps_priorities`]); `None` is a read that failed, whose fields stay null. Orientation and the
/// App Switcher have no stock source.
pub fn ios_stock(states: Option<&[(String, u64)]>, apps: Option<&LaunchdApps>, priorities: Option<&[(i32, i32)]>) -> Foreground {
    let state = |name: &str| states.and_then(|s| s.iter().find(|(n, _)| n == name).map(|(_, v)| *v));
    let mut f = Foreground::default();
    if let (Some(apps), Some(priorities)) = (apps, priorities)
        && let Some((bundle, pid)) = ios_focal(apps, priorities)
    {
        f.bundle_id = Some(bundle);
        f.pid = pid;
    }
    ios_lock(&mut f, state(IOS_LOCKSTATE), state(IOS_BLANKED));
    f
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::a11y::Role;
    use crate::a11y::ios_ax::{ProcessError, Window};

    fn fixture(name: &str) -> String {
        let path = format!("{}/testdata/foreground/{name}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    /// Verbatim `dumpsys activity activities` from API 29 to 36 emulators, each with Contacts in
    /// front of Settings and the launcher: the resumed activity, its task, user and pid.
    #[test]
    fn resumed_activity_and_pid_from_api_29_to_36() {
        let want: [(u32, &str, &str, i64, i32); 8] = [
            (29, "com.android.contacts", "com.android.contacts.activities.PeopleActivity", 7, 3061),
            (30, "com.android.contacts", "com.android.contacts.activities.PeopleActivity", 11, 4920),
            (31, "com.android.contacts", "com.android.contacts.activities.PeopleActivity", 15, 3448),
            (32, "com.android.contacts", "com.android.contacts.activities.PeopleActivity", 13, 3485),
            (33, "com.google.android.contacts", "com.google.android.apps.contacts.activities.OnboardingSignInActivity", 11, 2359),
            (34, "com.google.android.contacts", "com.google.android.apps.contacts.activities.OnboardingSignInActivity", 10, 2521),
            (35, "com.google.android.contacts", "com.android.contacts.activities.PeopleActivity", 10, 3259),
            (36, "com.google.android.contacts", "com.android.contacts.activities.PeopleActivity", 10, 3220),
        ];
        for (api, package, activity, task, pid) in want {
            let text = fixture(&format!("activities-api{api}.txt"));
            let r = resumed(&text, 0).unwrap_or_else(|| panic!("API {api}: nothing resumed"));
            assert_eq!((r.package.as_str(), r.activity.as_str(), r.task_id, r.user), (package, activity, Some(task), 0), "API {api}");
            assert_eq!(process_of(&text, &r.record), Some(pid), "API {api}: the pid of {}", r.record);
            assert_eq!(resumed(&text, 1), None, "API {api}: display 1 has nothing");
        }
    }

    #[test]
    fn the_strongest_line_of_the_asked_display_wins() {
        let text = "Display #0 (activities from top to bottom):\n  \
                    ResumedActivity: ActivityRecord{a u0 com.old/.Old t1}\n  \
                    topResumedActivity=ActivityRecord{b u10 com.cover/com.cover.Main t2 f}}\n\
                    Display #7 (activities from top to bottom):\n  \
                    topResumedActivity=ActivityRecord{c u0 com.inner/.Main t3}\n";
        let r = resumed(text, 0).expect("display 0");
        assert_eq!((r.package.as_str(), r.activity.as_str(), r.user, r.task_id), ("com.cover", "com.cover.Main", 10, Some(2)));
        assert_eq!(resumed(text, 7).map(|r| r.activity), Some("com.inner.Main".to_owned()));
        // No display headers: a line counts for display 0 only.
        let legacy = "  mResumedActivity: ActivityRecord{one u0 com.a/.A t8}\n";
        assert_eq!(resumed(legacy, 0).map(|r| r.package), Some("com.a".to_owned()));
        assert_eq!(resumed(legacy, 1), None);
        assert_eq!(resumed("ACTIVITY MANAGER ACTIVITIES\nDisplay #0 (activities from top to bottom):\n", 0), None, "still booting");
    }

    #[test]
    fn keyguard_and_screen_from_window_policy() {
        let k = keyguard(&fixture("policy-keyguard-api36.txt")).expect("showing");
        assert_eq!(k, Keyguard { showing: true, occluded: false, secure: Some(false), screen_on: Some(true) });
        let k = keyguard(&fixture("policy-unlocked-api36.txt")).expect("unlocked");
        assert_eq!((k.showing, k.screen_on), (false, Some(true)));
        let k = keyguard(&fixture("policy-asleep-api36.txt")).expect("asleep");
        assert_eq!((k.showing, k.screen_on), (false, Some(false)));
        // Older images print the states as numbers; an occluded keyguard isn't locked.
        let old = "    KeyguardServiceDelegate\n      showing=true\n      occluded=true\n      screenState=2\n      interactiveState=2\n";
        assert_eq!(keyguard(old), Some(Keyguard { showing: true, occluded: true, secure: None, screen_on: Some(true) }));
        assert_eq!(keyguard("mKeyguardOccluded=false\n"), None, "no delegate block: unknown");
    }

    #[test]
    fn keyguard_controller_occlusion_from_activities() {
        for api in 29..=36 {
            assert_eq!(controller_occluded(&fixture(&format!("activities-api{api}.txt")), 0), Some(false), "api {api}");
        }
        let occluded = "   KeyguardShowing=true AodShowing=false  Occluded=true DismissingKeyguardActivity=null at display=0\n";
        assert_eq!(controller_occluded(occluded, 0), Some(true));
        assert_eq!(controller_occluded(occluded, 1), None);
        assert_eq!(controller_occluded("    mKeyguardOccluded=true at display=0\n", 0), None);
        // The policy says showing and not occluded, the controller says occluded: not locked.
        let out = format!(
            "{occluded}{MARK}policy\n    KeyguardServiceDelegate\n      showing=true\n      occluded=false\n{MARK}power\n{MARK}displays\n{MARK}end\n"
        );
        let f = android(&out);
        assert_eq!((f.keyguard_showing, f.locked), (Some(true), Some(false)));
    }

    #[test]
    fn dumpsys_sections_have_their_own_timeout() {
        assert_eq!(ANDROID_COMMAND.matches("dumpsys -t 3 ").count(), 4);
        assert_eq!(ANDROID_COMMAND.matches("dumpsys ").count(), 4);
    }

    #[test]
    fn wakefulness_says_whether_the_screen_is_on() {
        assert_eq!(awake("  mWakefulness=Awake\n"), Some(true));
        assert_eq!(awake("  mWakefulness=Dreaming\n"), Some(true));
        assert_eq!(awake("  mWakefulness=Asleep\nDisplay Power: state=OFF\n"), Some(false));
        assert_eq!(awake("  mWakefulness=Dozing\n"), Some(false));
        assert_eq!(awake("Display Power: state=ON\n"), Some(true));
        assert_eq!(awake(""), None);
    }

    /// The whole Android shell: each section read, the power state before the policy's, and the
    /// display's rotation.
    #[test]
    fn android_reads_every_section() {
        let out = format!(
            "{}\n{MARK}policy\n{}\n{MARK}power\n  mWakefulness=Awake\n{MARK}displays\n{}\n{MARK}end\n",
            fixture("activities-api36.txt"),
            fixture("policy-keyguard-api36.txt"),
            std::fs::read_to_string(format!("{}/testdata/dumpsys-window-displays-hole-r1-api36.txt", env!("CARGO_MANIFEST_DIR")))
                .expect("displays"),
        );
        let f = android(&out);
        assert_eq!(
            f,
            Foreground {
                bundle_id: Some("com.google.android.contacts".into()),
                pid: Some(3220),
                activity: Some("com.android.contacts.activities.PeopleActivity".into()),
                task_id: Some(10),
                user: Some(0),
                screen_on: Some(true),
                locked: Some(true),
                keyguard_showing: Some(true),
                secure: Some(false),
                rotation: Some(270),
                ..Foreground::default()
            }
        );
        assert_eq!(f.to_json()["app_switcher"], Value::Null);
        // A guest still booting: nothing resumed, no keyguard block, no wakefulness.
        assert_eq!(android(&format!("{MARK}policy\n{MARK}power\n{MARK}displays\n{MARK}end\n")), Foreground::default());
        assert!(ANDROID_COMMAND.matches(MARK).count() == 4, "every section is marked");
    }

    fn node(id: Option<&str>, bounds: (i32, i32), children: Vec<A11yNode>) -> A11yNode {
        let mut n = A11yNode::new(Role::Other);
        n.identifier = id.map(str::to_owned);
        n.bounds = Some(Bounds { x: 0, y: 0, width: bounds.0, height: bounds.1 });
        n.children = children;
        n
    }

    fn window(pid: i32, bundle: &str, kind: WindowKind, root: A11yNode) -> Window {
        Window { pid, bundle_id: Some(bundle.into()), kind, class: None, bounds: None, focused: false, root }
    }

    fn observation(windows: Vec<Window>) -> Observation {
        Observation { windows, focus: None, errors: vec![], enabled_app_accessibility: false, automation: None, helper_ms: 0.0 }
    }

    #[test]
    fn ios_front_app_springboard_and_the_switcher() {
        let springboard = |root| window(40, SPRINGBOARD, WindowKind::System, root);
        let app = window(812, "com.apple.Preferences", WindowKind::Application, node(None, (1179, 2556), vec![]));
        // An app in front of SpringBoard, which keeps a full-size card behind it.
        let behind =
            node(Some("AppSwitcherContentView"), (1179, 2556), vec![node(Some("card:com.apple.Preferences:"), (1179, 2556), vec![])]);
        let o = observation(vec![springboard(behind.clone()), app.clone()]);
        let f = ios(Some(0), Some(0), Some("portrait"), Some(&o));
        assert_eq!((f.bundle_id.as_deref(), f.pid, f.app_switcher), (Some("com.apple.Preferences"), Some(812), Some(false)));
        assert_eq!((f.locked, f.screen_on, f.orientation.as_deref()), (Some(false), Some(true), Some("portrait")));
        // The switcher: scaled cards.
        let up = node(Some("AppSwitcherContentView"), (1179, 2556), vec![node(Some("card:com.apple.Preferences:"), (700, 1500), vec![])]);
        assert!(app_switcher(&observation(vec![springboard(up)])));
        // The lock screen: no app window, SpringBoard in front, locked and blanked.
        let o = observation(vec![springboard(node(None, (1179, 2556), vec![]))]);
        let f = ios(Some(1), Some(1), None, Some(&o));
        assert_eq!((f.bundle_id.as_deref(), f.pid, f.locked, f.screen_on), (Some(SPRINGBOARD), Some(40), Some(true), Some(false)));
        assert_eq!(f.keyguard_showing, Some(true));
        assert_eq!(ios(None, None, None, None), Foreground::default());
    }

    /// SpringBoard's tree from a capture in `testdata/app-switcher/` (PROVENANCE.md), as its
    /// system window.
    fn capture(name: &str) -> A11yNode {
        let path = format!("{}/testdata/app-switcher/{name}.txt", env!("CARGO_MANIFEST_DIR"));
        let dump = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
        crate::a11y::xcui_debug::parse(&dump).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    fn springboard_shows_switcher(root: A11yNode) -> bool {
        app_switcher(&observation(vec![window(40, SPRINGBOARD, WindowKind::System, root)]))
    }

    /// Calls `f` on every `card:` node under `n`.
    fn each_card(n: &mut A11yNode, f: &mut impl FnMut(&mut A11yNode)) {
        if n.identifier.as_deref().is_some_and(|id| id.starts_with("card:")) {
            f(n);
        }
        for c in &mut n.children {
            each_card(c, f);
        }
    }

    /// AutoMobile's 13 recent-apps captures (11 files: two of its captures are byte-identical
    /// copies) give AutoMobile's answer.
    #[test]
    fn app_switcher_captures() {
        let cases = [
            ("ios26_5-safari-foreground-no-switcher", false),
            ("ios26_5-safari-switcher-open", true),
            ("ios27_0-home-screen-no-switcher", false),
            ("ios27_0-safari-foreground-no-switcher", false),
            ("ios27_0-safari-switcher-open", true),
            ("ios27_2-ipad-stage-manager-files-focused", false),
            ("ios27_2-ipad-stage-manager-reminders-focused", false),
            ("ios27_2-ipad-stage-manager-strip-no-switcher", false),
            ("ios27_2-ipad-stage-manager-switcher-open", true),
            // A floating window in front, with a scaled card and no value. AutoMobile's
            // TypeScript classifier reads it as the switcher too; its Swift twin doesn't, by an
            // iPad-only rule (a card with no value is a live window) this check can't apply
            // without knowing it runs on an iPad (#3747).
            ("ios27_2-ipad-windowed-files-floating-focused", true),
            ("ios27_2-ipad-windowed-files-parked-after-home", false),
        ];
        for (name, open) in cases {
            let root = capture(name);
            assert_eq!(springboard_shows_switcher(root.clone()), open, "{name}");
            // The runner reads some switchers' cards with no value; the answer holds without them.
            if name != "ios27_2-ipad-windowed-files-parked-after-home" {
                let mut bare = root;
                each_card(&mut bare, &mut |c| c.value = None);
                assert_eq!(springboard_shows_switcher(bare), open, "{name} without card values");
            }
        }
    }

    /// The window Home parked: its scaled card is a switcher card but for its `Stashed` value.
    #[test]
    fn app_switcher_skips_a_stashed_card() {
        let mut root = capture("ios27_2-ipad-windowed-files-parked-after-home");
        let mut stashed = 0;
        each_card(&mut root, &mut |c| stashed += usize::from(c.value.as_deref() == Some("Stashed")));
        assert!(stashed > 0);
        assert!(!springboard_shows_switcher(root.clone()));
        each_card(&mut root, &mut |c| c.value = Some("Active".into()));
        assert!(springboard_shows_switcher(root));
        // A synthetic scaled card, Active and Stashed.
        let card = |value: &str| {
            let mut card = node(Some("card:com.apple.Preferences:"), (700, 1500), vec![]);
            card.value = Some(value.into());
            node(Some("AppSwitcherContentView"), (1179, 2556), vec![card])
        };
        assert!(springboard_shows_switcher(card("Active")));
        assert!(!springboard_shows_switcher(card("Stashed")));
    }

    /// Stage Manager with no switcher open: every card is Active and scaled, the stage's
    /// included; only the two small strip cards say it isn't the switcher.
    #[test]
    fn app_switcher_stage_manager_strip() {
        fn drop_strip(n: &mut A11yNode) {
            n.children.retain(|c| {
                !(c.identifier.as_deref().is_some_and(|id| id.starts_with("card:")) && c.bounds.is_some_and(|b| b.width < 100))
            });
            n.children.iter_mut().for_each(drop_strip);
        }
        let mut root = capture("ios27_2-ipad-stage-manager-strip-no-switcher");
        let mut values = vec![];
        each_card(&mut root, &mut |c| values.push(c.value.clone()));
        assert!(values.len() > 2 && values.iter().all(|v| v.as_deref() == Some("Active")), "{values:?}");
        assert!(!springboard_shows_switcher(root.clone()));
        drop_strip(&mut root);
        let mut left = 0;
        each_card(&mut root, &mut |_| left += 1);
        assert_eq!(left, values.len() - 2);
        assert!(springboard_shows_switcher(root));
        // A small card wholly inside the content view hides the switcher; one partly off its
        // left edge, as when the switcher opens in Stage Manager, doesn't.
        let strip = |x: i32| {
            let mut small = node(Some("card:com.apple.DocumentsApp:"), (60, 170), vec![]);
            small.bounds = Some(Bounds { x, y: 440, width: 60, height: 170 });
            node(Some("AppSwitcherContentView"), (1032, 1376), vec![node(Some("card:com.apple.reminders:"), (636, 1008), vec![]), small])
        };
        assert!(!springboard_shows_switcher(strip(18)));
        assert!(springboard_shows_switcher(strip(-30)));
        // A card at 0.15 of the content view's width is no longer a strip card.
        let wide = node(Some("AppSwitcherContentView"), (1000, 1376), vec![node(Some("card:a"), (150, 200), vec![])]);
        assert!(springboard_shows_switcher(wide));
        let narrow = node(Some("AppSwitcherContentView"), (1000, 1376), vec![node(Some("card:a"), (149, 200), vec![])]);
        assert!(!springboard_shows_switcher(narrow));
    }

    /// No content view, an empty tree, or a card at nine tenths of the content view: not the
    /// switcher.
    #[test]
    fn app_switcher_needs_a_content_view_and_a_scaled_card() {
        assert!(!springboard_shows_switcher(node(Some("card:com.apple.Preferences:"), (275, 599), vec![])));
        assert!(!springboard_shows_switcher(node(None, (402, 874), vec![])));
        assert!(!app_switcher(&observation(vec![])));
        let at = |w| node(Some("AppSwitcherContentView"), (400, 874), vec![node(Some("card:a"), (w, 599), vec![])]);
        assert!(!springboard_shows_switcher(at(360)));
        assert!(springboard_shows_switcher(at(359)));
    }

    /// The home screen: RunningBoard makes the widget renderer focal and the helper sees its
    /// window as an app's, but SpringBoard is what is in front.
    #[test]
    fn ios_home_screen_widgets_are_springboard() {
        let widgets = window(76417, "com.apple.chrono.WidgetRenderer-Default", WindowKind::Application, node(None, (1206, 2622), vec![]));
        let springboard = window(40, SPRINGBOARD, WindowKind::System, node(None, (1206, 2622), vec![]));
        let f = ios(Some(0), Some(0), None, Some(&observation(vec![widgets, springboard])));
        assert_eq!((f.bundle_id.as_deref(), f.pid), (Some(SPRINGBOARD), Some(40)));
    }

    /// An app just launched on iOS 26.5 (#2898): on screen, but its accessibility read failed
    /// (`AX 5`) for the first seconds, so only SpringBoard's windows are read. The app is in
    /// front, not SpringBoard; SpringBoard's own failed read, a widget renderer's, or one with no
    /// bundle id isn't an app in front, and a readable app window still comes first.
    #[test]
    fn ios_an_app_whose_read_failed_is_in_front() {
        let springboard = || window(40, SPRINGBOARD, WindowKind::System, node(None, (1206, 2622), vec![]));
        let failed = |pid, bundle: Option<&str>| ProcessError {
            pid,
            bundle_id: bundle.map(str::to_owned),
            error: "com.apple.dt.xctest.automation-support.error 5 (AX 5)".into(),
        };
        let mut o = observation(vec![springboard()]);
        o.errors = vec![failed(28099, Some("com.apple.Preferences"))];
        let f = ios(Some(0), Some(0), None, Some(&o));
        assert_eq!((f.bundle_id.as_deref(), f.pid, f.locked), (Some("com.apple.Preferences"), Some(28099), Some(false)));
        // Not apps in front: SpringBoard's own failure, a widget renderer's, one without a bundle id.
        o.errors = vec![failed(40, Some(SPRINGBOARD)), failed(76417, Some("com.apple.chrono.WidgetRenderer-Default")), failed(5, None)];
        assert_eq!(ios_front(&o), Some((SPRINGBOARD.to_owned(), 40)));
        // A readable app window wins over a failed read.
        let mut o = observation(vec![
            springboard(),
            window(812, "com.apple.mobilesafari", WindowKind::Application, node(None, (1206, 2622), vec![])),
        ]);
        o.errors = vec![failed(28099, Some("com.apple.Preferences"))];
        assert_eq!(ios_front(&o), Some(("com.apple.mobilesafari".to_owned(), 812)));
        // Only a failed app read, no SpringBoard window: the app.
        let mut o = observation(vec![]);
        o.errors = vec![failed(28099, Some("com.apple.Preferences"))];
        assert_eq!(ios_front(&o), Some(("com.apple.Preferences".to_owned(), 28099)));
    }

    /// An app over the lock screen (Camera): the keyguard shows, but the lock screen isn't in front.
    #[test]
    fn ios_an_app_over_the_lock_screen_is_not_locked() {
        let camera = window(900, "com.apple.camera", WindowKind::Application, node(None, (1206, 2622), vec![]));
        let f = ios(Some(1), Some(0), None, Some(&observation(vec![camera])));
        assert_eq!(
            (f.bundle_id.as_deref(), f.keyguard_showing, f.locked, f.screen_on),
            (Some("com.apple.camera"), Some(true), Some(false), Some(true))
        );
        // Stock: Camera focal while lockstate is 1.
        let apps = LaunchdApps { apps: vec![(900, "com.apple.camera".into())], springboard: Some(40) };
        let states = [(IOS_LOCKSTATE.to_owned(), 1), (IOS_BLANKED.to_owned(), 0)];
        let f = ios_stock(Some(&states), Some(&apps), Some(&[(900, FOCAL_PRIORITY)]));
        assert_eq!((f.bundle_id.as_deref(), f.keyguard_showing, f.locked), (Some("com.apple.camera"), Some(true), Some(false)));
    }

    /// Verbatim `launchctl list`, `ps -o pid=,pri=` and `notifyutil -g` from an iOS 27.2 iPhone 17
    /// Pro with Messages in front of Calendar, Spotlight, Family and the home screen's widgets.
    #[test]
    fn ios_stock_reads_the_focal_app_from_launchd_and_ps() {
        let apps = launchd_apps(&fixture("launchctl-list-ios27.2.txt"));
        assert_eq!(apps.springboard, Some(43675));
        let bundles: Vec<&str> = apps.apps.iter().map(|(_, b)| b.as_str()).collect();
        assert_eq!(
            bundles,
            [
                "com.apple.chrono.WidgetRenderer-Default",
                "com.apple.mobilecal",
                "com.apple.Spotlight",
                "com.apple.family",
                "com.apple.MobileSMS"
            ],
            "running UIKitApplication jobs only (UIKit's own services and jobs with no pid are left out)"
        );
        let pri = ps_priorities(&fixture("ps-pri-messages-ios27.2.txt"));
        assert_eq!(pri.len(), 5);
        assert!(pri.contains(&(48089, 47)) && pri.contains(&(76620, 31)));
        let states = notify_states(&fixture("notifyutil-unlocked-ios27.2.txt"));
        assert_eq!(states, [(IOS_LOCKSTATE.to_owned(), 0), (IOS_BLANKED.to_owned(), 0)]);
        let f = ios_stock(Some(&states), Some(&apps), Some(&pri));
        assert_eq!(
            f,
            Foreground {
                bundle_id: Some("com.apple.MobileSMS".into()),
                pid: Some(48089),
                screen_on: Some(true),
                locked: Some(false),
                keyguard_showing: Some(false),
                ..Foreground::default()
            }
        );
    }

    /// Home and the lock screen: no app focal (the widget renderer doesn't count), so SpringBoard.
    #[test]
    fn ios_stock_springboard_lock_and_failed_reads() {
        let apps = launchd_apps(
            "PID\tStatus\tLabel\n40\t0\tcom.apple.SpringBoard\n76417\t0\tUIKitApplication:com.apple.chrono.WidgetRenderer-Default[4f44][rb-legacy]\n812\t0\tUIKitApplication:com.apple.Preferences[b184][rb-legacy]\n-\t0\tUIKitApplication:com.apple.Maps[1][rb-legacy]\n",
        );
        assert_eq!(apps.apps, [(76417, "com.apple.chrono.WidgetRenderer-Default".to_owned()), (812, "com.apple.Preferences".to_owned())]);
        let home = [(76417, 47), (812, 4)];
        let unlocked = [(IOS_LOCKSTATE.to_owned(), 0), (IOS_BLANKED.to_owned(), 0)];
        let f = ios_stock(Some(&unlocked), Some(&apps), Some(&home));
        assert_eq!((f.bundle_id.as_deref(), f.pid, f.locked), (Some(SPRINGBOARD), Some(40), Some(false)));
        let locked = notify_states("com.apple.springboard.lockstate 1\ncom.apple.springboard.hasBlankedScreen 1\n");
        let f = ios_stock(Some(&locked), Some(&apps), Some(&[(76417, 4), (812, 4)]));
        assert_eq!(
            (f.bundle_id.as_deref(), f.locked, f.keyguard_showing, f.screen_on),
            (Some(SPRINGBOARD), Some(true), Some(true), Some(false))
        );
        // SpringBoard's own pid in the list doesn't make it an app; a failed read nulls only its own fields.
        assert_eq!(ios_focal(&apps, &[(76417, 4), (812, 47), (40, 47)]).map(|(b, _)| b), Some("com.apple.Preferences".to_owned()));
        let f = ios_stock(None, Some(&apps), Some(&[(812, 47)]));
        assert_eq!((f.bundle_id.as_deref(), f.locked, f.screen_on), (Some("com.apple.Preferences"), None, None));
        let f = ios_stock(Some(&locked), None, None);
        assert_eq!((f.bundle_id, f.locked, f.keyguard_showing), (None, Some(true), Some(true)));
        assert_eq!(notify_states("garbage\nnotify_get_state failed\n"), []);
    }

    fn three_apps() -> LaunchdApps {
        LaunchdApps {
            apps: vec![
                (76417, "com.apple.chrono.WidgetRenderer-Default".into()),
                (812, "com.apple.Preferences".into()),
                (900, "com.apple.MobileSMS".into()),
            ],
            springboard: Some(40),
        }
    }

    /// `ps -o pri` is the highest thread's current priority: a busy focal app's main thread decays
    /// below 47, and a real-time thread lifts it above. Either way the one app above the default band
    /// is in front, never SpringBoard.
    #[test]
    fn ios_focal_a_busy_app_and_a_real_time_thread() {
        let apps = three_apps();
        let settings = Some(("com.apple.Preferences".to_owned(), Some(812)));
        for busy in [44, 45, 46] {
            assert_eq!(ios_focal(&apps, &[(76417, 47), (812, busy), (900, 31)]), settings, "busy at {busy}");
        }
        for rt in [49, 55, MAX_USER_PRIORITY] {
            assert_eq!(ios_focal(&apps, &[(76417, 4), (812, rt), (900, 4)]), settings, "a thread at {rt}");
        }
        // The focal app over a visible one (iPad side by side): 47 or a real-time 49 over 46.
        assert_eq!(ios_focal(&apps, &[(812, 47), (900, 46)]), settings);
        assert_eq!(ios_focal(&apps, &[(812, 49), (900, 46)]), settings);
        // Home: only the widget renderer (SpringBoard's) above the default band.
        assert_eq!(ios_focal(&apps, &[(76417, 47), (812, 31), (900, 4)]), Some((SPRINGBOARD.to_owned(), Some(40))));
    }

    /// What can't be told apart is null, never a guess and never SpringBoard.
    #[test]
    fn ios_focal_ambiguous_is_null() {
        let apps = three_apps();
        // Two apps tied in the focal band.
        assert_eq!(ios_focal(&apps, &[(812, 47), (900, 47)]), None);
        // Both in the focal band, one with a real-time thread.
        assert_eq!(ios_focal(&apps, &[(812, 49), (900, 47)]), None);
        // A busy focal app (44) beside a visible one (46): the highest isn't the focal band.
        assert_eq!(ios_focal(&apps, &[(812, 44), (900, 46)]), None);
        assert_eq!(ios_focal(&apps, &[(812, 46), (900, 46)]), None);
        // An audio IO thread (97) hides the band, also when the app is alone above 31.
        assert_eq!(ios_focal(&apps, &[(812, 47), (900, 97)]), None);
        assert_eq!(ios_focal(&apps, &[(812, 4), (900, 97)]), None);
        let f = ios_stock(None, Some(&apps), Some(&[(812, 47), (900, 47)]));
        assert_eq!((f.bundle_id, f.pid), (None, None));
    }

    /// `a11y_tree`'s iOS tree from the helper (#2746): the front app's windows under one
    /// application node the size of the screen, numbered as one tree, with SpringBoard's alerts
    /// over it last (on top); SpringBoard in front brings the windows it hosts, and nothing else.
    #[test]
    fn ios_front_tree_is_the_front_apps_windows_under_one_application() {
        let screen = Bounds { x: 0, y: 0, width: 1206, height: 2622 };
        let labeled = |label: &str| {
            let mut n = node(None, (100, 100), vec![]);
            n.label = Some(label.into());
            n
        };
        let springboard = window(40, SPRINGBOARD, WindowKind::System, node(None, (1206, 2622), vec![labeled("Dock")]));
        let widgets = window(41, "com.apple.chrono.WidgetRenderer-Default", WindowKind::System, labeled("Calendar"));
        let app = window(812, "com.apple.Preferences", WindowKind::Application, node(None, (1206, 2622), vec![labeled("General")]));
        let keyboard = window(812, "com.apple.Preferences", WindowKind::Keyboard, labeled("space"));
        let alert = window(40, SPRINGBOARD, WindowKind::Alert, labeled("Allow Once"));

        let o = observation(vec![springboard.clone(), widgets.clone(), alert.clone(), app.clone(), keyboard.clone()]);
        let tree = ios_front_tree(&o, screen).expect("a tree");
        assert_eq!((tree.role, tree.bounds, tree.id.as_str()), (Role::Application, Some(screen), "0"));
        assert_eq!(tree.native.get("bundle_id"), Some(&serde_json::json!("com.apple.Preferences")));
        assert_eq!(tree.native.get("pid"), Some(&serde_json::json!(812)));
        let labels: Vec<Option<&str>> = tree.children.iter().map(|w| w.label.as_deref()).collect();
        assert_eq!(labels, [None, Some("space"), Some("Allow Once")], "the app's windows in order, then SpringBoard's alert");
        assert_eq!(tree.children[0].children[0].label.as_deref(), Some("General"));
        assert_eq!(tree.children[0].children[0].id, "0.0.0", "renumbered as one tree");
        assert_eq!(tree.children[2].order, 4, "reading order over the whole tree");
        assert_eq!(tree.children[1].native.get("window_kind"), Some(&serde_json::json!("keyboard")));

        // SpringBoard in front: its windows and the widgets it hosts.
        let home = observation(vec![springboard.clone(), widgets]);
        let tree = ios_front_tree(&home, screen).expect("SpringBoard's tree");
        assert_eq!(tree.native.get("bundle_id"), Some(&serde_json::json!(SPRINGBOARD)));
        assert_eq!(tree.children.len(), 2);
        assert_eq!(tree.children[1].label.as_deref(), Some("Calendar"));

        // The front app's read failed: say so rather than answer with SpringBoard's tree.
        let mut failed = observation(vec![springboard]);
        failed.errors.push(ProcessError { pid: 812, bundle_id: Some("com.apple.Preferences".into()), error: "timed out".into() });
        let e = ios_front_tree(&failed, screen).expect_err("the front app wasn't read");
        assert!(e.contains("com.apple.Preferences") && e.contains("timed out"), "{e}");
        assert!(ios_front_tree(&observation(vec![]), screen).is_err(), "nothing on screen");
    }

    /// The helper lists UIKit's empty layout views (a full-screen group with nothing in it, over
    /// Settings' list on iOS 26.5 and 27.2), which the translator leaves out: they are dropped, so
    /// `a11y_element` at a row finds the row, not the empty view drawn over it (#2746).
    #[test]
    fn ios_front_tree_drops_empty_layout_views() {
        let screen = Bounds { x: 0, y: 0, width: 1206, height: 2622 };
        let mut general = A11yNode::new(Role::Button);
        general.label = Some("General".into());
        general.bounds = Some(Bounds { x: 48, y: 1141, width: 1110, height: 156 });
        let mut traits_only = A11yNode::new(Role::Image);
        traits_only.bounds = Some(Bounds { x: 0, y: 0, width: 10, height: 10 });
        let content = node(None, (1206, 2622), vec![general, traits_only]);
        let overlay = node(None, (1206, 2622), vec![node(None, (1206, 2622), vec![])]);
        let root = node(None, (1206, 2622), vec![content, overlay]);
        let o = observation(vec![window(812, "com.apple.Preferences", WindowKind::Application, root)]);
        let tree = ios_front_tree(&o, screen).expect("a tree");
        let path = crate::a11y::hit(&tree, 600, 1220).expect("a hit");
        assert_eq!(path.last().and_then(|n| n.label.as_deref()), Some("General"), "the row, not the empty view over it");
        assert_eq!(tree.count(), 5, "application, window, content, the row and the image: a non-group leaf stays");

        // SpringBoard in front, with an empty full-screen window over the home screen (its
        // recording indicator's): the icon under it is the hit.
        let mut icon = A11yNode::new(Role::Button);
        icon.label = Some("Safari".into());
        icon.bounds = Some(Bounds { x: 369, y: 2314, width: 204, height: 204 });
        let home = window(40, SPRINGBOARD, WindowKind::System, node(None, (1206, 2622), vec![icon]));
        let indicator = window(40, SPRINGBOARD, WindowKind::System, node(None, (1206, 2622), vec![]));
        let tree = ios_front_tree(&observation(vec![home, indicator]), screen).expect("SpringBoard's tree");
        assert_eq!(tree.children.len(), 1, "the empty window is dropped");
        let path = crate::a11y::hit(&tree, 400, 2400).expect("a hit");
        assert_eq!(path.last().and_then(|n| n.label.as_deref()), Some("Safari"));
    }
}
