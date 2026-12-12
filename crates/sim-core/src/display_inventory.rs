//! An Android device's display inventory (#3710): the device states (`cmd device_state
//! print-states`, `state`, `print-state`), the postures they name, and the physical panels with
//! their roles, read from `dumpsys display`, `cmd display get-displays` and `dumpsys SurfaceFlinger
//! --display-id`. Pure reading; running the commands is `sim-android`'s (#2452).
//!
//! Ported from AutoMobile's `AndroidDisplayInventory.ts` (commit `70ee1eb20e`) and checked against
//! its captures in `testdata/display-inventory/`. A panel is a physical display SurfaceFlinger
//! lists (inner, cover, external, cluster, or a phone's one built-in panel), an overlay display or
//! an app-created virtual display. Only a physical panel has a `physical_id`; any panel with a
//! logical display has a `logical_id`, which `get-displays` shows and which moves with the fold.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::sync::OnceLock;

use regex::Regex;

/// A device state the display manager supports (`DeviceState{identifier=2, name='OPENED', ...}`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceState {
    pub id: u32,
    pub name: String,
    /// The flags the row sets to `true` (`app_accessible`, `cancel_when_requester_not_on_top`),
    /// in the order printed.
    pub flags: Vec<String>,
}

impl DeviceState {
    pub fn posture(&self) -> Posture {
        Posture::from_state_name(&self.name)
    }
}

/// How the device is held, from the name of a device state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Posture {
    Closed,
    HalfOpened,
    Opened,
    RearDisplay,
    Flipped,
    Tent,
    Unknown,
}

impl Posture {
    /// The posture a state name means, with vendors' spellings; `Unknown` for any other name.
    pub fn from_state_name(name: &str) -> Posture {
        match name {
            "CLOSED" | "CLOSE" => Posture::Closed,
            "HALF_OPENED" | "HALF_FOLDED" => Posture::HalfOpened,
            "OPENED" | "OPEN" | "FLAT" => Posture::Opened,
            "REAR_DISPLAY_STATE" | "REAR_DISPLAY_MODE" => Posture::RearDisplay,
            "FLIPPED" => Posture::Flipped,
            "TENT" => Posture::Tent,
            _ => Posture::Unknown,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Posture::Closed => "closed",
            Posture::HalfOpened => "half_opened",
            Posture::Opened => "opened",
            Posture::RearDisplay => "rear_display",
            Posture::Flipped => "flipped",
            Posture::Tent => "tent",
            Posture::Unknown => "unknown",
        }
    }
}

/// What a panel is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// A foldable's larger built-in panel.
    Inner,
    /// A foldable's smaller built-in panel.
    Cover,
    /// A physical panel that is not built in (HDMI, DisplayPort).
    External,
    /// A car's instrument cluster.
    Cluster,
    /// An overlay display (`overlay_display_devices`).
    Overlay,
    /// An app-created virtual display.
    Virtual,
    /// A built-in panel of a device that doesn't fold: a phone's, or a car's center display.
    Unknown,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Role::Inner => "inner",
            Role::Cover => "cover",
            Role::External => "external",
            Role::Cluster => "cluster",
            Role::Overlay => "overlay",
            Role::Virtual => "virtual",
            Role::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

impl Size {
    fn area(self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }
}

/// One display the device has, physical or not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Panel {
    /// The panel's name for tools: the bare physical id (`4619827259835644672`), `overlay:<n>`, or
    /// `virtual:<package>:<name>`. Stable across fold, uid and recreation.
    pub key: String,
    /// SurfaceFlinger's display id, which `screencap -d` takes. None for overlay and virtual ones.
    pub physical_id: Option<u64>,
    /// Android's current logical display id, None while the panel backs none (a closed fold's inner
    /// panel, or a car's cluster that `get-displays` hides).
    pub logical_id: Option<u32>,
    pub size: Size,
    pub role: Role,
}

/// A device's displays and device states.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inventory {
    /// Physical panels first, then overlays, then virtual displays.
    pub panels: Vec<Panel>,
    /// The device states `print-states` listed.
    pub states: Vec<DeviceState>,
    /// The postures of `states`, once each; `[Unknown]` for a handheld that lists none, empty for a
    /// car, which has no fold posture.
    pub postures: Vec<Posture>,
}

impl Inventory {
    /// Whether this is more than one display. A single-display phone is not worth an inventory.
    pub fn is_multi(&self) -> bool {
        self.panels.len() > 1
    }
}

/// Why no inventory could be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unreadable {
    pub reason: String,
}

impl fmt::Display for Unreadable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "display inventory unreadable: {}", self.reason)
    }
}

impl std::error::Error for Unreadable {}

/// Facts the dumps alone cannot establish.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// The device announced an automotive build (`ro.build.characteristics`).
    pub automotive: bool,
}

/// `cmd device_state state`: the committed state, and the base and override while one is set.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StateReport {
    pub committed: Option<DeviceState>,
    pub base: Option<DeviceState>,
    pub override_state: Option<DeviceState>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DisplayType {
    Internal,
    External,
    Virtual,
    Overlay,
}

impl DisplayType {
    fn parse(value: &str) -> Option<DisplayType> {
        match value {
            "INTERNAL" => Some(DisplayType::Internal),
            "EXTERNAL" => Some(DisplayType::External),
            "VIRTUAL" => Some(DisplayType::Virtual),
            "OVERLAY" => Some(DisplayType::Overlay),
            _ => None,
        }
    }
}

struct Record {
    key: String,
    kind: DisplayType,
    size: Size,
}

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("a valid pattern"))
}

/// The `virtual:<package>:<name>` key of an app-created virtual display. DisplayManager writes
/// `virtual:<package>,<uid>,<name>,<index>` for an ordinary one, dropped to package and name
/// because uid and index change across reinstalls; an app's own `virtual:<package>:<id>` is kept.
fn virtual_key(unique_id: &str) -> Option<String> {
    static GENERATED: OnceLock<Regex> = OnceLock::new();
    static OWN: OnceLock<Regex> = OnceLock::new();
    if let Some(c) = re(&GENERATED, r"^virtual:([^,:]+),[0-9]+,(.+),[0-9]+$").captures(unique_id) {
        return Some(format!("virtual:{}:{}", &c[1], &c[2]));
    }
    re(&OWN, r"^virtual:[^,:]+:.+$").is_match(unique_id).then(|| unique_id.to_string())
}

fn virtual_owner(key: &str) -> Option<&str> {
    static OWNER: OnceLock<Regex> = OnceLock::new();
    re(&OWNER, r"^virtual:([^,:]+):").captures(key).and_then(|c| c.get(1)).map(|m| m.as_str())
}

/// Overlays keep their whole `overlay:<n>` id, app-created virtual displays key as
/// `virtual:<package>:<name>`, physical panels by the bare id.
fn record_key(kind: Option<DisplayType>, unique_id: &str) -> Option<String> {
    static OVERLAY: OnceLock<Regex> = OnceLock::new();
    static PHYSICAL: OnceLock<Regex> = OnceLock::new();
    if kind == Some(DisplayType::Overlay) {
        return re(&OVERLAY, r"^overlay:.+$").is_match(unique_id).then(|| unique_id.to_string());
    }
    if kind == Some(DisplayType::Virtual)
        && let Some(key) = virtual_key(unique_id)
    {
        return Some(key);
    }
    re(&PHYSICAL, r"^(?:local|external|virtual):(.+)$").captures(unique_id).map(|c| c[1].to_string())
}

/// Owners of AutoMobile's own virtual displays, which the inventory leaves out so a recording
/// starting or stopping doesn't change it: the video server runs as the shell uid.
const SELF_OWNED_PACKAGES: [&str; 1] = ["com.android.shell"];
const SELF_OWNED_PREFIX: &str = "dev.jasonpearson.automobile";

fn self_owned(key: &str) -> bool {
    virtual_owner(key).is_some_and(|owner| {
        SELF_OWNED_PACKAGES.contains(&owner)
            || owner == SELF_OWNED_PREFIX
            || owner.strip_prefix(SELF_OWNED_PREFIX).is_some_and(|rest| rest.starts_with('.'))
    })
}

/// The comma-separated fields of a `DisplayDeviceInfo{...}` body, split only at top-level commas
/// outside quotes and brackets, up to the closing brace.
fn split_fields(body: &str) -> Vec<&str> {
    let mut fields = Vec::new();
    let mut start = 0;
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut previous = None;
    for (i, c) in body.char_indices() {
        if let Some(q) = quote {
            if c == q && previous != Some('\\') {
                quote = None;
            }
            previous = Some(c);
            continue;
        }
        previous = Some(c);
        match c {
            '"' | '\'' => quote = Some(c),
            '}' if depth == 0 => {
                fields.push(&body[start..i]);
                return fields;
            }
            '{' | '[' | '(' => depth += 1,
            '}' | ']' | ')' => depth -= 1,
            ',' if depth == 0 => {
                fields.push(&body[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    fields
}

fn parse_dimensions(field: &str) -> Option<Size> {
    static DIMENSIONS: OnceLock<Regex> = OnceLock::new();
    let c = re(&DIMENSIONS, r"^([0-9]+)\s+x\s+([0-9]+)$").captures(field)?;
    Some(Size { width: c[1].parse().ok()?, height: c[2].parse().ok()? })
}

fn parse_display_device_info(line: &str) -> Option<Record> {
    static UNIQUE_ID: OnceLock<Regex> = OnceLock::new();
    const MARKER: &str = "DisplayDeviceInfo{";
    let body = &line[line.find(MARKER)? + MARKER.len()..];
    let fields: Vec<&str> = split_fields(body).into_iter().map(str::trim).collect();
    // API 36 puts a colon, older output a comma, after the quoted name: anchor on the `uniqueId`
    // token instead, so either works and punctuation inside the name is ignored.
    let unique_id = fields
        .iter()
        .find_map(|f| re(&UNIQUE_ID, r#"(?:^|\s)uniqueId="([^"]+)""#).captures(f))
        .map(|c| c[1].to_string())
        .unwrap_or_default();
    let kind = fields.iter().find_map(|f| f.strip_prefix("type ")).and_then(DisplayType::parse);
    let size = fields.iter().find_map(|f| parse_dimensions(f))?;
    Some(Record { key: record_key(kind, &unique_id)?, kind: kind?, size })
}

fn parse_display_device_infos(output: &str) -> Vec<Record> {
    output.lines().filter_map(parse_display_device_info).collect()
}

/// SurfaceFlinger's physical display ids (`Display 4619827259835644672 (HWC display 0): ...`).
fn parse_surface_flinger_ids(output: &str) -> HashSet<u64> {
    output
        .lines()
        .filter_map(|line| {
            let mut tokens = line.trim().split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | ':')).filter(|t| !t.is_empty());
            (tokens.next()? == "Display").then(|| tokens.next()).flatten().and_then(|id| id.parse().ok())
        })
        .collect()
}

/// Panel key to logical display id, from `cmd display get-displays` (`Display id 0: DisplayInfo{
/// ..., type INTERNAL, uniqueId "local:...", ...}`).
fn parse_logical_ids(output: &str) -> HashMap<String, u32> {
    static LINE: OnceLock<Regex> = OnceLock::new();
    static TYPE: OnceLock<Regex> = OnceLock::new();
    static UNIQUE_ID: OnceLock<Regex> = OnceLock::new();
    let mut ids = HashMap::new();
    for line in output.lines() {
        let Some(c) = re(&LINE, r"^\s*Display id ([0-9]+): DisplayInfo\{").captures(line) else {
            continue;
        };
        let (Ok(id), Some(unique)) = (c[1].parse::<u32>(), re(&UNIQUE_ID, r#"uniqueId "([^"]+)""#).captures(line)) else {
            continue;
        };
        let kind = re(&TYPE, r"type ([A-Z]+),").captures(line).and_then(|t| DisplayType::parse(&t[1]));
        if let Some(key) = record_key(kind, &unique[1]) {
            ids.entry(key).or_insert(id);
        }
    }
    ids
}

/// Parse the `DeviceState{...}` rows of `cmd device_state print-states`.
pub fn parse_device_states(output: &str) -> Vec<DeviceState> {
    output.lines().filter_map(parse_device_state_row).collect()
}

fn parse_device_state_row(line: &str) -> Option<DeviceState> {
    const MARKER: &str = "DeviceState{";
    let start = line.find(MARKER)? + MARKER.len();
    let end = start + line[start..].find('}')?;
    let (mut id, mut name, mut flags) = (None, None, Vec::new());
    for field in line[start..end].split(',') {
        let Some((key, value)) = field.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        let value = value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')).unwrap_or(value);
        match key {
            "identifier" => id = value.parse::<u32>().ok(),
            "name" => name = Some(value.to_string()),
            _ if value == "true" => flags.push(key.to_string()),
            _ => {}
        }
    }
    Some(DeviceState { id: id?, name: name.filter(|n| !n.is_empty())?, flags })
}

/// Read `cmd device_state state`: `Committed state:` and, while an override is set, `Base state:`
/// and `Override state:`. Anything else (`Broken pipe`, `Can't find service`) reads as no state.
pub fn parse_state_report(output: &str) -> StateReport {
    let row = |prefix: &str| output.lines().find_map(|l| l.trim_start().strip_prefix(prefix)).and_then(parse_device_state_row);
    StateReport { committed: row("Committed state:"), base: row("Base state:"), override_state: row("Override state:") }
}

/// The committed state's identifier, from `state` or from `print-state`, which prints only it.
pub fn parse_committed_state_id(output: &str) -> Option<u32> {
    let trimmed = output.trim();
    if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return trimmed.parse().ok();
    }
    parse_state_report(output).committed.map(|s| s.id)
}

/// The postures of the states in `print-states` output, once each in order; `[Unknown]` for none.
pub fn parse_postures(print_states: &str) -> Vec<Posture> {
    let mut seen = BTreeSet::new();
    let postures: Vec<Posture> = parse_device_states(print_states).iter().map(DeviceState::posture).filter(|p| seen.insert(*p)).collect();
    if postures.is_empty() { vec![Posture::Unknown] } else { postures }
}

/// App-created virtual displays tools may target: not AutoMobile's own, and not a key two live
/// displays share (a key naming two displays can't target either).
fn addressable_virtuals(records: &[Record]) -> Vec<&Record> {
    let virtuals: Vec<&Record> =
        records.iter().filter(|r| r.kind == DisplayType::Virtual && r.key.starts_with("virtual:") && !self_owned(&r.key)).collect();
    virtuals.iter().filter(|r| virtuals.iter().filter(|o| o.key == r.key).count() == 1).copied().collect()
}

/// Roles of the physical records. On a handheld two differently sized built-in panels are a
/// foldable's inner and cover. On a car the first largest built-in panel is the center display,
/// which isn't a fold panel and takes a phone's `Unknown`, and every other built-in one is the
/// cluster.
fn physical_roles(records: &[&Record], automotive: bool) -> Vec<Role> {
    let areas: Vec<u64> = records.iter().filter(|r| r.kind == DisplayType::Internal).map(|r| r.size.area()).collect();
    let largest = areas.iter().copied().max().unwrap_or(0);
    let smallest = areas.iter().copied().min().unwrap_or(0);
    let primary = records.iter().position(|r| r.kind == DisplayType::Internal && r.size.area() == largest);
    records
        .iter()
        .enumerate()
        .map(|(i, r)| {
            if r.kind != DisplayType::Internal {
                Role::External
            } else if automotive && areas.len() > 1 {
                if Some(i) == primary { Role::Unknown } else { Role::Cluster }
            } else if areas.len() > 1 && largest > smallest {
                match r.size.area() {
                    a if a == largest => Role::Inner,
                    a if a == smallest => Role::Cover,
                    _ => Role::Unknown,
                }
            } else {
                Role::Unknown
            }
        })
        .collect()
}

/// Join SurfaceFlinger's physical ids to the display service's records, then the logical ids of
/// `get-displays`, and name each panel's role.
///
/// The inputs are the output of `dumpsys display`, `cmd display get-displays`, `dumpsys
/// SurfaceFlinger --display-id` and `cmd device_state print-states`. Fails when no record matches
/// a physical id; a single-display phone succeeds and is not `is_multi`.
pub fn inventory(display: &str, get_displays: &str, surface_flinger: &str, states: &str) -> Result<Inventory, Unreadable> {
    inventory_with(display, get_displays, surface_flinger, states, Options::default())
}

/// [`inventory`] with what the dumps can't say (`Options`).
pub fn inventory_with(
    display: &str,
    get_displays: &str,
    surface_flinger: &str,
    states: &str,
    options: Options,
) -> Result<Inventory, Unreadable> {
    let ids = parse_surface_flinger_ids(surface_flinger);
    let records = parse_display_device_infos(display);
    let physical: Vec<&Record> =
        records.iter().filter(|r| r.kind != DisplayType::Overlay && r.key.parse::<u64>().is_ok_and(|id| ids.contains(&id))).collect();
    if physical.is_empty() {
        return Err(Unreadable { reason: "no matched physical display records".into() });
    }
    let logical = parse_logical_ids(get_displays);
    let roles = physical_roles(&physical, options.automotive);
    let panel = |r: &Record, role: Role| Panel {
        physical_id: (role != Role::Overlay && role != Role::Virtual).then(|| r.key.parse().ok()).flatten(),
        logical_id: logical.get(&r.key).copied(),
        key: r.key.clone(),
        size: r.size,
        role,
    };
    let overlays = records.iter().filter(|r| r.kind == DisplayType::Overlay);
    let panels = physical
        .iter()
        .zip(&roles)
        .map(|(r, role)| panel(r, *role))
        .chain(overlays.map(|r| panel(r, Role::Overlay)))
        .chain(addressable_virtuals(&records).into_iter().map(|r| panel(r, Role::Virtual)))
        .collect();
    let mut postures = parse_postures(states);
    if options.automotive {
        // A car reports no fold posture; the placeholder would read as posture support.
        postures.retain(|p| *p != Posture::Unknown);
    }
    Ok(Inventory { panels, states: parse_device_states(states), postures })
}

#[cfg(test)]
mod tests;
