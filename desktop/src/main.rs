// A release build on Windows is a GUI app: no console opens on double-click (#2011). A debug build
// and a `tooling` build (Rune's headless `--snap`, `--tree`, ... flags, which print) keep the
// console, so those flags print from a terminal with no `AttachConsole` (it needs `unsafe`).
#![cfg_attr(all(windows, not(debug_assertions), not(feature = "tooling")), windows_subsystem = "windows")]
//! simee desktop: one window onto iOS simulator and Android emulator devices, rendered with Rune.
//!
//! Pick a device on the left (grouped by platform, each labeled with its sub-platform); boot it if
//! needed. iOS screens stream from the device framebuffer without copying; Android screens stream
//! from the emulator's display socket. Clicks and drags become touches, typing goes to the device
//! keyboard, and the toolbar has the controls the device's form factor has (Back/Home/Recents, a
//! foldable's hinge, a watch's rotary input, a TV's D-pad). ⌘⇧H is Home, ⌘L Lock, ⌘S saves a
//! screenshot to the Desktop, ⌘3 switches the 3D device view on and off ([`scene`]),
//! ⌘⇧O pops the device out into a window of its own and back ([`popout`]).
//!
//! Handlers only queue [`Action`]s and [`Input`]s; `poll` performs them. That keeps handlers pure,
//! so the headless tests drive the real view without a device. Rune runs `poll` at the start of a
//! frame and again after that frame's handlers, so what a handler queues is performed in the same
//! frame without asking for a wake.
//!
//! Switching away from an Android device pauses its stream and keeps its screen (and last frame)
//! for a while; switching back shows that frame at once and resumes the stream.
//!
//! `cargo run` opens the window (`SIMEE_DEVICE=<udid|name|serial|booted>` preselects a device);
//! `cargo run -- --snap shot.png --scene demo` renders headless (scenes: demo, android, foldable,
//! folded, tablet, ipad, watch, tv, apple-watch, apple-tv, auto, carplay, android-car, vision-pro, android-xr,
//! glasses, iphone-pro, pixel-pro, watch-ultra, turned, turned-tablet, empty,
//! sidebar-hidden, inspector-hidden, panes-hidden, panes-wide, toggled-list, toggled-panel, panel-empty,
//! resources, resources-memory, admission,
//! admission-many, popped, list-booted, list-search, list-many, list-many-light, list-sort, toolbar-crowded, toolbar-empty, light,
//! light-panes-hidden, new-device, new-device-android, network, network-light, network-android,
//! network-inspected, network-replay, network-replay-confirm, network-mocks, network-paused, network-paused-light,
//! android-light, `pane-<pane>` for each sidebar pane (and its -light, -android and -android-light),
//! sidebar-narrow, sidebar-narrow-menu, sidebar-wide,
//! title-menu, title-menu-light, title-menu-open-in, title-rename, title-rename-light,
//! title-rename-error, api-unserved, row-menu, row-menu-light, confirm-delete, confirm-delete-light, tools-customize,
//! tools-pinned, palette, palette-light, palette-android, tool-confirm, quit-save, quit-save-light, quit-save-failed,
//! hud, hud-android, hud-3d, overlays,
//! overlays-android, overlays-android-light, overlays-android-os,
//! overlays-loupe, overlays-loupe-light,
//! `record-<idle|recording|ring|saving>-<ios|android|watch|tv>` and its -light,
//! playback, playback-foldable, playback-watch and their -light, preferences-edit, preferences-add,
//! preferences-delete, preferences-relaunch); a release
//! build needs `--features tooling` for it.
//!
//! The sidebar's Tools pane: its sections collapse, move and hide, tools pin to its
//! top, and ⌘⇧P opens the command palette ([`registry`], [`tools`], [`palette`], #279).
//!
//! The device's name on the stage opens its actions menu (rename, duplicate, boot or shut down,
//! erase, delete, …), as a right-click on its row does ([`device_menu`], #608).
//!
//! The canvas shows the device alone (#662). Everything about the device that is data is a pane of
//! the right sidebar ([`sidebar`]): Tools, Logs, Network, Storage, Processes, Preferences,
//! Database, Certificates and Memory, one at a time under an animated tab bar (⌘⌥1…⌘⌥9; ⌘⌥L
//! Logs, ⌘⌥N Network). Resources is not a pane (#701): ⌘⌥R turns the device list into resource
//! mode.

// Sorted by name (a test checks): a new module goes in its place, never at the tail.
mod admission;
mod android;
#[cfg(any(target_os = "windows", test))]
mod app_id;
mod bezel;
mod bodies;
mod breakpoint_rules;
mod breakpoints;
mod camera_tool;
mod car;
mod compare;
mod controls;
mod data;
mod database;
mod debug;
mod device;
mod device_header;
mod device_links;
mod device_menu;
mod disk_use;
mod empty_state;
mod events;
mod failures_pane;
mod health;
mod highlights;
mod host_look;
mod host_terms;
mod hud;
mod icons;
#[cfg(target_os = "macos")]
mod ios;
mod jobs;
mod keyboard_follow;
mod keys;
mod layout_pane;
mod layouts;
mod lease_notice;
mod link_control;
mod list;
mod logs;
mod look;
mod mark;
mod menubar;
mod mocks;
mod nav_pane;
mod new_device;
mod overlays;
mod palette;
mod panes;
mod perf_pane;
mod placement;
mod player;
mod popout;
mod prefs_pane;
mod presentation;
mod record;
mod recordings;
mod registry;
mod requests;
mod resources;
mod ripple;
mod scan;
mod scene;
mod scope;
mod settings;
mod settings_window;
mod share;
mod shortcut_label;
mod shortcuts;
mod shot_preview;
mod sidebar;
mod signals;
mod snapshots_pane;
mod split;
mod split_view;
mod state_dir;
mod storyboard;
mod stylus;
#[cfg(target_os = "macos")]
mod surface;
mod tabs;
mod tests_pane;
mod thumbs;
mod timeline;
mod tooling_pane;
mod tools;
mod tray;
mod two_fingers;
mod type_ramp;
mod video_sink;
mod view;
mod vision_nav;
mod vision_sim;
mod wheel_scroll;
mod window_frame;
mod windows;
mod work;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use std::time::{Duration, Instant};

use rune::{AppSpec, NativeSurface, Pixels, Tx, Waker};
use sim_core::device::{DeviceInfo, DeviceState};
use sim_core::form_factor::{FormFactor, Kind, Posture, Shape};
use sim_core::gesture::{Phase, ScreenEdge};
use sim_core::hid::{Button, Direction};
use sim_core::platform::Platform;
use sim_core::rotation::Rotation;

use device::{Context, Live};
use keys::KeyAction;

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Refresh,
    Select(String),
    /// Boot this device, past [`admission`] first: the Boot button's selected device, or the
    /// row a click or Return was on. It names its device, so a selection that didn't take (a
    /// device out in its own window) can't boot another.
    Boot(String),
    /// Boot these devices now: admitted, or the user chose to on the admission sheet.
    BootNow(Vec<String>),
    Shutdown,
    /// Stop the stock emulator running this AVD and boot it with simee (asked first).
    RestartWithSimee(String),
    /// A resource-mode row's Shut down, once confirmed: the device's UDID, platform and name.
    ShutdownRow(String, String, String),
    Button(Button),
    ToggleAppearance,
    Screenshot,
    /// Rotate 90° clockwise.
    Rotate,
    /// Android foldables: set the hinge.
    Fold(Posture),
    /// Watches: turn the rotary input (Wear OS) or the Digital Crown (Apple Watch).
    Rotary(i32),
    /// Android XR: head pose and recentering.
    Xr(sim_core::xr::XrCommand),
    /// Android tablets: the pointer becomes a stylus, or a finger again.
    ToggleStylus,
    /// Vision Pro: the pointer and keys move the head instead of pinching and typing, or pinch
    /// and type again ([`vision_nav`]).
    ToggleLookAround,
    /// Vision Pro: turn or move the head ([`vision_nav::step`]).
    Head(sim_body::headnav::Step),
    /// Vision Pro: put the head back where it booted.
    Recenter,
    /// Android XR: the speed of held keys, slow, normal or fast ([`vision_nav::cycle_speed`]).
    CycleHeadSpeed,
    /// iPhones on iOS 26 or earlier: the CarPlay display on (the API's `carplay`, then the view
    /// shows it in the iPhone's place) or off (the iPhone's screen again).
    ToggleCarPlay,
    /// Android phones and foldables: the Android Auto head unit on (the API's `car_start`, then the
    /// view shows it in the phone's place and takes its touches) or off (`car_stop`, the phone again).
    ToggleCar,
    /// The Link control of Android XR glasses and their phone (#1451): open its picker, link,
    /// unlink, through the API ([`link_control`]).
    Link(link_control::Op),
    /// ⌘3: the 3D device view on or off ([`scene`]).
    ToggleView3d,
    /// The record button, the ring dot and the ring setting ([`record`], #1053).
    Record(record::Op),
    /// The Share control: start, copy the WHEP URL of, stop a stream ([`share`], #266).
    Share(share::Op),
    /// A change of the 3D view: face on, a saved view, flip, spin ([`scene::Command`]).
    View3d(scene::Command),
    Debug(debug::DebugAction),
    /// The device moves to a window of its own, and back ([`popout`]).
    PopOut(String),
    PopIn(String),
    /// Selects a pane of the right sidebar, showing it ([`sidebar::select`], #662).
    Pane(sidebar::PaneId),
    /// Selects a pane, or goes back from it while it shows ([`sidebar::toggle`]): the toolbar's
    /// Logs button.
    TogglePane(sidebar::PaneId),
    /// The dev overlays: grid, safe area, ruler, magnifier ([`overlays`], #190).
    Overlay(overlays::Command),
    /// A Tooling pane change the confirmation sheet said yes to ([`tooling_pane`], #868).
    Tooling(tooling_pane::Op),
    /// A Health page fix the confirmation sheet said yes to ([`health`], #2382).
    Health(health::Op),
    /// A recording opened in the Recordings pane (a double-click or Open, [`recordings`], #1065)
    /// or the palette: its row is selected and it plays on the stage ([`player`], #1054).
    OpenRecording(String),
    /// The player's transport, and leaving playback ([`player::Op`]).
    Playback(player::Op),
}

/// Device input, in device pixels.
#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    Down(f32, f32),
    Move(f32, f32),
    Up(f32, f32),
    /// The pointer over the screen with no button held (the stylus hovering).
    Hover(f32, f32),
    /// The pointer left the screen (the stylus out of range).
    Leave,
    /// One sample of a touch that came in from the screen's edge: a drag that started on the
    /// bezel ([`bezel`]).
    Edge(f32, f32, Phase, sim_core::gesture::ScreenEdge),
    /// One sample of a touch on a pair's head unit in the 3D view (#506, #1220), in its own
    /// pixels: it goes to the iPhone's CarPlay display.
    Companion(f32, f32, Phase),
    Key(KeyAction),
}

impl Input {
    /// A pointer sample on the screen (not a key): it was made over the device shown when it was
    /// queued, so it is dropped when the window's device changes before it goes out (#1536).
    pub fn on_screen(&self) -> bool {
        !matches!(self, Input::Key(_))
    }
}

pub struct State {
    pub devices: Vec<DeviceInfo>,
    pub selected: Option<String>,
    /// The synthetic screen of headless scenes.
    pub pixels: Pixels,
    /// The live iOS framebuffer, shown without copying.
    pub native: NativeSurface,
    /// The selected iOS device, when it's running.
    pub live: Option<Live>,
    /// The selected Android device, when it's running.
    pub screen: Option<android::Screen>,
    /// Android screens switched away from, oldest first: streams paused, last frames kept.
    paused: Vec<Paused>,
    /// Paused screens of devices being stopped from here: handed back if the stop is refused.
    stopped_paused: Vec<Paused>,
    /// The selected device's screen outline (round Wear OS watches).
    pub shape: Shape,
    /// A pressed hardware button and when to release it.
    held: Option<(Button, f64)>,
    /// Each device's long job ("Booting…", "Shutting down…"), keyed by UDID or AVD name
    /// ([`jobs`]): the stage shows the selected device's only.
    pub jobs: jobs::Jobs,
    /// What boots a device: the live window's backends, or a test's stand-in; `None` in headless
    /// scenes, which boot nothing.
    pub booter: Option<jobs::Booter>,
    /// The Link control's links, refusals and picker ([`link_control`], #1451).
    pub links: link_control::Links,
    /// The API calls the toolbar's device jobs make (an iPhone Duo's `fold`, `carplay`): the
    /// method table in a live window, a test's stand-in.
    pub api: admission::Call,
    /// Work for the whole window ("Refreshing…"), shown in the sidebar, not on a device.
    pub window_busy: Option<&'static str>,
    /// The device list's search field, highlighted match and sort menu ([`list`]).
    pub list: list::Ui,
    /// Whether the last scan came back with an error (a list that may be missing devices).
    pub scan_error: bool,
    pub status: Option<String>,
    /// This window runs a `--window-script` (#251): it follows the script, so real input isn't
    /// expected to work and the stage says so ([`SCRIPTED_NOTE`]).
    pub scripted: bool,
    /// Presentation mode (#842): this window shows the device's canvas alone ([`crate::presentation`]).
    /// Not saved: a window always opens with its tools.
    pub presenting: bool,
    pub debug: debug::Debug,
    /// The unix socket this window serves the API on.
    pub socket: Option<String>,
    /// Why the window doesn't serve the API, when it tried and couldn't.
    pub socket_error: Option<String>,
    pub actions: Vec<Action>,
    pub inputs: Vec<Input>,
    /// No device service (headless scenes and tests).
    pub offline: bool,
    /// Headless scenes show the screen without a live device.
    pub offline_screen: bool,
    offline_size: (u32, u32),
    /// How far a headless scene's screen is turned (a live Android screen says itself).
    offline_turn: Rotation,
    /// A headless scene shows the iPhone's CarPlay display: the iPhone's screen size to go back
    /// to (a live device says itself, [`device::Shared::showing_carplay`]).
    offline_carplay: Option<(u32, u32)>,
    /// The Android Auto head unit shown in a phone's place ([`car`], #1960).
    pub car: car::Slot,
    /// The UI thread's simulator service connection, made when an iOS device is first shown
    /// (the scanner has its own).
    ctx: Option<Result<Context, String>>,
    android_backend: Option<sim_android::Android>,
    /// The framerate HUD over the stage (#667), and a headless scene's fixed rollup for it.
    pub hud: hud::Hud,
    /// The record button, the ring indicator and a quit's question ([`record`], #1053).
    pub record: record::Main,
    /// The open recordings, and the one playing on the stage ([`player`], #1054).
    pub player: player::Player,
    /// The Share control's streams ([`share`], #266).
    pub share: share::Share,
    pub hud_scene: Option<sim_core::frames::Rollup>,
    /// The dev overlays over the screen ([`overlays`], #190).
    pub overlays: overlays::Overlays,
    /// The device scanner, the selected AVD it resolved, and the selection and connection
    /// waiting on its next scan ([`scan::Main`]).
    scan: scan::Main,
    /// The device a Tools/pane status line (a failed read, a command's error) is about, and its
    /// words: dropped once that device stops or another is selected (#1504).
    status_device: Option<(String, String)>,
    /// Status lines from background work.
    outbox: work::Outbox,
    waker: Option<Waker>,
    sized_for: Option<(u32, u32)>,
    /// The screen's turn the view was last built with: a live iOS device turned half way round
    /// (landscape-right to landscape-left) keeps its size, and its frames don't rebuild the view.
    drawn_turn: Rotation,
    /// The bleed the last fit budgeted ([`scene::bleed`]: zero with 3D off or no body), and the
    /// content size it asked the window for (points; none when the window kept its saved frame).
    /// A change of bleed refits the window only while it is still at that size: a window the user
    /// sized is left alone.
    fitted_bleed: [f32; 2],
    fitted_to: Option<(f32, f32)>,
    /// Whether the window shows (not minimized, hidden, or covered where the system says so).
    visible: bool,
    /// Whether the window has the keyboard focus: a foldable's hinge is asked for its angle only
    /// while it does (and the 3D view shows it), or after an angle went out (#154).
    focused: bool,
    /// Android tablets: the pointer as a stylus and its line to the device ([`stylus`]).
    pub stylus: stylus::Stylus,
    /// Phones and tablets: Option-drag pinches, Shift+Option-drag pans with two fingers
    /// ([`two_fingers`], #1176).
    pub fingers: two_fingers::Fingers,
    /// The wheel or trackpad scroll over the screen being added up (#1243).
    pub wheel: wheel_scroll::Wheel,
    /// Vision Pro and Android XR: Look around, the head's steps and gaze waiting for the line,
    /// a ⌘ look ([`vision_nav`]).
    pub nav: vision_nav::Nav,
    /// The screen element's size in points (pointer moves come in its own points).
    pub screen_points: (f32, f32),
    /// Where the screen and its bezel are, and the edge touch in progress.
    pub bezel: bezel::Bezel,
    /// The 3D view: its switch, environment, hinge, followed scene, pointer and companion device
    /// ([`scene::Live`]).
    pub scene: scene::Live,
    /// The 3D view's case color and environment pickers (#1471).
    pub look: look::Look,
    /// `SIMEE_MEDIA=1`: a media capture, so the stage's overlays (a foldable's hinge controls, the
    /// framerate HUD) are left out. They are pinned over the stage, so the layout doesn't change
    /// (#944).
    pub media: bool,
    /// The screenshot previews in the window's bottom-right corner ([`shot_preview`]).
    pub previews: shot_preview::Previews,
    /// How long the mark has been moving ([`mark::Clock`]).
    pub mark: mark::Clock,
    /// The saved settings ([`settings`]) and the panes' own state ([`panes`]).
    pub prefs: settings::Store,
    pub panes: panes::Panes,
    /// Resource mode's samples and its line to the API ([`resources`]).
    pub resources: resources::Resources,
    /// The shutdowns started here, shown at the click and kept over scans taken before they
    /// landed (#1462).
    pub stopping: sim_core::stopping::Stopping,
    /// The Tooling pane: the SDK's inventory, updates and cleanup plan ([`tooling_pane`]).
    pub tooling: tooling_pane::Tooling,
    /// The Health page: `doctor`'s findings and their fixes ([`health`], #2382).
    pub health: health::Health,
    /// The Performance pane's last check and its line to the API ([`perf_pane`], #670).
    pub perf: perf_pane::Perf,
    /// The Storyboard pane's script, playhead and file watch ([`storyboard`], #2161).
    pub storyboard: storyboard::State,
    /// Devices out in windows of their own ([`popout`]).
    pub popouts: popout::Popouts,
    /// The Settings window (⌘,, [`settings_window`], #1370): its native window, or its page drawn
    /// in this one where there are no native windows (headless scenes, tests).
    pub settings_ui: settings_window::Main,
    /// The keyboard shortcut cheat sheet and keymap editor (⌘/, [`shortcuts`]).
    pub shortcuts: shortcuts::Ui,
    /// The check before a boot and its warning sheet ([`admission`]).
    pub admission: admission::Gate,
    /// Who holds the selected device's lease ([`lease_notice`]).
    pub lease: lease_notice::Watch,
    /// The selected device's foreground app ([`device_header`], #3443).
    pub foreground: device_header::Watch,
    /// The touch ripples ([`ripple`], #3443).
    pub ripple: ripple::Ripples,
    /// The grid's thumbnails and their capture worker ([`thumbs`], #1351).
    pub thumbs: thumbs::Thumbs,
    /// The New device sheet and its calls ([`new_device`]).
    pub new_device: new_device::NewDevice,
    /// The right sidebar's own state (its pane is in the settings, [`sidebar`]).
    pub sidebar: sidebar::Live,
    /// The window's theme: dark, always, in the live window; the `light` scenes draw the light one
    /// to check the columns' tones and hairlines there (#607).
    pub dark: bool,
    /// The device's actions menu, its rename field and its confirmations ([`device_menu`]).
    pub device_menu: device_menu::DeviceMenu,
    /// The command palette (⌘⇧P) and a destructive tool's pending question ([`palette`]).
    pub palette: palette::Palette,
    /// The Tools pane's Customize popover and a section drag in progress ([`registry`]).
    pub tool_ui: registry::Ui,
    /// The window's layout: the rail unless `SIMEE_LAYOUT` picks another ([`layouts`]).
    pub layout: layouts::Layout,
    /// What the prototype layouts keep.
    pub layouts: layouts::Ui,
    /// The tabs layout's strip, menus and group rename ([`tabs`], #1352).
    pub tabs: tabs::Ui,
    /// The stage's panes ([`split_view`], #1457).
    pub split: split_view::SplitView,
}

/// An Android screen switched away from, with what the window showed it with.
struct Paused {
    screen: android::Screen,
    shape: Shape,
    size: (u32, u32),
}

/// Paused Android screens kept at most. Each holds its display connection, a parked frame thread
/// and its last frame (about 10 MB for a 1080x2400 phone); the oldest goes first.
const PAUSED_LIMIT: usize = 4;

/// The main window moves its selected device's head, on the bezel's line after its pinches.
impl vision_nav::Host for State {
    fn nav(&self) -> &vision_nav::Nav {
        &self.nav
    }

    fn nav_mut(&mut self) -> &mut vision_nav::Nav {
        &mut self.nav
    }

    fn head_device(&self) -> Option<&DeviceInfo> {
        self.selected_info()
    }

    fn head_screen_size(&self) -> (u32, u32) {
        self.screen_size()
    }

    fn head_screen(&self) -> Option<&android::Screen> {
        self.screen.as_ref()
    }

    fn head_line(&self) -> &bezel::Bezel {
        &self.bezel
    }

    fn status_mut(&mut self) -> &mut Option<String> {
        &mut self.status
    }
}

impl State {
    pub fn selected_info(&self) -> Option<&DeviceInfo> {
        self.selected.as_ref().and_then(|u| self.devices.iter().find(|d| &d.udid == u))
    }

    /// The device screen in pixels, upright; the device's configured size (or a phone) until the
    /// first frame.
    pub fn screen_size(&self) -> (u32, u32) {
        if let Some((_, size)) = self.car_view() {
            return size;
        }
        let live = self.live.as_ref().and_then(|l| l.shared.size());
        live.or_else(|| self.screen.as_ref().and_then(android::Screen::device_size)).unwrap_or(self.offline_size)
    }

    /// [`State::screen_size`] and [`State::screen_rotation`] read together, as a redraw sizes and
    /// turns the screen: a live iOS screen's from one snapshot ([`live_view_of`]), so a fold swap
    /// or a turn between the two reads can't pair one screen's size with another's turn (#957).
    pub fn screen_view(&self) -> ((u32, u32), Rotation) {
        if let Some((_, size)) = self.car_view() {
            return (size, Rotation::Deg0);
        }
        let (live, turn) = match &self.live {
            Some(l) => live_view_of(Some(&l.shared)),
            None => (None, self.screen.as_ref().map_or(self.offline_turn, android::Screen::rotation)),
        };
        (live.or_else(|| self.screen.as_ref().and_then(android::Screen::device_size)).unwrap_or(self.offline_size), turn)
    }

    /// How far to turn the screen's pixels (as a turned Android device's panel lies, as an iPhone
    /// Duo's inner screen is stored, as a turned iOS device's panel lies) clockwise to show them
    /// upright.
    pub fn screen_rotation(&self) -> Rotation {
        if self.car_view().is_some() {
            return Rotation::Deg0;
        }
        if self.live.is_some() {
            return self.live_turn();
        }
        self.screen.as_ref().map_or(self.offline_turn, android::Screen::rotation)
    }

    /// How far a live iOS device's frames turn clockwise to show upright: the API's turn for the
    /// screen shown ([`live_turn_of`]).
    fn live_turn(&self) -> Rotation {
        live_turn_of(self.live.as_ref().map(|l| &*l.shared))
    }

    /// A point on the upright live screen as the device's panel takes it (its pixels as stored),
    /// with the screen edge a drag from the bezel starts on: by the turn and size of the screen
    /// shown, read together ([`device::Shared::view`]).
    fn live_point(&self, p: (f32, f32), edge: Option<ScreenEdge>) -> ((f32, f32), Option<ScreenEdge>) {
        let (turn, raw) = self.live.as_ref().map_or((Rotation::Deg0, None), |l| l.shared.view());
        live_point_of(turn, raw, p, edge)
    }

    /// Whether a device screen is shown (live, or a headless scene's).
    pub fn showing_screen(&self) -> bool {
        self.live.is_some() || self.screen.is_some() || self.offline_screen
    }

    /// The Android Auto head unit shown in the selected phone's place: its pixels and size.
    pub fn car_view(&self) -> Option<(rune::Pixels, (u32, u32))> {
        self.car.view(self.selected.as_deref()?)
    }

    /// Whether the screen shown is the iPhone's CarPlay display: its size, touches and body
    /// ([`scene::body_for`]) are the car display's.
    pub fn carplay_shown(&self) -> bool {
        self.carplay_shown_on(self.live.as_ref().map(|l| &*l.shared))
    }

    /// [`State::carplay_shown`] with the live device's capture state `shared`.
    fn carplay_shown_on(&self, shared: Option<&device::Shared>) -> bool {
        self.offline_carplay.is_some() || shared.is_some_and(|sh| sh.showing_carplay.load(Ordering::Relaxed))
    }

    /// Asks the scanner for a scan now; `poll` applies it when it arrives.
    fn rescan(&self) {
        if let Some(sc) = &self.scan.scanner {
            sc.ask(self.selected.as_deref());
        }
    }

    /// Applies a scan: the device list, the selected AVD and its console, and a (re)connect when
    /// the list changed or one is pending. Returns whether anything shown changed.
    fn apply_scan(&mut self, scan: scan::Scan) -> bool {
        let before: Vec<(String, DeviceState)> = self.devices.iter().map(|d| (d.udid.clone(), d.state)).collect();
        self.devices = scan.devices;
        // A scan taken before a shutdown started here landed still says Booted (#1462).
        self.stopping.overlay_scan(&mut self.devices, Instant::now(), scan.began);
        self.scan_error = scan.error.is_some();
        self.scan.error = scan.error.clone();
        self.scan.sdk_missing = scan.sdk_missing;
        let mut changed = self.devices.iter().map(|d| (d.udid.clone(), d.state)).ne(before) || self.scan.blockers != scan.blockers;
        self.scan.blockers = scan.blockers.clone();
        // A scan that listed devices is the truth about which exist: what the settings keep for
        // one that doesn't (its pop-out's frame and split) goes, so a new device of the same
        // name doesn't open with it.
        if scan.error.is_none() && !self.devices.is_empty() {
            let devices = &self.devices;
            let open = self.popouts.hub.borrow().open_udids();
            self.prefs.current.prune_popouts(|u| devices.iter().any(|d| d.udid == u) || open.iter().any(|o| o == u));
        }
        if let Some(e) = scan.error {
            self.status = Some(e);
        }
        if std::mem::take(&mut self.scan.resolve_pending) {
            // The refresh asked for this scan.
            self.window_busy = None;
            // A query that matches nothing (a device outside the scope, say) selects nothing.
            if let Some(q) = self.selected.clone() {
                match scope::resolve_selection(&self.devices, &scan.running, &q) {
                    Ok(udid) => {
                        self.selected = Some(udid);
                        self.scan.pending_device = None;
                    }
                    Err(_) if q == "booted" => {
                        self.selected = None;
                        self.scan.pending_device = None;
                    }
                    Err(why) => {
                        self.selected = None;
                        self.status = Some(scope::not_found(&q, &why));
                        self.scan.pending_device = Some(q);
                    }
                }
            }
            changed = true;
        } else if self.selected.is_none()
            && let Some(q) = self.scan.pending_device.clone()
            && let Ok(udid) = scope::resolve_selection(&self.devices, &scan.running, &q)
        {
            self.scan.pending_device = None;
            // The "waiting for it" status ([`scope::not_found`]) is answered.
            if self.status.as_deref().is_some_and(|m| m.starts_with("SIMEE_DEVICE: waiting")) {
                self.status = None;
            }
            self.selected = Some(udid);
            self.scan.connect_pending = true;
            changed = true;
        }
        if scan.selected.is_some() && scan.selected == self.selected {
            self.scan.android_for = scan.selected;
            self.scan.android = match scan.android {
                Some(Ok(d)) => Some(d),
                Some(Err(e)) => {
                    self.status = Some(e);
                    None
                }
                None => None,
            };
        }
        if self.screen.as_ref().is_some_and(|sc| !sc.alive()) {
            self.screen = None;
        }
        // A paused device that stopped (here or elsewhere) has nothing to come back to.
        let devices = &self.devices;
        self.paused.retain(|p| p.screen.alive() && devices.iter().any(|d| d.udid == p.screen.udid && d.state == DeviceState::Booted));
        // A stop that never reported back (its job couldn't be sent) leaves nothing to restore to.
        let stopping = &self.stopping;
        self.stopped_paused.retain(|p| stopping.contains(&p.screen.udid));
        if changed || self.scan.connect_pending {
            self.connect();
        }
        changed
    }

    /// Pauses the Android screen shown, keeping it (and its last frame) for a switch back.
    fn pause_screen(&mut self) {
        let Some(mut screen) = self.screen.take() else { return };
        if !screen.alive() {
            return;
        }
        screen.pause();
        self.paused.retain(|p| p.screen.udid != screen.udid);
        self.paused.push(Paused { screen, shape: self.shape, size: self.offline_size });
        if self.paused.len() > PAUSED_LIMIT {
            self.paused.remove(0);
        }
    }

    /// Shows `udid`'s paused screen again: its last frame at once, live frames as the emulator
    /// sends them. False when there's none, or its emulator went away meanwhile.
    fn resume_screen(&mut self, udid: &str) -> bool {
        let Some(i) = self.paused.iter().position(|p| p.screen.udid == udid) else { return false };
        let mut p = self.paused.remove(i);
        let backend = self.android_backend.clone().unwrap_or_default();
        let console = work::Worker::start("simee-android-console", android::lookup(backend, udid.to_owned()), self.outbox.clone());
        p.screen.resume(console, self.visible);
        if !p.screen.alive() {
            return false;
        }
        (self.shape, self.offline_size) = (p.shape, p.size);
        self.screen = Some(p.screen);
        self.status = None;
        self.debug.aim(udid, true);
        self.debug.reload(udid);
        true
    }

    fn connect(&mut self) {
        self.scan.connect_pending = false;
        let Some(info) = self.selected_info().cloned() else { return };
        // Its own window has its connection.
        if self.popouts.is_open(&info.udid) {
            return;
        }
        if self.screen.as_ref().is_some_and(|sc| sc.udid != info.udid) {
            self.pause_screen();
        }
        // The head unit is shown for the device it was started on only.
        self.car.keep_for(&info.udid);
        self.shape = info.kind().map_or(Shape::Rounded, |k| k.profile().shape);
        match info.platform {
            Platform::Ios => {
                self.screen = None;
                if self.ctx.is_none() {
                    self.ctx = Some(device::open_context());
                }
                let (Some(Ok(ctx)), Some(waker)) = (&self.ctx, self.waker.clone()) else { return };
                if self.live.as_ref().is_some_and(|l| l.udid == info.udid) {
                    return;
                }
                self.live = None;
                if info.state == DeviceState::Booted {
                    match Live::connect(ctx, &info.udid, self.native.clone(), waker) {
                        Ok(live) => {
                            live.set_visible(self.visible);
                            live.shared.set_outbox(self.outbox.clone());
                            self.debug.data_path = Some(live.data_path());
                            self.live = Some(live);
                            self.status = None;
                            self.debug.aim(&info.udid, false);
                            self.debug.reload(&info.udid);
                        }
                        Err(e) => self.status = Some(e),
                    }
                }
            }
            Platform::Android => {
                self.live = None;
                if self.screen.as_ref().is_some_and(|sc| sc.udid == info.udid && sc.alive()) {
                    return;
                }
                self.screen = None;
                if info.state == DeviceState::Booted && self.resume_screen(&info.udid) {
                    // Its log and running instance, without waiting for the periodic scan.
                    self.rescan();
                    return;
                }
                // The AVD is resolved on the scanner thread (it reads its config): wait for a
                // scan of this one, unless the last one already failed to resolve it.
                let Some(device) = self.scan.android.clone().filter(|d| d.info.udid == info.udid) else {
                    if self.scan.android_for.as_deref() != Some(info.udid.as_str()) {
                        self.scan.connect_pending = true;
                        self.rescan();
                    }
                    return;
                };
                if let Ok(p) = device.profile() {
                    self.shape = p.shape;
                }
                if let Ok(size) = device.screen_size() {
                    self.offline_size = size;
                }
                let dir = device.avd.as_ref().map(|a| a.dir.clone());
                if info.state == DeviceState::Booted
                    && let Some(dir) = dir
                {
                    // The worker looks the AVD up for each job: this scan's copy goes stale
                    // when the AVD starts, stops or restarts elsewhere.
                    let backend = self.android_backend.clone().unwrap_or_default();
                    // What its display socket reads: an older emu takes no `touches` (#1176).
                    let input_version = device.running.as_ref().map_or(1, |r| backend.display_input_version(r));
                    let find = android::lookup(backend, info.udid.clone());
                    let console = work::Worker::start("simee-android-console", find, self.outbox.clone());
                    match android::Screen::open(
                        &info.udid,
                        dir,
                        android::stream_max_width(self.offline_size),
                        console,
                        android::surfaces_wanted(),
                    ) {
                        Ok(sc) => {
                            sc.set_input_version(input_version);
                            sc.set_visible(self.visible);
                            self.screen = Some(sc);
                            self.status = None;
                            // The sidebar's pane on screen, for this device (#662).
                            self.debug.aim(&info.udid, true);
                            self.debug.reload(&info.udid);
                        }
                        Err(e) => self.status = Some(e),
                    }
                }
            }
        }
    }

    /// Runs `job` as `udid`'s job on a thread of its own (booting and shutting down block for
    /// seconds); `poll` reports it and refreshes the list when it's done. One job per device: while
    /// one runs, another for that device is refused (the status line says so) and returns false.
    fn run_job(&mut self, udid: &str, label: &'static str, job: impl FnOnce() -> Result<(), String> + Send + 'static) -> bool {
        match self.jobs.start(udid, label, Box::new(job), self.waker.clone()) {
            Ok(()) => true,
            Err(running) => {
                self.status = Some(format!("Wait for {running} to finish"));
                false
            }
        }
    }

    /// A shutdown of `udid` started here (#1462): from this frame on its row reads "Shutting
    /// Down" (under "Not running"), and every view that follows the device's state (the stage, the
    /// toolbar, split panes, pop-outs, linked devices, the record button) lets go of it now, not on
    /// the next scan. The device on the stage lets go of its screen; the inspector panes stop
    /// reading it.
    pub fn stop_started(&mut self, udid: &str) {
        let now = Instant::now();
        let was = self.devices.iter().find(|d| d.udid == udid).map_or(DeviceState::Booted, |d| d.state);
        self.stopping.start(udid, was, now);
        self.stopping.overlay(&mut self.devices, now);
        self.drop_stale_device_status();
        if self.debug_target().is_some_and(|(u, _)| u == udid)
            && let Some(screen) = self.release_screen()
        {
            // Off the UI thread, as a restart's is.
            let _ = std::thread::Builder::new().name("simee-release-screen".into()).spawn(move || drop(screen));
        }
        // A paused screen of it has nothing to come back to once it's down; kept until then.
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.paused).into_iter().partition(|p| p.screen.udid == udid);
        self.paused = kept;
        self.stopped_paused.retain(|p| p.screen.udid != udid);
        self.stopped_paused.extend(gone);
    }

    /// Clears the device-scoped status line ([`State::status_device`]) once its device is no longer
    /// the selected, running one: stopped, stopping or another selected. Whether it changed.
    pub fn drop_stale_device_status(&mut self) -> bool {
        let Some((udid, msg)) = self.status_device.clone() else { return false };
        let running =
            self.selected.as_deref() == Some(&udid) && self.devices.iter().any(|d| d.udid == udid && d.state == DeviceState::Booted);
        if running {
            return false;
        }
        self.status_device = None;
        if self.status.as_deref() == Some(&msg) {
            self.status = None;
            return true;
        }
        false
    }

    /// `udid`'s shutdown from here ended: stopped at once when it worked (before the rescan
    /// says so); a failed one shows the device as it was (it still runs) until the next scan.
    pub fn stop_finished(&mut self, udid: &str, worked: bool) {
        let now = Instant::now();
        let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.stopped_paused).into_iter().partition(|p| p.screen.udid == udid);
        self.stopped_paused = rest;
        if !worked {
            // Refused: the device still runs, so its paused screen comes back.
            self.paused.extend(mine);
        }
        if let Some(was) = self.stopping.finished(udid, worked, now) {
            self.devices.iter_mut().filter(|d| d.udid == udid && d.state == DeviceState::ShuttingDown).for_each(|d| d.state = was);
        }
        self.stopping.overlay(&mut self.devices, now);
    }

    /// Lets go of the device on the stage without stopping it (a restart stops and boots it
    /// itself): an iOS device's connection closes here; an Android screen is handed back, to be
    /// dropped off the UI thread. The next scan after the job connects it again.
    fn release_screen(&mut self) -> Option<android::Screen> {
        drop(self.live.take());
        self.sized_for = None;
        self.screen.take()
    }

    /// A device's name for status lines (its UDID or AVD name when it's no longer listed).
    fn device_name(&self, udid: &str) -> String {
        self.devices.iter().find(|d| d.udid == udid).map_or_else(|| udid.to_owned(), list::display_name)
    }
}

fn init() -> State {
    // Every test window's API calls resolve the test process's private state directory (#1565).
    #[cfg(test)]
    state_dir::tests::isolate();
    let (view3d, view3d_status) = scene::Toggle::from_process();
    State {
        devices: Vec::new(),
        selected: std::env::var("SIMEE_DEVICE").ok(),
        pixels: Pixels::new(),
        native: NativeSurface::new(),
        live: None,
        screen: None,
        paused: Vec::new(),
        stopped_paused: Vec::new(),
        shape: Shape::Rounded,
        held: None,
        jobs: jobs::Jobs::default(),
        booter: None,
        api: sim_api::call_method,
        window_busy: None,
        list: list::Ui::default(),
        scan_error: false,
        mark: mark::Clock::default(),
        status: view3d_status,
        scripted: is_scripted(std::env::args()),
        presenting: false,
        debug: debug::Debug::default(),
        socket: None,
        socket_error: None,
        actions: vec![Action::Refresh],
        inputs: Vec::new(),
        offline: false,
        offline_screen: false,
        offline_size: (1206, 2622),
        offline_turn: Rotation::Deg0,
        offline_carplay: None,
        car: car::Slot::default(),
        ctx: None,
        android_backend: None,
        hud: hud::Hud::default(),
        record: record::Main::default(),
        player: player::Player::default(),
        share: share::Share::default(),
        hud_scene: None,
        overlays: overlays::Overlays::default(),
        scan: scan::Main::default(),
        status_device: None,
        outbox: work::Outbox::default(),
        waker: None,
        links: Default::default(),
        sized_for: None,
        drawn_turn: Rotation::Deg0,
        fitted_bleed: [0.0; 2],
        fitted_to: None,
        visible: true,
        focused: true,
        stylus: stylus::Stylus::default(),
        fingers: two_fingers::Fingers::default(),
        wheel: wheel_scroll::Wheel::default(),
        nav: vision_nav::Nav::default(),
        screen_points: (0.0, 0.0),
        bezel: bezel::Bezel::default(),
        scene: scene::Live { view3d, ..scene::Live::default() },
        look: look::Look::default(),
        media: std::env::var("SIMEE_MEDIA").is_ok_and(|v| v == "1"),
        previews: shot_preview::Previews::default(),
        prefs: settings::Store::default(),
        panes: panes::Panes::default(),
        resources: resources::Resources::default(),
        stopping: Default::default(),
        tooling: tooling_pane::Tooling::default(),
        health: health::Health::default(),
        perf: perf_pane::Perf::default(),
        storyboard: storyboard::State::default(),
        popouts: popout::Popouts::default(),
        settings_ui: settings_window::Main::default(),
        shortcuts: shortcuts::Ui::default(),
        admission: admission::Gate::default(),
        lease: lease_notice::Watch::default(),
        foreground: device_header::Watch::default(),
        ripple: ripple::Ripples::default(),
        thumbs: thumbs::Thumbs::default(),
        new_device: new_device::NewDevice::default(),
        sidebar: sidebar::Live::default(),
        dark: true,
        device_menu: device_menu::DeviceMenu::default(),
        palette: palette::Palette::default(),
        tool_ui: registry::Ui::default(),
        layout: layouts::Layout::default(),
        layouts: layouts::Ui::default(),
        tabs: tabs::Ui::default(),
        split: split_view::SplitView::default(),
    }
}

impl logs::LogHost for State {
    fn log_data(&self) -> &debug::Debug {
        &self.debug
    }

    fn log_edit(&mut self) -> &mut logs::LogView {
        &mut self.debug.log_view
    }
}

impl debug::Queue for State {
    fn queue(&mut self, a: Action) {
        self.actions.push(a);
    }

    fn pin(&mut self, tool: &tools::Tool) {
        registry::toggle_favorite(self, tool);
    }

    fn ask(&mut self, tool: &tools::Tool) {
        palette::confirm(self, tool);
    }
}

impl requests::Streams for State {
    fn requests(&mut self) -> &mut requests::Stream {
        &mut self.debug.requests
    }

    fn stream(&self) -> &requests::Stream {
        &self.debug.requests
    }

    fn ask_first(&mut self, tool: crate::tools::Tool) {
        crate::palette::confirm(self, &tool);
    }
}

impl State {
    /// The running device on the stage the data views are for: iOS's live connection or Android's
    /// screen, with whether it's Android.
    fn debug_target(&self) -> Option<(String, bool)> {
        match (&self.live, &self.screen) {
            (Some(live), _) => Some((live.udid.clone(), false)),
            (None, Some(sc)) => Some((sc.udid.clone(), true)),
            (None, None) => None,
        }
    }
}

/// `init()` for the binary's startup: the layout `SIMEE_LAYOUT` names. `init()` itself doesn't
/// read `SIMEE_LAYOUT`, so tests don't see the host's.
fn init_startup() -> State {
    let mut s = init();
    s.settings_ui.layout_env = layouts::Layout::env();
    if let Some(layout) = layouts::Layout::from_env() {
        s.layout = layout;
    }
    s
}

/// The window's state from its saved settings, in `layout` (`SIMEE_LAYOUT`'s) or else the saved one.
#[cfg_attr(feature = "hot", allow(dead_code))]
fn init_with(store: settings::Store, layout: Option<layouts::Layout>) -> State {
    let mut s = init();
    panes::restore(&mut s, store);
    s.layout = layout.unwrap_or_else(|| layouts::Layout::saved(&s.prefs.current.layout));
    sim_core::device_groups::tidy(&mut s.prefs.current.device_groups);
    split_view::restore(&mut s);
    s.prefs.current.tool_layout.tidy();
    s
}

fn info(udid: &str, name: &str, device_type: &str, runtime: &str, state: DeviceState) -> DeviceInfo {
    let runtime_id = format!("com.apple.CoreSimulator.SimRuntime.{runtime}");
    let device_type_id = format!("com.apple.CoreSimulator.SimDeviceType.{device_type}");
    let kind = sim_core::form_factor::apple_kind(&device_type_id, &runtime_id);
    DeviceInfo {
        udid: udid.into(),
        name: name.into(),
        state,
        runtime_id,
        device_type_id,
        available: true,
        platform: Platform::Ios,
        form_factor: None,
        sub_platform: None,
        runner: None,
        physical: false,
    }
    .with_kind(kind)
}

fn android_info(udid: &str, form_factor: FormFactor, image: &str, state: DeviceState) -> DeviceInfo {
    // An AVD made for a hardware definition carries its name (`hw.device.name`): the demo's Pixels do.
    let device_type = if udid.starts_with("pixel_") { udid } else { "custom" };
    DeviceInfo {
        udid: udid.into(),
        name: udid.into(),
        state,
        runtime_id: format!("system-images;{image};arm64-v8a"),
        device_type_id: device_type.into(),
        available: true,
        platform: Platform::Android,
        form_factor: None,
        sub_platform: None,
        runner: None,
        physical: false,
    }
    .with_kind(Kind::new(Platform::Android, form_factor).ok())
}

/// A synthetic screen of `w` x `h` for headless scenes.
fn gradient(s: &mut State, w: u32, h: u32) {
    s.offline_size = (w, h);
    s.pixels.set(w, h, synthetic_rgba(w, h));
}

/// The synthetic screen's pixels: a gradient of `w` x `h`.
fn synthetic_rgba(w: u32, h: u32) -> Vec<u8> {
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            rgba.extend_from_slice(&[(x * 255 / w) as u8, (y * 255 / h) as u8, 200, 255]);
        }
    }
    rgba
}

/// Fixed data and a synthetic screen for snapshots and tests.
fn demo(s: &mut State) {
    s.offline = true;
    s.offline_screen = true;
    s.actions.clear();
    s.devices = vec![
        info("A1", "iPhone 17", "iPhone-17", "iOS-26-5", DeviceState::Booted),
        info("B2", "iPhone 17 Pro Max", "iPhone-17-Pro-Max", "iOS-26-5", DeviceState::Shutdown),
        info("D4", "iPad Pro 11-inch (M4)", "iPad-Pro-11-inch-M4", "iOS-26-5", DeviceState::Shutdown),
        info("C3", "iPhone 18 Pro", "iPhone-18-Pro", "iOS-27-0", DeviceState::Shutdown),
        info("E5", "Apple Watch Series 10 (46mm)", "Apple-Watch-Series-10-46mm", "watchOS-26-0", DeviceState::Shutdown),
        info("F6", "Apple TV 4K (3rd generation)", "Apple-TV-4K-3rd-generation-4K", "tvOS-26-0", DeviceState::Shutdown),
        info("G7", "Apple Vision Pro", "Apple-Vision-Pro", "xrOS-26-0", DeviceState::Shutdown),
        android_info("pixel_9", FormFactor::Phone, "android-36;google_apis", DeviceState::Booted),
        android_info("pixel_fold", FormFactor::Foldable, "android-36;google_apis", DeviceState::Shutdown),
        android_info("pixel_tablet", FormFactor::Tablet, "android-36;google_apis", DeviceState::Shutdown),
        android_info("wear_round", FormFactor::Watch, "android-34;android-wear", DeviceState::Shutdown),
        android_info("google_tv", FormFactor::Tv, "android-34;google-tv", DeviceState::Shutdown),
        android_info("automotive", FormFactor::Auto, "android-34;android-automotive", DeviceState::Shutdown),
    ];
    s.selected = Some("A1".into());
    gradient(s, 402, 874);
    s.debug.overlays = vec![(2, true)];
    s.debug.text_size = 3;
    s.debug.processes = vec![
        sim_debug::process::Process {
            pid: 412,
            ppid: 1,
            cpu: 7.5,
            rss_kb: 612_000,
            elapsed: "10:00".into(),
            name: "SpringBoard".into(),
            path: "/x/SpringBoard".into(),
        },
        sim_debug::process::Process {
            pid: 980,
            ppid: 1,
            cpu: 1.2,
            rss_kb: 88_000,
            elapsed: "01:00".into(),
            name: "Preferences".into(),
            path: "/x/Preferences".into(),
        },
    ];
    s.debug.connections = vec![sim_debug::net::Connection {
        pid: 980,
        process: "nsurlsessiond".into(),
        protocol: "TCP".into(),
        local: "10.0.0.2:51000".into(),
        remote: "17.253.4.125:443".into(),
        state: "ESTABLISHED".into(),
        ..Default::default()
    }];
    s.debug.traffic = vec![sim_debug::net::Traffic { pid: 980, process: "nsurlsessiond".into(), bytes_in: 1_400_000, bytes_out: 52_000 }];
    s.debug.containers = vec![sim_debug::storage::App {
        bundle_id: "com.example.playground".into(),
        data: Some("Containers/Data/Application/X".into()),
        bundle: None,
        data_bytes: 3 << 20,
        bundle_bytes: 0,
    }];
    s.debug.log_view.logs = vec!["2026-11-22 01:00:00.000 Df SpringBoard[412:1] launched".into()];
}

/// The demo data with one device selected and running.
fn select_running(s: &mut State, udid: &str, (w, h): (u32, u32), shape: Shape) {
    demo(s);
    for d in &mut s.devices {
        d.state = if d.udid == udid { DeviceState::Booted } else { DeviceState::Shutdown };
    }
    s.selected = Some(udid.into());
    s.shape = shape;
    // An Android device's guest log, not the iPhone's.
    s.debug.log_view.logs = vec![
        "[    0.000000] Booting Linux on physical CPU 0x0000000000".into(),
        "[    0.871529] init: init first stage started!".into(),
        "[    8.431130] init: Encryption policy of /data/incremental set".into(),
        "[   22.104210] init: starting service 'adbd'...".into(),
    ];
    gradient(s, w, h);
}

fn empty(s: &mut State) {
    s.offline = true;
    s.actions.clear();
    s.selected = None;
}

/// The headless `api-unserved` scene (#725): the demo with a `SIMEE_SOCKET` too long for a socket,
/// so the API row is red and its tooltip, like the status line, says why.
fn api_unserved_scene(s: &mut State) {
    demo(s);
    serve_api(s, std::path::PathBuf::from(format!("/tmp/{}/simee.sock", "lane".repeat(30))));
}

/// The headless `light` scene: the demo in the light theme, for the columns' tones and hairlines
/// there (#607).
fn light_scene(s: &mut State) {
    demo(s);
    s.dark = false;
}

/// The headless `light-panes-hidden` scene: both panes closed in the light theme, their toggles
/// docked on the stage's edges.
fn light_panes_hidden_scene(s: &mut State) {
    panes::panes_hidden_scene(s);
    s.dark = false;
}

/// `android-light`: the Android phone's panel, its tools, in the light theme.
fn android_light_scene(s: &mut State) {
    bodies::android_scene(s);
    s.dark = false;
}

/// A headless scene's CarPlay display on (the synthetic car display) or off (the iPhone's
/// screen it showed before).
fn show_offline_carplay(s: &mut State, on: bool) {
    match (on, s.offline_carplay) {
        (true, None) => {
            s.offline_carplay = Some(s.offline_size);
            gradient(s, sim_core::carplay::WIDTH, sim_core::carplay::HEIGHT);
        }
        (false, Some((w, h))) => {
            s.offline_carplay = None;
            gradient(s, w, h);
        }
        _ => {}
    }
}

/// Whether `argv` runs a `--window-script` (#251): Rune drives that window from the script, so it
/// looks live but isn't one to click.
fn is_scripted(argv: impl IntoIterator<Item = String>) -> bool {
    argv.into_iter().any(|a| a == "--window-script" || a.starts_with("--window-script="))
}

/// What a scripted window says on its stage, so nobody mistakes it for an interactive one.
pub const SCRIPTED_NOTE: &str = "Scripted run (--window-script): this window follows its script; don't expect real clicks or keys to work.";

fn headless() -> bool {
    std::env::args().any(|a| {
        matches!(a.as_str(), "--snap" | "--tree" | "--script" | "--list-scenes" | "--video" | "--out" | "--strip" | scene::script::FLAG)
            || a.starts_with("--scene-script=")
    })
}

/// `--scene-script FILE` (#2153): read the script, plan it for the scene's selected device and
/// play it through once before any window, hand the plan to the first poll, and give Rune the rest
/// of the flags (and the script's length, [`scene::script::rune_args`]). A missing, unreadable or
/// invalid script, one the scene can't play (a `flip` with no device selected) or one with no
/// capture to play into is an error, which `main` ends the run on with exit status 2 before Rune
/// starts, so no capture or state folder is left half-made.
fn scene_script_args(argv: Vec<String>) -> Result<Vec<String>, String> {
    let Some(path) = scene::script::path_in(&argv)? else { return Ok(argv) };
    if !scene::script::captures(&argv) {
        return Err("plays only into a headless capture: add --video, --out, --frames or --snap".into());
    }
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
    let script = scene::script::load(&text).map_err(|e| format!("{path}: {e}"))?;
    let device = if scene::script::needs_device(&script) { scene_selects(&argv) } else { None };
    let plan = scene::script::prepare(&script, device.as_deref()).map_err(|e| format!("{path}: {e}"))?;
    let total_ms = plan.total_ms;
    scene::script::set_pending(plan);
    Ok(scene::script::rune_args(argv, total_ms))
}

/// The device the run's `--scene` selects (or `SIMEE_DEVICE`, a run with no scene), from a window
/// state of its own that the scene sets up: what the first poll will see.
fn scene_selects(argv: &[String]) -> Option<String> {
    let mut s = init();
    let name = argv.iter().position(|a| a == "--scene").and_then(|i| argv.get(i + 1));
    if let Some(make) = name.and_then(|n| scene_sets().into_iter().flat_map(|(_, set)| set.iter()).find(|(m, _)| m == n)) {
        (make.1)(&mut s);
    }
    s.selected.clone()
}

/// Rune's flags for this run: the process's own, and `--settle` added to a capture that lacks it.
/// A `--snap` or `--tree`: the panes' width-dependent layout no longer needs it (the view reads
/// `Cx::window_size`, #1364), but 22 of the 382 scenes still differ on their first frame, each
/// from a layout read back through `on_layout`: the virtualized device lists and grids
/// (`list-many`, `layout-grid-*`), the overlays' ruler and loupe, and the split panes' titles,
/// which fit their buttons to each pane's width as laid out (`split-*`; the panes themselves are
/// in place on the first frame, #851). A `--video`, `--frames`, `--out` or `--strip` (#2163): with
/// it Rune holds every captured frame at its own virtual time until [`settle_ready`] says the
/// content for that time is drawn, so frame N shows time N's content and two runs match.
fn rune_args(argv: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut argv: Vec<String> = argv.into_iter().collect();
    let capture = argv.iter().any(|a| matches!(a.as_str(), "--snap" | "--tree" | "--video" | "--frames" | "--out" | "--strip"));
    if capture && !argv.iter().any(|a| a == "--settle") {
        argv.push("--settle".into());
    }
    argv
}

/// How long a headless `--settle` capture waits on [`settle_ready`] for one frame before it draws
/// what there is; Rune reports a frame that timed out on stderr and in `--clip-out`'s summary.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(5);

/// Rune's `App::settle_ready` (#2163, anomalyco/rune#4086): whether everything drawn for the
/// frame's virtual time has arrived. What arrives late in this window is a recording's frame from
/// its decoder thread (`player.rs`); the live devices' frames, the 3D view's textures (sampled
/// from the frame's own backdrop) and a `--scene-script`'s calls (landed by `poll` at their own
/// time) are drawn in the frame that asks for them.
fn settle_ready(s: &State) -> bool {
    s.player.settled()
}

fn setup(s: &mut State, waker: Waker) {
    s.native.set_waker(waker.clone());
    s.previews.connect(waker.clone());
    s.outbox = work::Outbox::new(Some(waker.clone()));
    s.bezel.set_outbox(s.outbox.clone());
    // A client's scene_set wakes the window, so it draws the change now and not at the next rescan.
    let wake = waker.clone();
    sim_api::scene::on_change(move || wake());
    s.waker = Some(waker);
    if s.offline || headless() {
        s.offline = true;
        return;
    }
    s.android_backend = Some(sim_android::Android::from_env());
    s.booter = Some(live_booter(s.android_backend.clone()));
    // Devices are listed on the scanner thread, so the window paints before the simulator
    // service has answered. Android devices start and stop outside this window (the CLI,
    // AutoMobile, a crash): it rescans every two seconds, following the selected device's
    // guest console.
    // The API calls the window makes itself (edge touches, the debug pane, CarPlay) and the socket
    // it serves use the scoped set too (#554).
    if let Ok(scope) = scope::Scope::from_env() {
        scope.apply_to_api();
    }
    if let Some(w) = s.waker.clone() {
        match scan::Scanner::start(Duration::from_secs(2), w) {
            Ok(sc) => s.scan.scanner = Some(sc),
            Err(e) => s.status = Some(format!("device scanner: {e}")),
        }
    }
    if let Some(w) = s.waker.clone() {
        s.debug.start(w.clone());
        s.record.rec.start(w.clone());
        s.player.connect(w.clone());
        s.share.start(w.clone());
        s.resources.connect(w.clone());
        s.tooling.connect(w.clone());
        s.health.connect(w.clone());
        s.perf.connect(w.clone());
        s.new_device.connect(w.clone());
        s.device_menu.connect(w.clone());
        s.thumbs.connect(w.clone());
        s.admission.connect(w);
    }
    // The window also serves the API, so scripts can drive the device it shows.
    let socket = std::env::var_os("SIMEE_SOCKET").map_or_else(sim_api::desktop_socket, std::path::PathBuf::from);
    serve_api(s, socket);
    // Recordings that wait for the transcode (a take whose owner ended, a worker that crashed) get a worker.
    sim_api::record_startup_scan();
}

/// Serves the API on `socket`, or keeps why it can't (a path too long for a socket, #725) for the
/// API row and its tooltip, and says so on the status line and in the log.
pub fn serve_api(s: &mut State, socket: std::path::PathBuf) {
    // The API's identity says this is the desktop: `simee serve` reaches its camera feeds by it.
    sim_api::set_app(sim_api::DESKTOP_APP);
    match sim_api::serve_in_background(socket.clone()) {
        Ok(()) => s.socket = Some(socket.display().to_string()),
        Err(e) => {
            let why = format!("API socket {}: {e}", socket.display());
            eprintln!("simee-desktop: {why}");
            s.socket_error = Some(e.to_string());
            s.status = Some(why);
        }
    }
}

/// The window went off screen or came back: a hidden window's Android screen reads no frames, and
/// its iOS device's capture thread parks.
fn on_visibility(s: &mut State, visible: bool, tx: &mut Tx) {
    s.visible = visible;
    if visible && s.prefs.current.frame_rate {
        // Its framerate HUD resumes sampling at once.
        tx.wake_after(std::time::Duration::from_millis(1));
    }
    if let Some(sc) = &s.screen {
        sc.set_visible(visible);
    }
    if let Some(live) = &s.live {
        live.set_visible(visible);
    }
    split_view::set_visible(s, visible);
}

/// The window gained or lost the keyboard focus; gaining it lets the next poll ask a foldable for
/// its hinge again.
fn on_focus(s: &mut State, focused: bool, tx: &mut Tx) {
    s.focused = focused;
    if focused {
        tx.wake_after(Duration::ZERO);
    } else {
        vision_nav::focus_lost(s);
    }
}

/// The status line when a phone-only input (home, lock, ⌘V, rotate, fold) arrives while the Android Auto head
/// unit shows in the phone's place: it is dropped, not sent to the hidden phone (#1969).
const HEAD_UNIT_SHOWS: &str = "The Android Auto head unit is showing: turn it off to use the phone";

/// Whether the Android Auto head unit shows in the Android phone's place, so a phone-only input
/// is dropped; the status line says why when it is.
fn head_unit_hides_phone(s: &mut State) -> bool {
    let hides = s.screen.is_some() && s.car_view().is_some();
    if hides {
        s.status = Some(HEAD_UNIT_SHOWS.into());
    }
    hides
}

/// Presses a button: on iOS now, releasing it on a later frame; on Android as one key tap.
fn press_button(s: &mut State, button: Button, t: f64, tx: &mut Tx) {
    if head_unit_hides_phone(s) {
        return;
    }
    if let Some(sc) = &s.screen {
        match button.android_key() {
            Some(key) => {
                if let Err(e) = sc.key(key) {
                    s.status = Some(controls::failure(button.as_str(), e));
                }
            }
            None => s.status = Some(format!("the {} button doesn't exist on Android", button.as_str())),
        }
        return;
    }
    let Some(live) = &s.live else { return };
    if let Some((held, _)) = s.held.take() {
        live.button(held, Direction::Up);
    }
    live.button(button, Direction::Down);
    s.held = Some((button, t + 0.06));
    tx.wake_after(Duration::from_millis(60));
}

/// A foldable toolbar button, as stock's fold controls: fold shows the folded screen (a fold-in
/// shut, a dual-screen folded back), unfold lays it flat, half open stands it like a book. The
/// screen then streams at the folded screen's size, so the view resizes with it.
fn fold_to(d: &sim_android::Device, posture: Posture) -> Result<(), String> {
    match posture {
        Posture::Closed => d.fold_display(true),
        Posture::HalfOpened => d.posture(sim_core::fold::StockPosture::HalfOpen),
        Posture::Opened => d.fold_display(false),
    }
}

/// The job label of an iPhone Duo's toolbar fold: a posture change while it runs.
pub const FOLDING: &str = "Folding…";

/// Folds an iPhone Duo through the API's `fold` (SpringBoard sweeps its hinge: a second or two),
/// off the UI thread; the capture thread then shows the screen in use. It is the device's job: a
/// fold while that device's CarPlay attaches waits for the attach to finish.
fn apple_fold(s: &mut State, udid: String, posture: Posture) {
    let call = s.api;
    s.run_job(&udid.clone(), FOLDING, move || {
        let params = serde_json::json!({"device": udid, "posture": posture});
        call(&mut sim_api::Session::default(), "fold", &params).map(drop)
    });
}

/// Queues a console action for the selected Android device on its console worker; failures go
/// to the status line when it finishes.
fn android_action(s: &State, f: impl FnOnce(&sim_android::Device) -> Result<(), String> + Send + 'static) {
    if let Some(sc) = &s.screen {
        sc.console(move |d| f(d).map(|()| None));
    }
}

/// ⌘V on an Android screen: types `text` into the focused field on the console worker, as the
/// API's `type` does (US keys as key events, anything else pasted through the guest clipboard),
/// however long it is up to the API's cap. A text over it, or one the device can't take, says so
/// on the status line instead of being cut short.
fn android_paste(s: &mut State, text: &str) {
    if text.is_empty() {
        return;
    }
    if s.car_view().is_some() {
        s.status = Some(HEAD_UNIT_SHOWS.into());
        return;
    }
    if let Err(e) = sim_core::paste::check_length(text) {
        s.status = Some(e);
        return;
    }
    let (Some(sc), Some(backend)) = (&s.screen, s.android_backend.clone()) else { return };
    let text = text.to_owned();
    sc.console(move |d| {
        let mode = sim_core::textedit::TypeMode::Auto;
        d.check_type(&backend, &text, mode)?;
        d.type_text_as(&backend, &text, mode, true, sim_android::PASTE_SETTLE).map(|_| None)
    });
}

/// Rotates the Android device on the console worker; the status line gets the rotate's note when
/// the guest didn't follow the turn.
fn android_rotate(s: &State) {
    if let (Some(sc), Some(backend)) = (&s.screen, s.android_backend.clone()) {
        sc.console(move |d| d.rotate(&backend).map(|r| r.note));
    }
}

/// Keeps only the newest of each run of pointer moves queued between two polls: a frame's worth
/// of moves is one sample (iOS drops moves under ~16 ms apart anyway, so sending them all could
/// lose the last one), and downs, ups and keys keep their order.
fn coalesce_moves(inputs: Vec<Input>) -> Vec<Input> {
    let mut out: Vec<Input> = Vec::with_capacity(inputs.len());
    for input in inputs {
        if let (Input::Move(..), Some(Input::Move(..)))
        | (Input::Hover(..), Some(Input::Hover(..)))
        | (Input::Companion(.., Phase::Move), Some(Input::Companion(.., Phase::Move)))
        | (Input::Edge(.., Phase::Move, _), Some(Input::Edge(.., Phase::Move, _))) = (&input, out.last())
        {
            out.pop();
        }
        out.push(input);
    }
    out
}

fn poll(s: &mut State, t: f64, tx: &mut Tx) -> bool {
    // A landed admission check queues its boot (or shows its sheet) before the actions run.
    let mut changed = admission::poll(s);
    changed |= new_device::poll(s);
    changed |= device_menu::poll(s, tx);
    changed |= link_control::poll(s);
    changed |= lease_notice::poll(s, tx);
    changed |= device_header::poll(s, tx, (t * 1000.0) as u64);
    if let Some(note) = s.car.take_ended() {
        s.status = Some(note.into());
        changed = true;
    }
    changed |= thumbs::poll(s);
    changed |= timeline::poll(s);
    changed |= events::poll(s, tx);
    changed |= view::close_stale_menu(s);
    changed |= host_look::follow_system(s);
    // Before this poll's scan lands: what Return boots is what the list showed.
    list::keep_highlight(s);
    if let Some((button, due)) = s.held
        && t >= due
    {
        s.held = None;
        s.live.iter().for_each(|l| l.button(button, Direction::Up));
    }
    for action in std::mem::take(&mut s.actions) {
        changed = true;
        if action == Action::ToggleView3d {
            toggle_view3d(s);
            // The stage's screen is the scene's texture (#954): it lands where it goes in full
            // from the first frame, not faded in from black or sliding there on a spring.
            tx.instant();
            continue;
        }
        if action == Action::ToggleCarPlay {
            toggle_carplay(s);
            continue;
        }
        if action == Action::ToggleCar {
            toggle_car(s);
            continue;
        }
        if let Action::Link(op) = action {
            link_control::perform(s, op);
            continue;
        }
        if let Action::View3d(c) = action {
            s.scene.view3d.view.back = scene::shows_back(s);
            s.scene.view3d.view.command(c, t);
            continue;
        }
        if let Action::Pane(pane) = action {
            panes::sliding(s, tx, |s| sidebar::select(s, pane, panes::Cause::Button));
            continue;
        }
        if let Action::TogglePane(pane) = action {
            panes::sliding(s, tx, |s| sidebar::toggle(s, pane, panes::Cause::Button));
            continue;
        }
        if let Action::Overlay(c) = action {
            overlays::apply(s, c);
            continue;
        }
        if let Action::Record(op) = action {
            record::apply_main(s, op);
            continue;
        }
        if let Action::Playback(op) = action {
            player::apply(s, op);
            continue;
        }
        if let Action::Share(op) = action {
            share::apply_main(s, op, tx);
            continue;
        }
        // Headless scenes and tests load nothing, but the pane on screen still says what's shown.
        if s.offline
            && let Action::Debug(debug::DebugAction::Showing(pane)) = action
        {
            s.debug.pane = pane;
            continue;
        }
        // Another device was chosen: the "waiting for it" status is answered.
        if matches!(action, Action::Select(_)) && s.status.as_deref().is_some_and(|m| m.starts_with("SIMEE_DEVICE: waiting")) {
            s.status = None;
        }
        if popout::perform(s, &action, tx) {
            continue;
        }
        if s.offline {
            // Headless scenes and tests: a selection, boots when they gave a booter, and the
            // Recordings pane's changes, which reach an API worker when a test started one
            // (a scene has none, so nothing is called).
            match action {
                Action::Debug(debug::DebugAction::Recordings(op)) => s.debug.recordings_do(op),
                // Plays only where a test gave the player a source (a scene has none).
                Action::OpenRecording(id) if s.player.can_open() => player::open(s, &id),
                Action::Select(udid) => {
                    split_view::before_select(s, &udid);
                    s.selected = Some(udid);
                }
                Action::Boot(udid) if s.booter.is_some() => boot_device(s, &udid),
                Action::BootNow(udids) if s.booter.is_some() => boot(s, &udids),
                _ => {}
            }
            continue;
        }
        match action {
            Action::Refresh => {
                s.scan.resolve_pending = true;
                s.scan.connect_pending = true;
                if s.scan.scanner.is_some() {
                    s.window_busy = Some("Refreshing…");
                }
                s.rescan();
            }
            Action::Select(udid) => {
                if s.selected.as_ref() != Some(&udid) {
                    // The log of the device switched away from, until the next read brings this one's.
                    s.debug.log_view.logs.clear();
                    stylus_off(s);
                }
                // The focused pane shows it; the device it showed keeps its connection when
                // another pane still shows it ([`split_view`]).
                split_view::before_select(s, &udid);
                s.selected = Some(udid);
                s.scan.pending_device = None;

                if let Some(sc) = &s.scan.scanner {
                    sc.follow(s.selected.as_deref());
                }
                s.connect();
            }
            Action::Boot(udid) => boot_device(s, &udid),
            Action::BootNow(udids) => boot(s, &udids),
            Action::Shutdown => {
                if let Some(live) = s.live.take() {
                    // Off the UI thread: the CarPlay hook ahead of the shutdown can take ~30 s, so the
                    // connection closes here and the API's `shutdown` (the same step) runs as a job.
                    let udid = live.udid.clone();
                    drop(live);
                    let device = udid.clone();
                    if s.run_job(&udid, jobs::SHUTTING_DOWN, move || {
                        // The device's keyboard restore (#1244) runs before it stops, not under
                        // the shutdown, even with a second pane still holding the device.
                        keyboard_follow::restore_before_stop(&device);
                        let params = serde_json::json!({"device": device, "platform": "ios"});
                        sim_api::call_method(&mut sim_api::Session::default(), "shutdown", &params).map(drop)
                    }) {
                        s.stop_started(&udid);
                    }
                }
                // A device with a job running (its boot still waiting for the guest) keeps its
                // screen: the shutdown is refused, so the screen isn't dropped for nothing.
                let running = s.screen.as_ref().and_then(|sc| s.jobs.label(&sc.udid));
                if let Some(running) = running {
                    s.status = Some(format!("Wait for {running} to finish"));
                } else if let Some(sc) = s.screen.take()
                    && let Some(backend) = s.android_backend.clone()
                {
                    // Through `Android::shutdown`, so a running Android Auto head unit
                    // (`car_start`) stops too.
                    let udid = sc.udid.clone();
                    if s.run_job(&udid, jobs::SHUTTING_DOWN, move || {
                        // Its last frame kept first, as the API's `shutdown` keeps it, so the grid
                        // shows it while it's off (#1351). Best effort: it never stops the shutdown.
                        let keep = serde_json::json!({"device": sc.udid, "platform": "android", "refresh": true});
                        let _ = sim_api::call_method(&mut sim_api::Session::default(), "thumbnail", &keep);
                        let device = backend.device(&sc.udid)?;
                        backend.shutdown(&device)
                    }) {
                        s.stop_started(&udid);
                    }
                }
                s.sized_for = None;
            }
            Action::ShutdownRow(udid, platform, name) => resources::shut_down(s, &udid, &platform, &name),
            Action::RestartWithSimee(udid) => {
                if let Some(backend) = s.android_backend.clone() {
                    let id = udid.clone();
                    if s.run_job(&udid.clone(), jobs::BOOTING, move || {
                        let device = backend.device(&udid)?;
                        backend.shutdown(&device)?;
                        backend.device(&udid)?.boot(&backend, Duration::from_secs(300), true)
                    }) {
                        // Booting again: the scan's state is the one shown, not a stop's.
                        s.stopping.forget(&id);
                    }
                }
            }
            Action::Button(b) => press_button(s, b, t, tx),
            Action::ToggleAppearance => s.live.iter_mut().for_each(Live::toggle_appearance),
            Action::Screenshot => {
                if let Some(msg) = screenshot(s) {
                    s.status = Some(msg);
                }
            }
            // Rotate and a foldable's Fold buttons leave the Android phone hidden under the head
            // unit (and its hinge) as they are (#1976).
            Action::Rotate | Action::Fold(_) if s.live.is_none() && head_unit_hides_phone(s) => {}
            Action::Rotate => match s.live.as_mut() {
                Some(live) => live.rotate(),
                // Says why when the guest stayed upright (the app in front is portrait-locked).
                None => android_rotate(s),
            },
            Action::Fold(posture) => {
                // The 3D view's hinge goes there by its own motion (#154).
                let angle = match (&s.live, posture) {
                    (Some(_), Posture::HalfOpened) => sim_core::duo::BOOK as f32,
                    _ => posture.angle(),
                };
                scene::hinge_follows(s, angle, t);
                match s.live.as_ref().map(|l| l.udid.clone()) {
                    Some(udid) => apple_fold(s, udid, posture),
                    None => android_action(s, move |d| fold_to(d, posture)),
                }
            }
            Action::Rotary(ticks) => {
                s.live.iter().for_each(|l| l.crown(ticks));
                s.screen.iter().for_each(|sc| sc.wheel(ticks));
            }
            Action::Xr(command) => android_action(s, move |d| d.xr(&command).map(drop)),
            Action::ToggleStylus => toggle_stylus(s),
            Action::ToggleLookAround => vision_nav::toggle(s),
            Action::Head(step) => vision_nav::step(s, step),
            Action::Recenter => vision_nav::recenter(s),
            Action::CycleHeadSpeed => vision_nav::cycle_speed(s),
            Action::ToggleView3d
            | Action::ToggleCarPlay
            | Action::ToggleCar
            | Action::Link(_)
            | Action::View3d(_)
            | Action::PopOut(_)
            | Action::PopIn(_) => {}
            Action::Tooling(op) => s.tooling.perform(op),
            Action::Health(op) => s.health.perform(op),
            Action::OpenRecording(id) => player::open(s, &id),
            // The recordings are the host's: no device is needed to change them.
            Action::Debug(debug::DebugAction::Recordings(op)) => s.debug.recordings_do(op),
            // The camera permission and the catalog are the host's too (the Camera sources page).
            Action::Debug(debug::DebugAction::Camera(op)) if op.host() => {
                if let Some(msg) = s.debug.camera_host(op) {
                    s.status = Some(msg);
                }
            }
            Action::Debug(a) => {
                if let Some((udid, android)) = s.debug_target() {
                    s.debug.aim(&udid, android);
                    if let Some(msg) = s.debug.perform(&udid, a) {
                        s.status = Some(msg);
                    }
                } else {
                    // Loaded once a device is on the stage.
                    if let debug::DebugAction::Showing(pane) = a {
                        s.debug.set_pane(pane);
                        s.debug.load_host();
                    } else if matches!(a, debug::DebugAction::Reload) {
                        s.debug.load_host();
                    }
                }
            }
            Action::Pane(_) | Action::TogglePane(_) | Action::Overlay(_) | Action::Record(_) | Action::Playback(_) | Action::Share(_) => {}
        }
    }
    // After the actions, so a device just selected is the latest focused in this very poll.
    list::note_focus(s);
    // A dev overlays' snapshot nothing can read any more goes (#190).
    overlays::tidy(s);
    for input in coalesce_moves(std::mem::take(&mut s.inputs)) {
        if s.offline || (s.live.is_none() && s.screen.is_none()) {
            continue;
        }
        // Another owner holds the device's lease: every input path is theirs, keys, buttons and
        // the stylus included ([`lease_notice`]).
        if !lease_notice::allow_input(s) {
            continue;
        }
        note_touch(s, &input, t);
        match input {
            Input::Key(KeyAction::Home) => press_button(s, Button::Home, t, tx),
            Input::Key(KeyAction::Lock) => press_button(s, Button::Lock, t, tx),
            Input::Key(KeyAction::Screenshot) => {
                s.actions.push(Action::Screenshot);
                tx.request_poll();
            }
            // Typing while the head unit shows goes nowhere: not to the hidden phone.
            Input::Key(KeyAction::Strokes(strokes)) if s.screen.is_some() && s.car_view().is_none() => {
                if let Some(sc) = &s.screen {
                    sc.strokes(strokes);
                }
            }
            input if s.stylus.on && s.screen.is_some() => stylus_input(s, input),
            input if vision_nav::input(s, &input) => {}
            input => apply(s, input),
        }
    }
    // The touch ripples run on the poll's clock: a frame each until the last ends (#3443).
    s.ripple.now = t as f32;
    changed |= s.ripple.prune(t as f32);
    if s.ripple.active(t as f32) {
        changed = true;
        tx.wake_after(mark::FRAME);
    }
    // Option held or let go with the pointer still: the two touch points show or go (#1176).
    if two_fingers::on_mods(s, tx.mods()) {
        tx.request_poll();
    }
    two_fingers::flush(s);
    if vision_nav::flush(s) {
        tx.request_poll();
    }
    if wheel_scroll::flush(s, Instant::now()) {
        tx.request_poll();
    }
    let (debug_changed, debug_status) = s.debug.drain();
    // The safe-area overlay on an Android device draws what its guest reports (#190).
    if let Some(udid) = overlays::wants_os_safe_area(s) {
        let turn = s.screen_rotation();
        s.debug.want_safe_area(&udid, turn, t);
        // The refresh comes due on a still screen too, where nothing else wakes the window.
        tx.wake_after(Duration::from_secs_f64(debug::SAFE_AREA_REFRESH));
    }
    if let Some(note) = debug_status {
        s.status_device = note.device.map(|u| (u, note.msg.clone()));
        s.status = Some(note.msg);
    }
    changed |= s.drop_stale_device_status();
    changed |= debug_changed;
    // The sidebar's pane on screen loads its data; none does while the sidebar is closed (#662).
    let loading = sidebar::loading(s);
    if loading != s.debug.pane {
        s.actions.push(Action::Debug(debug::DebugAction::Showing(loading)));
        tx.request_poll();
    }
    // So does the host page in the stage's place, device or not (#1372).
    s.debug.set_page(placement::loading_page(s));
    // The Camera pane captures its previews only while it is the pane on screen in a visible
    // window with a device running; every poll says so, device or not.
    let camera_udid = s.debug_target().map(|(udid, _)| udid);
    s.debug.camera_tick(camera_udid.as_deref(), s.visible);
    // The Network pane (and a live Preferences pane) lists again every few seconds while it is
    // on screen and the window shows; otherwise nothing is asked for and no wake is scheduled.
    if s.visible
        && let Some((udid, android)) = s.debug_target()
    {
        s.debug.aim(&udid, android);
        if let Some(secs) = s.debug.due(&udid, t) {
            tx.wake_after(Duration::from_secs_f64(secs.max(0.05)));
        }
    }
    // The Recordings pane lists again while a recording is being written or transcoded.
    if s.visible
        && let Some(secs) = s.debug.due_host(t)
    {
        tx.wake_after(Duration::from_secs_f64(secs.max(0.05)));
    }
    // The Tools pane's section a pin, the palette or a Customize press asked for: scrolled into
    // view once the pane is the one shown.
    if sidebar::on_screen(s) == Some(sidebar::PaneId::Tools)
        && let Some(id) = s.tool_ui.reveal.take()
    {
        tx.scroll_into_view(format!("tools-section-{id}"));
        changed = true;
    }
    for line in s.outbox.take() {
        s.status = Some(line);
        changed = true;
    }
    // Each device's job reports on its own: a failure names its device.
    for done in s.jobs.finished() {
        if let Err(e) = &done.result {
            s.status = Some(format!("{}: {e}", s.device_name(&done.udid)));
        }
        // Down the moment its stop is, not on the scan after (#1462).
        if jobs::stops(done.label) {
            s.stop_finished(&done.udid, done.result.is_ok());
        }
        // What a menu's pick says when it worked; a deleted device leaves the list.
        device_menu::finished(s, &done);
        s.scan.connect_pending = true;
        s.rescan();
        changed = true;
    }
    if let Some(scan) = s.scan.scanner.as_ref().and_then(scan::Scanner::take) {
        changed |= s.apply_scan(scan);
    }
    // Fit the window to the device once its screen size is known.
    let live_size = s
        .live
        .as_ref()
        .and_then(|l| l.shared.size())
        .map(|_| s.screen_size())
        .or_else(|| s.screen.as_ref().and_then(android::Screen::device_size))
        .or_else(|| offline_fit_size(s));
    // The flat view keeps its size with 3D off, and 3D face on shows the screen at that size: a
    // change of what the body adds (the 3D view on or off, a device with a body) refits the
    // window, but only one still at the size it was last fitted to. A window the user sized or
    // moved to another size is left alone: the 3D margin shrinks the screen there.
    let bleed = scene::fit_bleed(s);
    let paired = scene::paired(s);
    let refit_3d = s.sized_for.is_some() && s.fitted_bleed != bleed;
    // A split stage keeps the window the user has: no one device's screen fits it.
    if let Some(size) = live_size
        && !s.split.tree.is_split()
        && (s.sized_for != Some(size) || refit_3d)
    {
        let first = s.sized_for != Some(size);
        let placement = panes::window_placement();
        // A window that can't be read (headless) counts as fitted.
        let at_fit = placement.as_ref().is_none_or(|p| s.fitted_to.is_some_and(|to| at_size(p, to)));
        s.sized_for = Some(size);
        s.fitted_bleed = bleed;
        let form_factor = s.selected_info().and_then(|i| i.form_factor);
        let bezel = s.selected_info().and_then(controls::bezel).is_some();
        // The window opened at its saved size for this device keeps it; resized or hidden panes
        // widen or narrow the fit.
        if first {
            if s.panes.keep_window.take().is_none_or(|udid| s.selected.as_ref() != Some(&udid)) {
                // Held to the display like a refit (#809): a landscape phone's fit is wider than
                // most displays.
                let fit = fit_window_for(size, form_factor, bezel, bleed, panes::chrome_delta(&s.prefs.current, true), paired);
                let to = fit_on_display(fit, placement.as_ref());
                s.fitted_to = Some(to);
                tx.resize_window(to);
            } else {
                s.fitted_to = None;
            }
        } else if at_fit {
            let fit = fit_window_for(size, form_factor, bezel, bleed, panes::chrome_delta(&s.prefs.current, true), paired);
            let to = fit_on_display(fit, placement.as_ref());
            s.fitted_to = Some(to);
            tx.resize_window(to);
        }
        changed = true;
    }
    // A turn the size doesn't show (#800: an iPhone turned from landscape-right to landscape-left
    // outside the window) redraws the screen turned.
    let turn = s.screen_rotation();
    if s.drawn_turn != turn {
        s.drawn_turn = turn;
        changed = true;
    }
    // The mark turns while a job runs or a device starts or stops: a frame every
    // `mark::FRAME`, and none once everything rests.
    if s.jobs.any() || s.window_busy.is_some() || s.devices.iter().any(|d| mark::moves(d.state)) {
        let from = *s.mark.from.get_or_insert(t);
        s.mark.t = (t - from) as f32;
        changed = true;
        tx.wake_after(mark::FRAME);
    } else if s.mark.from.take().is_some() {
        changed = true;
    }
    // The 3D view's camera and turn: a frame for every step of a running change and one to land
    // it, then nothing.
    // The API owns the scene (#156): a window that serves it follows its state and writes its
    // own gestures back.
    // A headless `--scene-script` lands its calls before the view steps (#2153).
    changed |= scene::script::poll(s, t, tx);
    if s.socket.is_some() {
        let device = s.selected.clone();
        if s.scene.follow.poll(&mut s.scene.view3d.view, device.as_deref(), t) {
            changed = true;
        }
        if let Some(e) = s.scene.follow.take_error() {
            s.status = Some(format!("scene: {e}"));
            changed = true;
        }
    }
    if s.scene.view3d.view.step(t) {
        changed = true;
        if s.scene.view3d.view.moving() {
            tx.wake_after(Duration::ZERO);
            scene::environment::ask_frame();
        }
    }
    // A foldable's hinge: its motion's frames, and its angle to and from the device (#154).
    changed |= scene::poll_hinge(s, t, tx);
    changed |= scene::environment::poll(s, t, tx);
    scene::script::pin(s, t);
    changed |= look::poll(s, t);
    // Screenshot previews: a frame for every step of a slide, a wake at the next expiry.
    changed |= s.previews.step(t);
    if let Some(secs) = s.previews.wake_in(t) {
        tx.wake_after(Duration::from_secs_f64(secs));
    }
    changed |= resources::poll(s, t, tx);
    changed |= logs::sync_main(s);
    changed |= tooling_pane::poll(s, tx);
    changed |= health::poll(s, tx);
    changed |= perf_pane::poll(s, t, tx);
    changed |= storyboard::poll(s, t, tx);
    changed |= hud::poll_main(s, t, tx);
    changed |= record::poll_main(s, t, tx);
    changed |= record::poll_quit(s, tx);
    changed |= player::poll(s, t, tx);
    changed |= share::poll_main(s, t, tx);
    changed |= panes::poll(s, t, tx);
    changed |= popout::poll(s, t, tx);
    changed |= split_view::poll(s, t, tx);
    changed |= settings_window::poll(s);
    changed
}

/// The Boot button, and a click on a shut-down device's row ([`list::activate`]): `udid`, past
/// [`admission`] first. A device with a job running waits for it; one already running or
/// booting isn't booted again.
fn boot_device(s: &mut State, udid: &str) {
    let Some(info) = s.devices.iter().find(|d| d.udid == udid).cloned() else { return };
    if let Some(running) = s.jobs.label(&info.udid) {
        s.status = Some(format!("Wait for {running} to finish"));
        return;
    }
    match info.state {
        DeviceState::Booted => return,
        // Started elsewhere (AutoMobile, simctl, a farm): the Boot button still shows, so say why
        // it does nothing.
        DeviceState::Booting => {
            s.status = Some(format!("{} is already booting", info.name));
            return;
        }
        _ => {}
    }
    // Its own window holds it, stopped: closing that brings it back here to boot.
    if s.popouts.is_open(udid) {
        s.status = Some(format!("{} is in its own window: close it to boot it here", info.name));
        return;
    }
    let admitted = admission::ask(s, &info);
    boot(s, &admitted);
}

/// Boots the listed devices, past admission already, each as its own job ([`jobs`]).
fn boot(s: &mut State, udids: &[String]) {
    let Some(booter) = s.booter.clone() else { return };
    for udid in udids {
        let Some(info) = s.devices.iter().find(|d| &d.udid == udid).cloned() else { continue };
        let Some(work) = booter(&info) else { continue };
        if s.run_job(udid, jobs::BOOTING, work) {
            // Booting again: the scan's state is the one shown, not a stop's.
            s.stopping.forget(udid);
        }
    }
}

/// What boots a device in the live window: the simulator service for iOS, the emulator for an AVD.
fn live_booter(android: Option<sim_android::Android>) -> jobs::Booter {
    Arc::new(move |info: &DeviceInfo| -> Option<jobs::Work> {
        let udid = info.udid.clone();
        match info.platform {
            Platform::Ios => Some(Box::new(move || device::boot(&udid))),
            Platform::Android => {
                let backend = android.clone()?;
                // With audio: a person is watching this one (tools and farms boot silent).
                Some(Box::new(move || backend.device(&udid)?.boot(&backend, Duration::from_secs(300), true)))
            }
        }
    })
}

/// ⌘3: the 3D view on or off, or the reason it can't be (a backend without depth buffers, a
/// device with no body).
fn toggle_view3d(s: &mut State) {
    // A headset shows flat until ⌘3 is pressed with it on screen (`scene::Toggle::headsets`).
    if scene::headset(s) && s.scene.view3d.supported {
        let shown = s.scene.view3d.on && s.scene.view3d.headsets;
        (s.scene.view3d.on, s.scene.view3d.headsets) = (!shown, !shown);
        s.status = None;
    } else {
        s.status = s.scene.view3d.flip();
    }
    if s.scene.view3d.on && s.showing_screen() && scene::body_for(s).is_none() {
        s.status = Some(scene::NO_BODY.clone());
    } else if s.scene.view3d.on {
        s.status = Some(scene::on());
    }
}

/// The toolbar's CarPlay button: attaches the iPhone's CarPlay display through the API's `carplay`
/// off the UI thread (it takes a second or more), then the capture thread shows it in the
/// iPhone's place as soon as it has rendered; off, the iPhone's screen comes back at once and the
/// display detaches behind it. A headless scene swaps its synthetic screens.
fn toggle_carplay(s: &mut State) {
    let on = !(s.carplay_shown() || s.live.as_ref().is_some_and(|l| l.shared.carplay.load(Ordering::Relaxed)));
    if s.offline {
        show_offline_carplay(s, on);
        return;
    }
    // One attach or detach at a time: a second press while one runs (or any job on the device)
    // would race it.
    let Some(live) = s.live.as_ref().filter(|l| s.jobs.label(&l.udid).is_none()) else { return };
    let (udid, shared) = (live.udid.clone(), live.shared.clone());
    if !on {
        shared.carplay.store(false, Ordering::Relaxed);
    }
    let call = s.api;
    s.run_job(&udid.clone(), if on { "Attaching CarPlay…" } else { "Detaching CarPlay…" }, move || {
        let params = serde_json::json!({"device": udid, "on": on});
        call(&mut sim_api::Session::default(), "carplay", &params)?;
        shared.carplay.store(on, Ordering::Relaxed);
        Ok(())
    });
}

/// The toolbar's Android Auto button: `car_start` off the UI thread (it checks the phone and starts
/// the head unit, seconds), then the view shows the head unit in the phone's place and its touches
/// are the head unit's; off, the phone comes back at once and `car_stop` ends the head unit
/// behind it. A headless scene swaps a synthetic head unit.
fn toggle_car(s: &mut State) {
    let Some(udid) = s.selected.clone() else { return };
    let on = !s.car.shows(&udid);
    if s.offline {
        if on {
            let (w, h) = car::DEFAULT_SIZE;
            s.car.show(car::Car::synthetic(&udid, (w, h), synthetic_rgba(w, h)));
        } else {
            s.car.clear();
        }
        return;
    }
    let Some(backend) = s.android_backend.clone() else { return };
    // The button again while a start is in flight cancels it: the start's head unit is dropped
    // when it lands (it keeps running, for the next press to attach to).
    if on && s.car.starting(&udid) {
        s.car.clear();
        s.status = Some("Android Auto start cancelled".into());
        return;
    }
    let (slot, waker, call) = (s.car.clone(), s.waker.clone(), s.api);
    // The generation the job shows its head unit under, known once `run_job` takes the job: a
    // refused press (another job of the device still running, such as a cancelled start) leaves
    // the slot alone, so the next press after it lands starts again (#1976).
    // Off, the phone comes back at once, whether or not the stop is taken.
    if !on {
        slot.clear();
    }
    let (generation_tx, generation_rx) = std::sync::mpsc::channel::<u64>();
    let (job_slot, id) = (slot.clone(), udid.clone());
    let accepted = s.run_job(&udid.clone(), if on { "Starting Android Auto…" } else { "Stopping Android Auto…" }, move || {
        let find = android::lookup(backend.clone(), udid.clone());
        let running = || find().and_then(|d| d.head_unit()).is_ok_and(|h| h.is_some());
        if !on {
            return car_job(call, &udid, on, running);
        }
        // Sent the moment `run_job` takes the job (a refused one never runs).
        let Ok(generation) = generation_rx.recv() else { return Ok(()) };
        let started = car_job(call, &udid, on, running).and_then(|()| car::Car::poll(&udid, android::lookup(backend, udid.clone()), waker));
        match started {
            // Dropped, ending its poller, when the window moved on while the head unit started:
            // the head unit keeps running, for the next press to attach to.
            Ok(car) => {
                job_slot.show_started(generation, car);
                Ok(())
            }
            // No start wanted any more, so the next press starts again; the status line shows
            // the error (#1984).
            Err(e) => {
                job_slot.start_failed(generation);
                Err(e)
            }
        }
    });
    if on && accepted {
        let _ = generation_tx.send(slot.begin(&id));
    }
}

/// The API calls the Android Auto button makes: `car_stop` off; on, `car_start` unless a head unit
/// already runs for the device (started here before, or from the CLI), which is attached to as is.
fn car_job(call: admission::Call, udid: &str, on: bool, running: impl FnOnce() -> bool) -> Result<(), String> {
    let params = serde_json::json!({"device": udid});
    if !on {
        call(&mut sim_api::Session::default(), "car_stop", &params)?;
    } else if !running() {
        call(&mut sim_api::Session::default(), "car_start", &params)?;
    }
    Ok(())
}

/// Window shortcuts the focused control left alone: ⌘3 toggles the 3D view; while it shows, ⌘0,
/// ⌘1 ⌘2 ⌘4 ⌘5, ⌘F and ⌘[ ⌘] move it ([`scene::Command::for_key`]). ⌘S saves a screenshot
/// wherever the focus is. ⌘⌥S and ⌘⌥I hide and show the sidebar and the inspector ([`panes`]),
/// ⌘⌥R resource mode ([`resources`]).
fn on_key(s: &mut State, k: &rune::KeyEvent, tx: &mut Tx) -> bool {
    if shortcuts::on_key(s, k, tx)
        || settings_window::on_key(s, k, tx)
        || new_device::on_key(s, k, tx)
        || split_view::on_key(s, k, tx)
        || panes::on_key(s, k, tx)
        || sidebar::on_key(s, k, tx)
        || popout::on_key(s, k, tx)
        // The transport's keys while a recording plays (#1054), before the list's type-to-find.
        || player::on_key(s, k, tx)
        // A recorded list's arrows after a press on one of its rows (#1056).
        || events::on_key(s, k, tx)
        || list::on_key(s, k, tx)
        || palette::on_key(s, k, tx)
    {
        return true;
    }
    let action = if record::is_key(k) {
        Action::Record(record::Op::Toggle)
    } else if k.key == rune::Key::Command('3') && !k.mods.shift {
        Action::ToggleView3d
    } else if keys::map(k) == KeyAction::Screenshot {
        Action::Screenshot
    } else if let Some(c) = scene::Command::for_key(k)
        && scene::active(s).is_some()
    {
        Action::View3d(c)
    } else {
        // Typing with no control holding it goes to the shown device (#1959).
        let shown = s.screen.is_some() || s.live.is_some();
        let focus = match (tx.text_focused(), tx.focused()) {
            (true, _) => keys::KeyFocus::Text,
            (false, None) => keys::KeyFocus::Nothing,
            (false, Some(_)) => keys::KeyFocus::Other,
        };
        if shown && keys::reaches_device(k, focus) && view::device_key(s, k, tx) {
            tx.request_poll();
            return true;
        }
        return false;
    };
    s.actions.push(action);
    tx.request_poll();
    true
}

/// The toolbar's Stylus button (Android tablets): the pointer becomes a pen (what stock's gRPC
/// pen events send, through simee's `pen` console command); turning it off takes the pen out
/// of range.
fn toggle_stylus(s: &mut State) {
    if s.stylus.on {
        stylus_off(s);
        s.status = Some("Stylus off".into());
        return;
    }
    let Some(udid) = s.screen.as_ref().map(|sc| sc.udid.clone()) else {
        s.status = Some("The stylus needs a running Android device".into());
        return;
    };
    let find = android::lookup(s.android_backend.clone().unwrap_or_default(), udid);
    s.stylus.pen = Some(stylus::Pen::for_device(find, s.outbox.clone()));
    s.stylus.on = true;
    s.status = Some("Stylus on: drag to draw, move over the screen to hover".into());
}

/// Turns the stylus off, taking the pen out of range first: its thread sends the leave after
/// whatever is still queued, then ends.
fn stylus_off(s: &mut State) {
    if let Some(pen) = s.stylus.pen.take() {
        pen.send(sim_core::stylus::PenSample::new(0, 0, sim_core::stylus::PenPhase::Leave));
    }
    s.stylus.on = false;
}

/// Pointer input while the stylus is on: one pen sample per input, on the pen's own line to the
/// device. Anything else goes on as usual.
fn stylus_input(s: &State, input: Input) {
    use sim_core::stylus::{PenPhase, PenSample};
    let (phase, x, y) = match input {
        Input::Down(x, y) => (PenPhase::Down, x, y),
        Input::Move(x, y) => (PenPhase::Move, x, y),
        Input::Up(x, y) => (PenPhase::Up, x, y),
        Input::Hover(x, y) => (PenPhase::Hover, x, y),
        Input::Leave => (PenPhase::Leave, 0.0, 0.0),
        other => return apply(s, other),
    };
    let (w, h) = s.screen_size();
    let at = |v: f32, max: u32| (v.round().max(0.0) as i32).min(max.max(1) as i32 - 1);
    let sample = PenSample::new(at(x, w), at(y, h), phase);
    if let Some(pen) = &s.stylus.pen {
        pen.send(sample);
    }
}

/// The widest window the fit asks for, in points: a 13-inch laptop's display (1440 points)
/// holds it whole.
const MAX_WINDOW_W: f32 = 1440.0;

/// Points above and below the fitted screen: the stage's top area with its toolbar
/// ([`panes::TITLE_H`]), then the gaps, the status line and the bottom margin.
const FIT_CHROME_H: f32 = panes::TITLE_H + 60.0;

/// The panes and gutters a fitted window budgets beside the screen: the device list's default
/// width, the stage's gutters (32) and the right sidebar's default width.
const CHROME_W: f32 = panes::SIDEBAR_DEFAULT + 32.0 + panes::INSPECTOR_DEFAULT;

/// The window that fits a device screen of `size` pixels: [`CHROME_W`] of panes and gutters,
/// the screen at [`android::SCREEN_POINTS`] tall (at least 420 wide, for the toolbar);
/// [`FIT_CHROME_H`] of toolbar and status around it. A device with a bezel
/// ([`controls::bezel`]) has a [`bezel::BAND`] of stage around its screen on every side, which the
/// window budgets on top, so the screen is drawn at the size it has without one. With the 3D view
/// on, `bleed` is the body's reach past its screen ([`scene::bleed`], zero otherwise) and the
/// margin each side is the band or that share of the screen, whichever is wider
/// ([`scene::screen_rect_sides`]): the window budgets that instead, so the 3D view shows the screen at
/// the size the flat view does. A landscape tablet's screen (2560x1600 is 1216 points wide at
/// that height) would make the window wider than a laptop's display, so a tablet's wide screen is
/// shown shorter instead, as far as fits [`MAX_WINDOW_W`], and so is a `paired` device's, with its companion's
/// reach beside it in the margin ([`scene::fit_bleed`]) (in 3D too: the margin comes out of
/// the screen there, which is a little smaller than the flat view's). Other form factors (an
/// unfolded foldable, automotive, TV) keep the full-height screen.
///
/// `delta` is how much wider (negative: narrower or hidden) the panes are than the default layout
/// ([`panes::chrome_delta`]). The window widens or narrows by as much, except a capped landscape
/// tablet's, which stays at [`MAX_WINDOW_W`] and gives the screen what the panes leave: with the
/// right sidebar's 440-point default (#662, 100 more than the old panel) its screen is 728 points
/// wide, about 12% smaller than before; narrowed back to 340 it is 828 again, and with the
/// sidebar hidden (⌘⌥I) it is 1168. Panes wider than the defaults never shrink it below those
/// 728 points (#718): the window widens past the cap instead.
fn fit_window_for(size: (u32, u32), form_factor: Option<FormFactor>, bezel: bool, bleed: [f32; 2], delta: f32, paired: bool) -> (f32, f32) {
    let chrome = CHROME_W + delta;
    let aspect = size.0 as f32 / size.1.max(1) as f32;
    let full_w = android::SCREEN_POINTS * aspect;
    let band = if bezel { bezel::BAND } else { 0.0 };
    // A landscape tablet keeps its laptop-sized window: the margin comes out of the screen there.
    // So does a pair (#506): the head unit beside the phone is several screens wide, and the
    // fit would ask for a window about 4000 points across.
    let screen_w = if form_factor == Some(FormFactor::Tablet) || paired {
        let held = |room: f32| full_w.min(room - 2.0 * band).min(room / (1.0 + 2.0 * bleed[0]));
        // Never smaller than at the default panes (#718): a right sidebar widened past about 750
        // points would leave a sliver of screen, the window far under its minimum height (142
        // points at 1100); the window grows wider instead, and [`fit_on_display`] still holds it
        // to the display.
        held(MAX_WINDOW_W - chrome).max(held(MAX_WINDOW_W - CHROME_W))
    } else {
        full_w
    };
    let screen_h = screen_w / aspect;
    let (pad_x, pad_y) = (band.max(screen_w * bleed[0]), band.max(screen_h * bleed[1]));
    (chrome + (screen_w + 2.0 * pad_x).max(420.0), screen_h + 2.0 * pad_y + FIT_CHROME_H)
}

/// [`fit_window_for`] with the default panes.
#[cfg(test)]
fn fit_window(size: (u32, u32), form_factor: Option<FormFactor>, bezel: bool, bleed: [f32; 2], paired: bool) -> (f32, f32) {
    fit_window_for(size, form_factor, bezel, bleed, 0.0, paired)
}

// Headless scenes have no live device to size the window by; tests that poll the fit set this to
// size it by the scene's offline size.
#[cfg(test)]
thread_local! {
    static FIT_OFFLINE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn offline_fit_size(s: &State) -> Option<(u32, u32)> {
    FIT_OFFLINE.with(std::cell::Cell::get).then(|| s.screen_size())
}

#[cfg(not(test))]
fn offline_fit_size(_: &State) -> Option<(u32, u32)> {
    None
}

/// Whether the window's content is `to` points (within a point) in `p`.
fn at_size(p: &rune::WindowPlacement, to: (f32, f32)) -> bool {
    if p.scale <= 0.0 {
        return true;
    }
    let now = (f64::from(p.content_size.0) / p.scale, f64::from(p.content_size.1) / p.scale);
    (now.0 - f64::from(to.0)).abs() <= 1.0 && (now.1 - f64::from(to.1)).abs() <= 1.0
}

/// `size` held to the usable area of its display (below the menu bar, above the Dock: Rune's
/// work area), so a fit grown by the 3D margin can't pass the screen's edge. The window's
/// titlebar is transparent over the content, so the content may take the whole area. A placement
/// with no work area is held to the display's full size.
fn fit_on_display(size: (f32, f32), placement: Option<&rune::WindowPlacement>) -> (f32, f32) {
    let Some(room) = placement.and_then(room_on_display) else { return size };
    (size.0.min(room.0.max(420.0)), size.1.min(room.1.max(420.0)))
}

/// The room a window has on its display in points: the usable area (Rune's work area), else the
/// whole display; none without a display or a scale to read. The main window and a pop-out fit
/// to it.
pub fn room_on_display(p: &rune::WindowPlacement) -> Option<(f32, f32)> {
    if p.scale <= 0.0 {
        return None;
    }
    match p.logical_work_area() {
        Some((_, room)) => Some(room),
        None => p.display.map(|(_, (dw, dh))| ((f64::from(dw) / p.scale) as f32, (f64::from(dh) / p.scale) as f32)),
    }
}

/// The quarter turn an iPhone Duo's inner screen's frames take to show upright in portrait (#880),
/// what its headless scenes show.
pub const DUO_INNER_TURN: Rotation = sim_core::duo::INNER_TURN;

/// How far a live iOS device's frames turn clockwise to show upright: the whole turn the capture
/// thread read for the screen shown (`device::Shared::turn`), the API's own (`sim_api::upright_turn`,
/// #912): an iPhone Duo's inner screen's stored quarter and the device's orientation, whoever
/// turned it (#800), counted once; CarPlay's display never turns. None before a device connects.
/// The main window and a pop-out both ask this.
pub fn live_turn_of(shared: Option<&device::Shared>) -> Rotation {
    shared.map_or(Rotation::Deg0, device::Shared::rotation)
}

/// A live iOS screen's upright size (`None` before its first frame) and its turn
/// ([`live_turn_of`]), from one snapshot of the screen shown (`device::Shared::view`): what a
/// redraw sizes and turns the screen by, in the main window and a pop-out (#957).
pub fn live_view_of(shared: Option<&device::Shared>) -> (Option<(u32, u32)>, Rotation) {
    let (turn, raw) = shared.map_or((Rotation::Deg0, None), device::Shared::view);
    (raw.map(|raw| turn.turned(raw)), turn)
}

/// A touch at `p` on a live screen shown upright as the `raw` panel turned `turn` takes it, with
/// the edge a bezel drag starts on (`sim_core::rotation::Rotation::touch_on_panel`); as it is
/// before the first frame.
pub fn live_point_of(turn: Rotation, raw: Option<(u32, u32)>, p: (f32, f32), edge: Option<ScreenEdge>) -> ((f32, f32), Option<ScreenEdge>) {
    match raw {
        Some(raw) => turn.touch_on_panel(p, edge, raw),
        None => (p, edge),
    }
}

/// An input on its way to the device: a touch rings on the screen, and the foreground app is
/// read again soon ([`ripple`], [`device_header`], #3443).
fn note_touch(s: &mut State, input: &Input, t: f64) {
    let touch = match *input {
        Input::Down(x, y) => Some((Phase::Down, x, y)),
        Input::Up(x, y) => Some((Phase::Up, x, y)),
        Input::Edge(x, y, phase, _) => Some((phase, x, y)),
        _ => None,
    };
    if let Some((phase, x, y)) = touch {
        s.ripple.touch(t as f32, phase, x, y);
    }
    if !matches!(input, Input::Hover(..) | Input::Leave | Input::Move(..)) {
        s.foreground.header.note_input((t * 1000.0) as u64);
    }
}

/// Sends one touch or keystroke input to the device on screen.
fn apply(s: &State, input: Input) {
    // Another owner holds the device's lease: its input is theirs ([`lease_notice`]).
    if !lease_notice::allow_input(s) {
        return;
    }
    if let Some(udid) = s.selected.as_deref().filter(|u| s.car.shows(u)) {
        return car_touch(s, udid, input);
    }
    let (x, y, phase) = match input {
        Input::Down(x, y) => (x, y, Phase::Down),
        Input::Move(x, y) => (x, y, Phase::Move),
        Input::Up(x, y) => (x, y, Phase::Up),
        Input::Key(KeyAction::Strokes(strokes)) => {
            s.live.iter().for_each(|l| l.strokes(&strokes));
            return;
        }
        // A headset has no edge gestures: a press that began on the bezel is a press on the screen.
        Input::Edge(x, y, phase, _) if vision_nav::press(s, s.live.as_ref().map(|l| l.udid.as_str()), phase, x, y) => return,
        Input::Edge(x, y, phase, edge) => return edge_touch(s, x, y, phase, edge),
        Input::Companion(x, y, phase) => return s.live.iter().for_each(|l| l.carplay_touch(x, y, phase)),
        Input::Key(_) | Input::Hover(..) | Input::Leave => return,
    };
    if vision_nav::press(s, s.live.as_ref().map(|l| l.udid.as_str()), phase, x, y) {
        return;
    }
    if let Some(live) = &s.live {
        let ((x, y), _) = s.live_point((x, y), None);
        // Edge touches go through the API's worker; while any are still on their way, this one
        // follows them there, so a tap after a bezel swipe can't overtake it. CarPlay's display
        // has no edge gestures: its touches go straight to it.
        if s.bezel.busy() && !s.carplay_shown() {
            s.bezel.send(&live.udid, (x, y), phase, None);
        } else {
            live.touch(x, y, phase);
        }
    } else if let Some(sc) = &s.screen {
        sc.touch(x, y, phase);
    }
}

/// A touch on the head unit shown in a phone's place: a press and release is a `tap` or `swipe` on
/// the head unit's console, in its pixels; typing and hover stay off it.
fn car_touch(s: &State, udid: &str, input: Input) {
    let (x, y, phase) = match input {
        Input::Down(x, y) | Input::Edge(x, y, Phase::Down, _) => (x, y, Phase::Down),
        Input::Move(x, y) | Input::Edge(x, y, Phase::Move, _) => (x, y, Phase::Move),
        Input::Up(x, y) | Input::Edge(x, y, Phase::Up, _) => (x, y, Phase::Up),
        _ => return,
    };
    if let Some(command) = s.car.touch(x, y, phase)
        && let Some(sc) = s.screen.as_ref().filter(|sc| sc.udid == udid)
    {
        sc.console(move |d| d.car_command(&command).map(|()| None));
    }
}

/// Sends one sample of a touch from the screen's `edge` (a drag from the bezel): on iOS through the
/// API's `touch` with `edge`, on Android as an ordinary touch, already on the edge.
/// CarPlay's display has no edge gestures: there it is an ordinary touch.
fn edge_touch(s: &State, x: f32, y: f32, phase: Phase, edge: sim_core::gesture::ScreenEdge) {
    if let Some(live) = s.live.as_ref().filter(|_| s.carplay_shown()) {
        live.touch(x, y, phase);
    } else if let Some(live) = &s.live {
        let (at, edge) = s.live_point((x, y), Some(edge));
        s.bezel.send(&live.udid, at, phase, edge);
    } else if let Some(sc) = &s.screen {
        sc.touch(x, y, phase);
    }
}

/// Saves the current frame to the Desktop, off the UI thread: an Android device's emulator
/// writes its PNG itself (on the console worker, no decode and re-encode), an iOS frame is
/// copied here and encoded on a thread. The result reaches the status line through the outbox;
/// returns a status line only for what fails at once.
fn screenshot(s: &State) -> Option<String> {
    let path = work::screenshot_path(s.prefs.current.screenshot_dir.as_deref());
    let inbox = s.previews.inbox();
    if let Some(sc) = &s.screen {
        sc.console(move |d| match d.screenshot_png_to(&path) {
            Ok(_) => {
                inbox.post_file(&path);
                Ok(Some(format!("saved {}", path.display())))
            }
            Err(e) => Err(format!("screenshot failed: {e}")),
        });
        return None;
    }
    // The framebuffer keeps the panel's orientation: saved turned as the window shows it.
    let frame = match s.live.as_ref().map(|l| l.capture().map(|f| sim_core::overlay::upright(f, s.screen_rotation()))) {
        Some(Ok(f)) => f,
        Some(Err(e)) => return Some(format!("screenshot failed: {e}")),
        None => {
            let (width, height) = s.pixels.size();
            sim_core::frame::Frame { width, height, rgba: s.pixels.rgba() }
        }
    };
    if frame.width == 0 || frame.height == 0 {
        return Some("no frame to save".into());
    }
    shot_preview::save_png(frame, path, s.outbox.clone(), inbox);
    None
}

/// A headless scene: its name and what it does to a fresh window.
type Scene = (&'static str, fn(&mut State));

/// main.rs's own headless scenes (`--scene`): the demo window, empty, with the API unserved and in
/// light. Every other module lists its own in [`scene_sets`]: the device bodies in [`bodies`].
static SCENES: &[Scene] = &[
    ("android-light", android_light_scene),
    ("api-unserved", api_unserved_scene),
    ("demo", demo),
    ("empty", empty),
    ("light", light_scene),
    ("light-panes-hidden", light_panes_hidden_scene),
];

/// Lists every module's scene set in `scene_sets()`, labeled with its path for the tests.
macro_rules! scene_sets {
    ($($set:path),* $(,)?) => {
        /// Every headless scene set (`--scene`), one module's set a line.
        fn scene_sets() -> Vec<(&'static str, &'static [Scene])> {
            vec![$((stringify!($set), &$set[..])),*]
        }
    };
}

// One line per set, sorted (a test checks): a module's new scene changes only its own file.
scene_sets![
    SCENES,
    admission::SCENES,
    bodies::SCENES,
    breakpoint_rules::SCENES,
    camera_tool::SCENES,
    compare::SCENES,
    database::SCENES,
    device_header::SCENES,
    device_menu::SCENES,
    disk_use::SCENES,
    events::SCENES,
    health::SCENES,
    host_look::PANE_SCENES,
    host_look::SCENES,
    hud::SCENES,
    layouts::SCENES,
    lease_notice::SCENES,
    list::SCENES,
    logs::SCENES,
    look::SCENES,
    new_device::SCENES,
    overlays::SCENES,
    palette::SCENES,
    panes::SCENES,
    perf_pane::SCENES,
    placement::SCENES,
    player::LATE_SCENES,
    player::SCENES,
    popout::MAIN_SCENES,
    prefs_pane::SCENES,
    presentation::SCENES,
    record::QUIT_SCENES,
    record::SCENES,
    recordings::SCENES,
    requests::SCENES,
    resources::SCENES,
    scene::environment::SCENES,
    settings_window::SCENES,
    share::SCENES,
    shortcuts::SCENES,
    shot_preview::SCENES,
    sidebar::SCENES,
    sidebar::WIDTH_SCENES,
    split_view::SCENES,
    storyboard::SCENES,
    tabs::SCENES,
    timeline::SCENES,
    tooling_pane::SCENES,
    tools::SCENES,
    view::SCENES,
];

/// simee.app started by another process (an agent, an IDE, a script) relaunches itself as its own
/// responsible app, so macOS asks simee.app for the camera instead of the parent, which may be an
/// app macOS never asks (`sim_camera::tcc::disclaim_decision`). The relaunched child carries
/// `SIMEE_DISCLAIMED=1` and never relaunches again; `SIMEE_NO_DISCLAIM=1` opts out. Headless runs
/// never relaunch, nor does `--list-environments` (it prints and exits: its caller needs this
/// process's output and status), and a failed spawn carries on in this process.
#[cfg(target_os = "macos")]
fn relaunch_disclaimed() {
    use sim_camera::tcc;
    if headless() || std::env::args().any(|a| a == "--list-environments") {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    if tcc::host_disclaim(&exe) != tcc::Disclaim::Relaunch {
        return;
    }
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    match tcc::respawn_disclaimed(&exe, &args) {
        Ok(pid) => {
            eprintln!("simee-desktop: relaunched as its own app for the camera permission (pid {pid})");
            std::process::exit(0);
        }
        Err(e) => eprintln!("simee-desktop: couldn't relaunch as its own app ({e}); camera access stays with the app that started it"),
    }
}

fn main() {
    #[cfg(target_os = "macos")]
    relaunch_disclaimed();
    // `SIMEE_FRAME_TRACE=<prefix>`: per-stage frame times (docs/android.md "Performance notes").
    emu_proto::frame_trace::enable_from_env("desktop", sim_hostclock::mono_ns);
    // `--list-environments`: the environments `--scene environment-bench` can draw, one a line
    // (scripts/bench/environment.sh reads them, so a new preset is benchmarked with no change).
    if std::env::args().any(|a| a == "--list-environments") {
        sim_body::environment::PRESETS.iter().for_each(|p| println!("{}", p.name));
        return;
    }
    // A headless run reads and writes a private state directory, never the user's saved looks
    // (#1566); before anything resolves it, the pop-out scenes included.
    // The guard removes the folder if the run returns here; a run Rune ends with `_exit` leaves
    // it for the next private folder's maker to remove.
    let _state = match state_dir::isolate_headless(headless(), std::env::var_os("SIMEE_STATE_DIR")) {
        Ok(dir) => {
            if let Some(d) = &dir {
                eprintln!("simee-desktop: state: {} (private to this headless run)", d.path().display());
            }
            dir
        }
        Err(e) => {
            eprintln!("simee-desktop: no private state directory for a headless run: {e}; set SIMEE_STATE_DIR to choose one");
            std::process::exit(1);
        }
    };
    // The window outlives a call, so a pinch held by `vision` can be let go by the next one.
    sim_api::set_long_lived();
    // The title bar, taskbar and Alt+Tab icon on Windows (#2011); the exe's own icon is the
    // resource `build.rs` embeds. A headless run sets nothing.
    #[cfg(target_os = "windows")]
    if let Err(e) = app_id::set() {
        eprintln!("simee-desktop: couldn't set the AppUserModelID: {e}");
    }
    #[cfg(target_os = "windows")]
    if let Err(e) = rune::set_app_icon(include_bytes!("../../assets/brand/png/simee-icon-256.png").as_slice()) {
        eprintln!("simee-desktop: couldn't set the window icon: {e}");
    }
    // Live Rust editing runs the spec as it is: no saved window frame.
    #[cfg_attr(feature = "hot", allow(unused_mut))]
    let mut spec = AppSpec::<State> {
        scenes: Box::leak(scene_sets().into_iter().flat_map(|(_, set)| set.iter().copied()).collect::<Vec<_>>().into_boxed_slice()),
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(on_key),
        min_size: Some(panes::MIN_WINDOW),
        ..AppSpec::new("simee", (1340.0, 870.0), init_startup, admission::view)
    };
    // The Windows look's fonts and icons (#2020); the macOS look changes nothing.
    type_ramp::apply(&mut spec);
    // Live Rust editing runs the spec its own way, without the visibility hook.
    #[cfg(feature = "hot")]
    rune::run(spec);
    #[cfg(not(feature = "hot"))]
    {
        // A pop-out's own scenes (#1459) run the pop-out as the window.
        let args: Vec<String> = std::env::args().skip(1).collect();
        if popout::names_scene(&args) {
            scene::set_supported(true);
            return popout::run_scene(rune_args(args));
        }
        let setting = std::env::var("SIMEE_GPU_BACKEND").ok();
        // Before the window's state is made: it reads whether the 3D view can draw. Both
        // backends draw it (Rune's native Metal one since anomalyco/rune#2563, #193).
        scene::set_supported(true);
        // `--scene-script` is planned before any window; a script the run can't play ends it here,
        // its private state folder removed (#2153).
        let args = match scene_script_args(std::env::args().skip(1).collect()) {
            Ok(args) => rune_args(args),
            Err(e) => {
                eprintln!("simee-desktop: {}: {e}", scene::script::FLAG);
                drop(_state);
                std::process::exit(2);
            }
        };
        // `--video FILE.mp4` encoded in process where ffmpeg isn't wanted or isn't there (#2164).
        let (args, video) = match video_sink::plan(args, video_sink::Host::current()) {
            Ok(planned) => planned,
            Err(e) => {
                eprintln!("simee-desktop: {e}");
                drop(_state);
                std::process::exit(2);
            }
        };
        let video = video.map(|plan| video_sink::VideoSink::new(plan, video_sink::VideoSink::fps_in(&args)));
        // Headless runs and scenes never read or write the user's settings.
        let store = if headless() { settings::Store::default() } else { settings::Store::open_default() };
        if let Some(path) = store.path() {
            eprintln!("simee-desktop: settings: {}", path.display());
        }
        let opened_at = panes::open_at(&mut spec, &store);
        // With the view off the compositor draws Rune's default frame.
        // Every column runs to the window's top edge under the transparent titlebar, with the
        // traffic lights centered in the columns' top areas; only those areas' empty parts move
        // the window, so the toggles and toolbar in them take presses (#588, #607). On Windows
        // the top areas are the title band, Rune's caption buttons at its right (#2017).
        let maximized = store.current.window.is_some_and(|f| f.state == sim_core::window_place::State::Maximized);
        let app = window_frame::apply(rune::App::new(spec))
            .maximized(maximized)
            .args(args)
            .on_visibility(on_visibility)
            .on_focus(on_focus)
            .on_modifiers(|s: &mut State, mods, tx: &mut Tx| {
                if two_fingers::on_mods(s, mods) {
                    tx.request_poll();
                }
            })
            .on_window(panes::remember_window)
            .on_close_request(record::on_close_request)
            .on_quit_request(record::on_quit_request)
            .on_close(on_main_close)
            .on_quit(on_main_close)
            .settle_ready(SETTLE_TIMEOUT, settle_ready)
            .init(move || {
                // `SIMEE_LAYOUT` wins over the layout chosen in the Settings window (#1370).
                let mut s = init_with(store, layouts::Layout::from_env());
                s.settings_ui.layout_env = layouts::Layout::env();
                s
            })
            .compositor(scene::Scene::default());
        let app = match video {
            Some(sink) => app.frame_sink(sink),
            None => app,
        };
        // Mica on Windows 11 (#2019): the backdrop, and the transparent window it needs.
        let app = host_look::configure(app, opened_at);
        // Alt pressed and released on its own focuses the in-window menu bar on Windows (#2018).
        let app = if host_terms::HOST == host_terms::Host::Windows { app.modifier_keys() } else { app };
        // The View menu: titled on the first poll, retitled as the panes change.
        #[cfg(target_os = "macos")]
        panes::remember_app(app.handle());
        // SIGINT and SIGTERM quit like ⌘Q (#553): `on_quit` saves and stops what the window owns.
        if !headless() {
            let handle = app.handle();
            if let Err(e) = signals::watch(move || handle.quit()) {
                eprintln!("simee-desktop: not watching SIGINT/SIGTERM: {e}");
            }
        }
        let app = match gpu_backend(setting.as_deref()) {
            Ok(Some(backend)) => app.gpu_backend(backend),
            Ok(None) => app,
            Err(e) => {
                eprintln!("simee-desktop: {e}");
                app
            }
        };
        app.run();
    }
}

/// The main window closing or the app quitting: what the pop-outs' hook saves and stops, then
/// each iOS device that followed the host's keyboard layout gets its own back (#1244).
#[cfg_attr(feature = "hot", allow(dead_code))]
fn on_main_close(s: &mut State, tx: &mut Tx) {
    popout::on_main_close(s, tx);
    keyboard_follow::quit();
    // The `adb logcat` of each Android log this process streams (#2844).
    sim_api::end_android_log_streams();
}

/// The GPU backend `SIMEE_GPU_BACKEND` chooses on macOS: `metal` (Rune's native Metal backend,
/// what the window and the 3D view draw with when it is unset) or `wgpu` (wgpu's Metal backend).
/// Unset or empty keeps Rune's default; an unknown name is an error the caller reports before
/// keeping it. `RUNE_GPU_BACKEND` still wins over either. What each costs is in docs/desktop.md
/// and docs/benchmarks.md.
#[cfg_attr(feature = "hot", allow(dead_code))]
fn gpu_backend(setting: Option<&str>) -> Result<Option<rune::GpuBackend>, String> {
    match setting.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") => Ok(None),
        Some("metal") => Ok(Some(rune::GpuBackend::Metal)),
        Some("wgpu") => Ok(Some(rune::GpuBackend::Wgpu)),
        Some(other) => Err(format!("SIMEE_GPU_BACKEND={other}: expected metal or wgpu; drawing with the default")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bodies::*;
    use rune::{Env, Key, KeyEvent, Runtime};
    use std::sync::Mutex;

    /// The sets whose scenes keep the order they were written in (a base scene, then its
    /// variants): main.rs's device bodies and the sets that predate [`scene_sets`], several built
    /// by a macro. Any other set, a new one included, is sorted by name.
    const GROUPED_SETS: &[&str] = &[
        "bodies::SCENES",
        "database::SCENES",
        "events::SCENES",
        "host_look::PANE_SCENES",
        "layouts::SCENES",
        "logs::SCENES",
        "look::SCENES",
        "placement::SCENES",
        "player::SCENES",
        "prefs_pane::SCENES",
        "record::SCENES",
        "settings_window::SCENES",
        "share::SCENES",
        "sidebar::SCENES",
        "split_view::SCENES",
        "tabs::SCENES",
    ];

    /// #1765: one line per set in `scene_sets!`, sorted; a scene's name is unique across every set,
    /// and each set is sorted by name unless it is one of [`GROUPED_SETS`].
    #[test]
    fn scene_sets_are_sorted_and_their_names_unique() {
        let sets = scene_sets();
        let labels: Vec<String> = sets.iter().map(|(l, _)| l.replace(' ', "")).collect();
        assert!(labels.is_sorted(), "scene_sets! lists its sets in sorted order: {labels:?}");
        for grouped in GROUPED_SETS {
            assert!(labels.iter().any(|l| l == grouped), "{grouped} is in GROUPED_SETS but not in scene_sets!");
        }
        let mut seen = std::collections::HashMap::new();
        for (label, (_, set)) in labels.iter().zip(&sets) {
            assert!(!set.is_empty(), "{label} has no scenes");
            if !GROUPED_SETS.contains(&label.as_str()) {
                let names: Vec<&str> = set.iter().map(|(n, _)| *n).collect();
                assert!(names.is_sorted(), "{label}'s scenes are sorted by name: {names:?}");
            }
            for (name, _) in set.iter() {
                if let Some(other) = seen.insert(*name, label.clone()) {
                    panic!("scene {name} is in both {other} and {label}");
                }
            }
        }
    }

    /// #1765: main.rs's `mod` lines are sorted, so a new module goes in its place, not at the tail.
    #[test]
    fn the_mod_list_is_sorted() {
        let mods: Vec<&str> = include_str!("main.rs").lines().filter_map(|l| l.strip_prefix("mod ")?.strip_suffix(';')).collect();
        assert!(mods.len() > 10, "the mod list is read: {mods:?}");
        assert!(mods.is_sorted(), "main.rs's mod list is sorted: {mods:?}");
    }

    #[test]
    fn captures_settle_by_default() {
        let v = |a: &[&str]| rune_args(a.iter().map(|s| s.to_string()));
        assert_eq!(v(&["--snap", "a.png", "--size", "800x870"]), ["--snap", "a.png", "--size", "800x870", "--settle"]);
        assert_eq!(v(&["--tree", "t.json"]).last().map(String::as_str), Some("--settle"));
        assert_eq!(v(&["--snap", "a.png", "--settle"]), ["--snap", "a.png", "--settle"], "not twice");
        assert_eq!(v(&["--script", "s.json"]), ["--script", "s.json"], "--settle needs a capture");
        // #2163: every captured frame of a clip waits on `settle_ready` at its own time.
        for clip in [&["--video", "a.mp4"][..], &["--frames", "6"], &["--out", "dir", "--frames", "6"], &["--strip", "s.png"]] {
            assert_eq!(v(clip).last().map(String::as_str), Some("--settle"), "{clip:?}");
        }
        assert!(v(&[]).is_empty(), "a live window");
    }

    /// 900 points tall. The demo list's last rows sit under the left pane's bottom group (Resources,
    /// Tooling, Recordings, Camera sources, API): a test that clicks them takes a taller window
    /// ([`booting_runtime`]).
    fn runtime(scene: fn(&mut State)) -> Runtime<State> {
        let mut s = init();
        scene(&mut s);
        let mut rt = Runtime::new(s, view::view, (1340.0, 900.0), Env::new(true, 2.0));
        rt.frame(0.0);
        rt
    }

    /// As the app runs: every frame polls first, so queued actions are performed (the plain
    /// runtime leaves them queued for tests that check what a handler queued).
    fn polled_runtime(scene: fn(&mut State)) -> Runtime<State> {
        let mut rt = runtime(scene);
        rt.poll = Some(poll);
        rt
    }

    /// Frames enough for the list's rows to finish sliding into a new order (selecting a device
    /// moves it up its group), so the next click finds each row where it is drawn.
    fn glide(rt: &mut Runtime<State>) {
        for _ in 0..40 {
            rt.frame(1.0 / 60.0);
        }
    }

    fn press(rt: &mut Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    }

    #[test]
    fn the_link_control_shows_on_glasses_and_their_phone_in_each_state() {
        // The control's label and tooltip (a dimmed one's tooltip is its reason).
        let label = |scene: fn(&mut State)| {
            let rt = runtime(scene);
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(link_control::KEY))
                .map(|e| (e.label.unwrap_or_default(), e.help.unwrap_or_default()))
        };
        let (l, _) = label(glasses_unlinked_scene).expect("unlinked");
        assert!(l.starts_with("Link phone (pixel_9_glasses_host)"), "{l}");
        let (l, help) = label(glasses_linking_scene).expect("linking");
        assert!(l.starts_with("Linking phone") && help == "Linking…", "{l} / {help}");
        let (l, _) = label(glasses_linked_scene).expect("linked");
        assert!(l.starts_with("Unlink phone pixel_9_glasses_host (active: both run); on the phone, open the Glasses app"), "{l}");
        let (l, help) = label(glasses_unavailable_scene).expect("unavailable: shown, not hidden");
        assert_eq!(l, "Link phone");
        assert!(help.starts_with("No Android phone is running"), "{help}");
        let (l, _) = label(phone_link_glasses_scene).expect("a phone while glasses run");
        assert!(l.starts_with("Link glasses (ai_glasses)"), "{l}");
        assert!(label(android_scene).is_none(), "a phone with no glasses running has no Link control");
    }

    #[test]
    fn demo_scene_shows_devices_screen_and_controls() {
        let rt = runtime(demo);
        for key in [
            "device-list",
            "device-row:A1",
            "device-row:B2",
            "device-row:D4",
            "device-screen",
            "home-button",
            "lock-button",
            "device-title",
        ] {
            assert!(rt.find(key).is_some(), "{key} rendered");
        }
        assert!(rt.find("placeholder").is_none());
        // The 3D view is off unless asked for: the window is the flat one.
        assert!(rt.find("scene-3d").is_none());
    }

    fn three_d(s: &mut State) {
        demo(s);
        s.scene.view3d = scene::Toggle { on: true, supported: true, ..scene::Toggle::default() };
    }

    fn cmd(c: char) -> KeyEvent {
        KeyEvent { key: Key::Command(c), mods: rune::Mods { cmd: true, ..rune::Mods::default() } }
    }

    /// The 3D view lays its slot over the stage only: the toolbar and the panel still take
    /// clicks, the flat screen stays laid out beneath (it is the scene's texture) and a press on
    /// the drawn screen is one touch, at the pixel it is drawn over (#1220), never a second one
    /// from the flat screen under it.
    #[test]
    fn three_d_view_covers_the_stage_and_leaves_the_controls_working() {
        let mut rt = runtime(three_d);
        let ([sx, sy, sw, sh], _) = rt.presented("scene-3d").expect("the 3D slot is drawn");
        let ([x, y, w, h], _) = rt.presented("device-screen").expect("the flat screen stays laid out");
        assert!(sx <= x && sy <= y && sx + sw >= x + w && sy + sh >= y + h, "the slot covers the screen");
        let (_, hy) = rt.find("home-button").unwrap();
        assert!(hy < sy, "the toolbar is above the slot");
        press(&mut rt, "home-button");
        assert_eq!(rt.state.actions, vec![Action::Button(Button::Home)]);
        rt.state.actions.clear();
        rt.pointer_down(x + w / 2.0, y + h / 2.0);
        rt.pointer_up(x + w / 2.0, y + h / 2.0);
        rt.frame(1.0 / 60.0);
        // Face on, 1:1: the drawn screen is where the flat one lies, so its middle is its middle.
        let (w, h) = rt.state.screen_size();
        assert!(
            matches!(rt.state.inputs.as_slice(), [Input::Down(dx, dy), Input::Up(ux, uy)]
                if (dx - w as f32 / 2.0).abs() <= 1.0 && (dy - h as f32 / 2.0).abs() <= 1.0 && (dx, dy) == (ux, uy)),
            "one touch, at the screen's middle: {:?}",
            rt.state.inputs
        );
        rt.state.inputs.clear();
        press(&mut rt, "device-row:B2");
        // B2 is shut down: one click selects and boots it.
        assert_eq!(rt.state.actions, vec![Action::Select("B2".into()), Action::Boot("B2".into())]);
    }

    static VISION_CALLS: std::sync::Mutex<Vec<(String, serde_json::Value)>> = std::sync::Mutex::new(Vec::new());

    fn recording_vision_call(_: &mut sim_api::Session, method: &str, params: &serde_json::Value) -> Result<serde_json::Value, String> {
        VISION_CALLS.lock().map_err(|e| e.to_string())?.push((method.to_owned(), params.clone()));
        Ok(serde_json::Value::Null)
    }

    static NAV_CALLS: std::sync::Mutex<Vec<serde_json::Value>> = std::sync::Mutex::new(Vec::new());

    fn recording_nav_call(_: &mut sim_api::Session, method: &str, params: &serde_json::Value) -> Result<serde_json::Value, String> {
        assert_eq!(method, "vision");
        NAV_CALLS.lock().map_err(|e| e.to_string())?.push(params.clone());
        Ok(serde_json::Value::Null)
    }

    /// The calls made so far, once `n` have gone out and the line is idle.
    fn nav_calls(rt: &Runtime<State>, n: usize) -> Vec<serde_json::Value> {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while (NAV_CALLS.lock().expect("calls").len() < n || rt.state.bezel.busy()) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        NAV_CALLS.lock().expect("calls").clone()
    }

    /// Look around (#1135): a drag turns the head and keys walk it, folded into one look and one
    /// move while the line is busy; Esc stops it, the pointer then gazes, and Recenter recenters.
    #[test]
    fn a_vision_pro_looks_around_walks_gazes_and_recenters() {
        use sim_body::headnav::MOVE_STEP;
        let mut rt = polled_runtime(vision_pro_scene);
        rt.state.bezel = bezel::Bezel::with_call(recording_nav_call);
        let s = &mut rt.state;
        assert!(vision_nav::input(s, &Input::Hover(1.0, 1.0)), "outside Look around the pointer gazes");
        s.nav.gaze = None;
        vision_nav::toggle(s);
        assert!(s.nav.look_around && s.status.as_deref() == Some(vision_nav::LOOK_HELP));
        // A click doesn't pinch, and a drag 1/10 of the 1366-pixel screen right turns 9° left.
        assert!(vision_nav::input(s, &Input::Down(100.0, 100.0)));
        assert!(vision_nav::input(s, &Input::Move(236.6, 100.0)));
        assert!(vision_nav::input(s, &Input::Up(236.6, 100.0)));
        assert!(!vision_nav::input(s, &Input::Hover(5.0, 5.0)), "no gaze in Look around");
        // Looking up 45° while the line is busy must not lift the walk that follows.
        vision_nav::step(s, sim_body::headnav::Step { pitch: 45.0, ..Default::default() });
        for _ in 0..2 {
            assert!(vision_nav::key(s, &rune::KeyEvent::from(rune::Key::Text("w".into()))));
        }
        assert!(!vision_nav::key(s, &rune::KeyEvent::from(rune::Key::Text("x".into()))), "other keys type");
        assert!(!vision_nav::flush(s));
        let calls = nav_calls(&rt, 2);
        assert_eq!(calls.len(), 2, "{calls:?}");
        // The move goes first, carried back through the 9° turn waiting behind it.
        assert_eq!((calls[0]["action"].as_str(), calls[0]["device"].as_str()), (Some("move"), Some("G7")));
        let (dx, dz) = (calls[0]["dx"].as_f64().unwrap_or(0.0), calls[0]["dz"].as_f64().unwrap_or(0.0));
        let ahead = 2.0 * f64::from(MOVE_STEP);
        assert!((dx.hypot(dz) - ahead).abs() < 1e-5 && (dz + ahead * 9f64.to_radians().cos()).abs() < 1e-5, "{calls:?}");
        assert!(calls[0]["dy"].as_f64().unwrap_or(0.0).abs() < 1e-6, "level walk, no climb: {calls:?}");
        assert_eq!(calls[1]["action"], "look");
        assert!((calls[1]["yaw"].as_f64().unwrap_or(0.0) - 9.0).abs() < 1e-3, "{calls:?}");
        assert!((calls[1]["pitch"].as_f64().unwrap_or(0.0) - 45.0).abs() < 1e-3, "{calls:?}");

        let s = &mut rt.state;
        assert!(vision_nav::key(s, &rune::KeyEvent::from(rune::Key::Escape)));
        assert!(!s.nav.look_around);
        assert!(vision_nav::input(s, &Input::Hover(10.0, 20.0)));
        assert!(vision_nav::input(s, &Input::Hover(5000.0, 30.0)), "only the latest place is gazed at");
        assert!(!vision_nav::input(s, &Input::Down(10.0, 20.0)), "a click pinches");
        vision_nav::flush(s);
        let calls = nav_calls(&rt, 3);
        assert_eq!((calls[2]["action"].as_str(), calls[2]["x"].as_f64(), calls[2]["y"].as_f64()), (Some("gaze"), Some(1365.0), Some(30.0)));

        let s = &mut rt.state;
        s.nav.head.add(sim_body::headnav::NavKey::Forward.step());
        vision_nav::recenter(s);
        assert!(s.nav.head.is_empty(), "a recenter drops the steps waiting");
        assert_eq!(nav_calls(&rt, 4)[3]["action"], "recenter");

        // W then a drag, made while the line was busy: the walk goes out before the turn.
        let s = &mut rt.state;
        vision_nav::toggle(s);
        assert!(vision_nav::key(s, &rune::KeyEvent::from(rune::Key::Text("w".into()))));
        assert!(vision_nav::input(s, &Input::Down(0.0, 0.0)));
        assert!(vision_nav::input(s, &Input::Up(683.0, 0.0)));
        vision_nav::flush(s);
        let calls = nav_calls(&rt, 6);
        assert_eq!((calls[4]["action"].as_str(), calls[5]["action"].as_str()), (Some("move"), Some("look")), "{calls:?}");

        // Off a running Vision Pro, Look around says why it doesn't start.
        let mut phone = polled_runtime(demo);
        vision_nav::toggle(&mut phone.state);
        assert!(!phone.state.nav.look_around);
        assert!(phone.state.status.as_deref().is_some_and(|m| m.contains("needs the Vision Pro running")), "{:?}", phone.state.status);
    }

    static CMD_CALLS: std::sync::Mutex<Vec<serde_json::Value>> = std::sync::Mutex::new(Vec::new());

    fn recording_cmd_call(_: &mut sim_api::Session, _: &str, params: &serde_json::Value) -> Result<serde_json::Value, String> {
        // Slow, like a device: the moves made meanwhile must fold, not queue.
        std::thread::sleep(Duration::from_millis(50));
        CMD_CALLS.lock().map_err(|e| e.to_string())?.push(params.clone());
        Ok(serde_json::Value::Null)
    }

    /// ⌘ held and the mouse moving turns a Vision Pro's head, no click: many moves are a few
    /// calls, letting go stops it, and without ⌘ the mouse gazes again.
    #[test]
    fn command_and_the_mouse_turn_a_vision_pros_head() {
        let mut rt = polled_runtime(vision_pro_scene);
        rt.state.bezel = bezel::Bezel::with_call(recording_cmd_call);
        let s = &mut rt.state;
        assert!(vision_nav::head_tracked(s));
        s.status = None;
        vision_nav::entered(s);
        assert_eq!(s.status, Some(vision_nav::mouse_look_hint()));
        assert!(vision_nav::command_move(s, (0.0, 500.0), true), "the anchor");
        // 100 moves of 1.366 px right: 9° right in all, in far fewer calls than moves.
        for i in 1..=100 {
            assert!(vision_nav::command_move(s, (i as f32 * 1.366, 500.0), true));
            vision_nav::flush(s);
            std::thread::sleep(Duration::from_millis(1));
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while (rt.state.bezel.busy() || !rt.state.nav.head.is_empty()) && std::time::Instant::now() < deadline {
            vision_nav::flush(&mut rt.state);
            std::thread::sleep(Duration::from_millis(5));
        }
        let calls = CMD_CALLS.lock().expect("calls").clone();
        assert!(!calls.is_empty() && calls.len() < 20, "{} calls", calls.len());
        assert!(calls.iter().all(|c| c["action"] == "look" && c["device"] == "G7"), "{calls:?}");
        let yaw: f64 = calls.iter().map(|c| c["yaw"].as_f64().unwrap_or(0.0)).sum();
        assert!((yaw + 9.0).abs() < 1e-2, "turned {yaw}°");
        // Let go of ⌘: the move is a gaze again, not a turn.
        let s = &mut rt.state;
        assert!(!vision_nav::command_move(s, (900.0, 500.0), false));
        assert!(vision_nav::input(s, &Input::Hover(900.0, 500.0)));
        assert!(s.nav.head.is_empty());
        // A phone's mouse never turns anything.
        let mut phone = polled_runtime(demo);
        assert!(!vision_nav::command_move(&mut phone.state, (1.0, 1.0), true));
    }

    /// A headset shows flat with the 3D view on, until ⌘3 is pressed with it on screen.
    #[test]
    fn a_headset_shows_flat_until_command_3_asks_for_its_body() {
        let mut rt = polled_runtime(vision_pro_scene);
        rt.state.scene.view3d = scene::Toggle { on: true, supported: true, ..scene::Toggle::default() };
        assert!(scene::body_for(&rt.state).is_some(), "a Vision Pro has a body");
        assert!(scene::active(&rt.state).is_none(), "but shows flat");
        toggle_view3d(&mut rt.state);
        assert!(scene::active(&rt.state).is_some(), "⌘3 shows its body");
        toggle_view3d(&mut rt.state);
        assert!(scene::active(&rt.state).is_none() && !rt.state.scene.view3d.on);
        let mut phone = polled_runtime(demo);
        phone.state.scene.view3d = scene::Toggle { on: true, supported: true, ..scene::Toggle::default() };
        assert!(scene::active(&phone.state).is_some(), "a phone's 3D view is as it was");
    }

    #[test]
    fn a_press_on_a_vision_pro_is_a_pinch_in_order_and_a_phone_keeps_its_touch() {
        let mut rt = polled_runtime(vision_pro_scene);
        rt.state.bezel = bezel::Bezel::with_call(recording_vision_call);
        let samples = [(Phase::Down, 100.0, 200.0), (Phase::Move, 150.0, 220.0), (Phase::Up, 150.0, 220.0)];
        for (phase, x, y) in samples {
            assert!(vision_nav::press(&rt.state, Some("G7"), phase, x, y), "a Vision Pro takes no touch");
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while VISION_CALLS.lock().expect("calls").len() < 3 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let calls = VISION_CALLS.lock().expect("calls").clone();
        let phases: Vec<_> = calls
            .iter()
            .map(|(m, p)| {
                (m.as_str(), p["action"].as_str().unwrap_or(""), p["phase"].as_str().unwrap_or(""), p["device"].as_str().unwrap_or(""))
            })
            .collect();
        assert_eq!(phases, [("vision", "pinch", "down", "G7"), ("vision", "pinch", "move", "G7"), ("vision", "pinch", "up", "G7")]);
        assert_eq!(calls[1].1["x"], 150.0);

        let phone = polled_runtime(demo);
        assert!(!vision_nav::press(&phone.state, Some("A1"), Phase::Down, 1.0, 2.0), "a phone takes a touch");
        let xr = polled_runtime(android_xr_scene);
        assert!(vision_nav::press(&xr.state, None, Phase::Down, 1.0, 2.0), "an XR headset takes the hand ray");
    }

    /// Android XR navigation (#1135): Interact by default (a click pinches), ⌘G (or the toolbar's
    /// eye) is Navigate: a drag turns the head, never past ±89° up or down, held keys walk it at a
    /// steady rate until released, scroll goes forward, ? shows the help, Esc is Interact again.
    #[test]
    fn android_xr_navigates_with_drag_keys_and_scroll_and_switches_modes() {
        use rune::{Key, KeyEvent};
        let mut rt = polled_runtime(android_xr_scene);
        let s = &mut rt.state;
        let text = |t: &str| KeyEvent::from(Key::Text(t.into()));
        assert!(vision_nav::head_tracked(s) && !s.nav.look_around, "Interact to begin with");
        assert!(!vision_nav::input(s, &Input::Down(5.0, 5.0)), "a click is the hand's pinch");
        assert!(!vision_nav::key(s, &text("w")) && !vision_nav::wheel(s, 10.0), "keys type and scroll scrolls");

        // The scene shows no screen, so ⌘G is left alone; the toolbar's eye switches.
        assert!(!vision_nav::key(s, &KeyEvent::from(Key::Command('g'))) && !s.nav.look_around);
        vision_nav::toggle(s);
        assert!(s.nav.look_around && s.status.as_deref() == Some(vision_nav::xr_help().as_str()));

        // A drag 1/10 of the screen right turns 9°.
        assert!(vision_nav::input(s, &Input::Down(0.0, 0.0)));
        assert!(vision_nav::input(s, &Input::Move(128.0, 0.0)));
        assert!(vision_nav::input(s, &Input::Up(128.0, 0.0)));
        let turned = s.nav.head.take();
        assert!(matches!(turned.as_slice(), [t] if (t.yaw - 9.0).abs() < 0.01), "{turned:?}");
        // Dragging far down looks up as far as 89°, no further.
        assert!(vision_nav::input(s, &Input::Down(0.0, 0.0)));
        assert!(vision_nav::input(s, &Input::Move(0.0, 100_000.0)));
        assert!(vision_nav::input(s, &Input::Up(0.0, 100_000.0)));
        assert_eq!(s.nav.head.take().iter().map(|t| t.pitch).sum::<f32>(), 89.0);
        vision_nav::recenter(s);
        assert_eq!(s.nav.pitch.degrees(), 0.0);

        // W held walks forward every tick, gently at first, then steadily; letting go stops it.
        assert!(vision_nav::key(s, &text("w")) && vision_nav::key(s, &text("w")), "key repeat is the same key");
        let mut z = Vec::new();
        for _ in 0..12 {
            vision_nav::tick(s, 1.0 / 60.0);
            z.extend(s.nav.head.take().iter().map(|t| t.by[2]));
        }
        assert_eq!(z.len(), 12);
        assert!(z[0].abs() < z[5].abs() && (z[10] - z[11]).abs() < 1e-6, "{z:?}");
        assert!(vision_nav::key_up(s, &text("w")));
        vision_nav::tick(s, 1.0 / 60.0);
        assert!(s.nav.head.is_empty() && s.nav.held.is_idle());
        assert!(vision_nav::key(s, &KeyEvent::from(Key::Left)) && vision_nav::key_up(s, &KeyEvent::from(Key::Left)));
        assert!(!vision_nav::key(s, &text("x")), "other keys still type");

        // Scrolling up goes forward.
        assert!(vision_nav::wheel(s, 100.0));
        assert!(matches!(s.nav.head.take().as_slice(), [m] if (m.by[2] + 0.2).abs() < 1e-6));

        // ? shows the help, speed cycles, Esc is Interact again.
        assert!(vision_nav::key(s, &text("?")) && s.nav.help);
        vision_nav::cycle_speed(s);
        assert_eq!(s.nav.speed, sim_body::headnav::Speed::Fast);
        assert!(vision_nav::key(s, &KeyEvent::from(Key::Escape)));
        assert!(!s.nav.look_around && !s.nav.help);
        assert!(!vision_nav::input(s, &Input::Down(5.0, 5.0)) && !vision_nav::wheel(s, 10.0));
        assert!(vision_nav::press(s, None, Phase::Down, 1.0, 2.0), "a click pinches again");
    }

    /// Android XR in Navigate: the badge shows over the screen, ? adds
    /// the key help, and the eye again hides both (#1135).
    #[test]
    fn the_xr_screen_shows_the_mode_badge_and_help() {
        let mut rt = runtime(android_xr_scene);
        let act = |rt: &mut Runtime<State>, a: Action| {
            rt.update(|s, _| match a {
                Action::ToggleLookAround => vision_nav::toggle(s),
                _ => vision_nav::cycle_speed(s),
            });
            rt.frame(1.0 / 60.0);
        };
        assert!(rt.find(vision_nav::MODE_BADGE).is_none() && rt.find("xr-navigate").is_some());
        act(&mut rt, Action::ToggleLookAround);
        assert!(rt.state.nav.look_around, "{:?}", rt.state.status);
        assert!(rt.find(vision_nav::MODE_BADGE).is_some() && rt.find(vision_nav::HELP_PANEL).is_none());
        rt.state.nav.help = true;
        rt.frame(1.0 / 60.0);
        assert!(rt.find(vision_nav::HELP_PANEL).is_some());
        act(&mut rt, Action::CycleHeadSpeed);
        assert_eq!(rt.state.nav.speed, sim_body::headnav::Speed::Fast);
        act(&mut rt, Action::ToggleLookAround);
        assert!(!rt.state.nav.look_around && rt.find(vision_nav::MODE_BADGE).is_none() && rt.find(vision_nav::HELP_PANEL).is_none());
    }

    /// The headset's own navigation never reaches a phone, and a headset that is switched off to
    /// another device drops what was held.
    #[test]
    fn navigation_belongs_to_the_headset_it_began_on() {
        use rune::{Key, KeyEvent};
        let mut rt = polled_runtime(android_xr_scene);
        let s = &mut rt.state;
        vision_nav::toggle(s);
        s.nav.held.press(sim_body::headnav::NavKey::Forward);
        s.nav.forget();
        assert!(!s.nav.look_around && s.nav.held.is_idle());
        let phone = &mut polled_runtime(demo).state;
        assert!(!vision_nav::key(phone, &KeyEvent::from(Key::Command('g'))) && !vision_nav::wheel(phone, 10.0));
    }

    /// ⌘G leaves Navigate even when the screen has detached (a reboot); with no screen and
    /// Navigate off it stays free.
    #[test]
    fn command_g_leaves_navigate_with_no_screen() {
        let mut rt = polled_runtime(android_xr_scene);
        let s = &mut rt.state;
        let g = rune::KeyEvent::from(rune::Key::Command('g'));
        assert!(!vision_nav::key(s, &g) && !s.nav.look_around);
        vision_nav::toggle(s);
        assert!(s.nav.look_around);
        assert!(vision_nav::key(s, &g) && !s.nav.look_around);
    }

    /// A key held when the window loses focus is let go: its key-up goes to another window, so
    /// the head would walk until the user came back.
    #[test]
    fn losing_focus_lets_held_keys_go() {
        let mut rt = polled_runtime(android_xr_scene);
        let s = &mut rt.state;
        vision_nav::toggle(s);
        s.nav.held.press(sim_body::headnav::NavKey::Forward);
        vision_nav::tick(s, 1.0 / 60.0);
        assert!(!s.nav.head.is_empty() && !s.nav.held.is_idle());
        s.nav.head.clear();
        let mut tx = Tx::default();
        on_focus(s, false, &mut tx);
        assert!(s.nav.held.is_idle());
        vision_nav::tick(s, 1.0 / 60.0);
        assert!(s.nav.head.is_empty(), "nothing walks after the focus went");
        assert!(s.nav.look_around, "the mode stays");
    }

    /// A running iPhone 17 in the 3D view, from a tilted camera (#1220).
    fn iphone_3d(s: &mut State) {
        select_running(s, "A1", (402, 874), Shape::Rounded);
        s.scene.view3d = scene::Toggle { on: true, supported: true, ..scene::Toggle::default() };
        s.scene.view3d.view = scene::View::new(scene::Preset::ThreeQuarter);
    }

    /// A running Pixel 9 in the 3D view, from a tilted camera (#1220).
    fn pixel_3d(s: &mut State) {
        select_running(s, "pixel_9", (360, 800), Shape::Rounded);
        s.scene.view3d = scene::Toggle { on: true, supported: true, ..scene::Toggle::default() };
        s.scene.view3d.view = scene::View::new(scene::Preset::ThreeQuarter);
    }

    /// A scene with `id` running at `size` and the 3D view on, from the camera at `yaw` and
    /// `pitch` degrees, the device rolled `spin` quarters clockwise in the scene.
    fn view_3d(s: &mut State, yaw: f32, pitch: f32, spin: i32) {
        s.scene.view3d = scene::Toggle { on: true, supported: true, ..scene::Toggle::default() };
        let camera = scene::Camera { yaw: yaw.to_radians(), pitch: pitch.to_radians(), ..scene::Camera::default() };
        s.scene.view3d.view.camera = scene::Motion::still(camera);
        s.scene.view3d.view.spin = scene::Motion::still(-spin as f32 * std::f32::consts::FRAC_PI_2);
    }

    /// Where `uv` of `target`'s upright frame is drawn, in window points, with the slot's rect.
    fn drawn_at(rt: &Runtime<State>, target: scene::Target, uv: [f32; 2]) -> Option<([f32; 2], [f32; 4])> {
        let ([x, y, w, h], _) = rt.presented("scene-3d")?;
        let p = scene::project(&rt.state, [w, h], target, uv)?;
        Some(([x + p[0], y + p[1]], [x, y, w, h]))
    }

    /// Presses at window point `from`, drags through `via` to `to`, lets go, and takes what was
    /// queued for the device.
    fn gesture(rt: &mut Runtime<State>, from: [f32; 2], via: &[[f32; 2]], to: [f32; 2]) -> Vec<Input> {
        rt.state.inputs.clear();
        rt.pointer_down(from[0], from[1]);
        rt.frame(1.0 / 60.0);
        for p in via {
            rt.pointer_move(p[0], p[1]);
            rt.frame(1.0 / 60.0);
        }
        rt.pointer_move(to[0], to[1]);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(to[0], to[1]);
        rt.frame(1.0 / 60.0);
        std::mem::take(&mut rt.state.inputs)
    }

    /// `input`'s pixel when it is a touch of `phase`.
    fn at(input: &Input, phase: Phase) -> Option<(f32, f32)> {
        match input {
            Input::Down(x, y) if phase == Phase::Down => Some((*x, *y)),
            Input::Move(x, y) if phase == Phase::Move => Some((*x, *y)),
            Input::Up(x, y) if phase == Phase::Up => Some((*x, *y)),
            _ => None,
        }
    }

    fn within(got: Option<(f32, f32)>, want: (f32, f32), what: &str) {
        let got = got.unwrap_or_else(|| panic!("{what}: no such input"));
        assert!((got.0 - want.0).abs() <= 1.0 && (got.1 - want.1).abs() <= 1.0, "{what}: {got:?} vs {want:?}");
    }

    /// A tap, a swipe and a drag on the drawn screen of a tilted iPhone and a tilted Android phone
    /// land on the device pixels they are drawn over, not on the flat screen beneath the slot.
    #[test]
    fn taps_swipes_and_drags_on_a_tilted_screen_reach_the_device_pixel_they_are_drawn_over() {
        for (what, scene_fn, size) in [("iPhone", iphone_3d as fn(&mut State), (402.0, 874.0)), ("Pixel", pixel_3d, (360.0, 800.0))] {
            let mut rt = runtime(scene_fn);
            assert_eq!(rt.state.screen_size(), (size.0 as u32, size.1 as u32), "{what}");
            // A tap on the middle of the third row of icons.
            let tap = [0.25, 0.4];
            let (at_tap, slot) = drawn_at(&rt, scene::Target::Device, tap).expect("drawn");
            let want = (tap[0] * size.0, tap[1] * size.1);
            let sent = gesture(&mut rt, at_tap, &[], at_tap);
            within(sent.first().and_then(|i| at(i, Phase::Down)), want, &format!("{what} tap down"));
            within(sent.last().and_then(|i| at(i, Phase::Up)), want, &format!("{what} tap up"));
            // A swipe up the launcher: from the bottom third to the top third, through its middle.
            let (from, _) = drawn_at(&rt, scene::Target::Device, [0.5, 0.8]).expect("drawn");
            let (mid, _) = drawn_at(&rt, scene::Target::Device, [0.5, 0.5]).expect("drawn");
            let (to, _) = drawn_at(&rt, scene::Target::Device, [0.5, 0.2]).expect("drawn");
            let sent = gesture(&mut rt, from, &[mid], to);
            within(sent.first().and_then(|i| at(i, Phase::Down)), (0.5 * size.0, 0.8 * size.1), &format!("{what} swipe down"));
            within(sent.iter().find_map(|i| at(i, Phase::Move)), (0.5 * size.0, 0.5 * size.1), &format!("{what} swipe through"));
            within(sent.last().and_then(|i| at(i, Phase::Up)), (0.5 * size.0, 0.2 * size.1), &format!("{what} swipe up"));
            // Dragging the shade down past the screen's bottom edge goes on at the edge, not
            // beyond it, and not to the camera.
            let camera = rt.state.scene.view3d.view.camera_now();
            let (top, _) = drawn_at(&rt, scene::Target::Device, [0.5, 0.02]).expect("drawn");
            let below = [top[0], slot[1] + slot[3] - 1.0];
            let sent = gesture(&mut rt, top, &[], below);
            within(sent.first().and_then(|i| at(i, Phase::Down)), (0.5 * size.0, 0.02 * size.1), &format!("{what} shade down"));
            let up = sent.last().and_then(|i| at(i, Phase::Up)).expect("up");
            assert!(up.1 > 0.9 * size.1 && up.1 <= size.1 - 1.0, "{what}: the drag past the edge ends on it: {up:?}");
            assert_eq!(rt.state.scene.view3d.view.camera_now(), camera, "{what}: the camera stayed");
        }
    }

    /// An environment lights the glass (#1378), and the hand's sway runs: a tap still lands on the
    /// device pixel it is drawn over, a drag goes on past the screen's edge as before, and the
    /// dev overlays are still drawn over the screen and still take the pointer.
    #[test]
    fn taps_and_overlays_work_through_the_environments_glass() {
        fn lit(s: &mut State) {
            iphone_3d(s);
            s.scene.envfx.fix(&sim_body::environment::Settings { name: "daylight".into(), ..Default::default() });
            s.scene.envfx.started = Some(std::time::Instant::now());
        }
        fn lit_overlays(s: &mut State) {
            overlays::scene(s);
            s.scene.envfx.fix(&sim_body::environment::Settings { name: "daylight".into(), ..Default::default() });
        }
        let mut rt = runtime(lit);
        assert!(rt.state.scene.envfx.resolved().is_some_and(|r| r.motion.moves()), "the sway runs");
        for _ in 0..3 {
            let tap = [0.25, 0.4];
            let (at_tap, _) = drawn_at(&rt, scene::Target::Device, tap).expect("drawn");
            let sent = gesture(&mut rt, at_tap, &[], at_tap);
            within(sent.first().and_then(|i| at(i, Phase::Down)), (0.25 * 402.0, 0.4 * 874.0), "tap down");
            within(sent.last().and_then(|i| at(i, Phase::Up)), (0.25 * 402.0, 0.4 * 874.0), "tap up");
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        // The same view without an environment draws the screen at the same place.
        let plain = runtime(iphone_3d);
        assert_eq!(drawn_at(&rt, scene::Target::Device, [0.5, 0.5]), drawn_at(&plain, scene::Target::Device, [0.5, 0.5]));
        // The dev overlays are Rune layers over the screen element, not part of the scene: they
        // are drawn and take the pointer as before while an environment is set (3D draws them with
        // #1354).
        let rt = runtime(lit_overlays);
        assert!(rt.state.scene.envfx.resolved().is_some());
        assert!(rt.find("overlay-grid-x0").is_some(), "the grid is over the screen");
        assert!(overlays::takes_pointer(&rt.state), "the ruler still takes the pointer");
    }

    /// Every touch form factor, tilted, zoomed and panned: a point drawn on the screen (projected
    /// forward, then pressed) is the device pixel it was projected from, a swipe goes through its
    /// middle, and a press beside the screen sends nothing (#1220).
    #[test]
    fn a_projected_point_round_trips_to_its_device_pixel_on_every_form_factor() {
        type Scene = fn(&mut State);
        let kinds: [(&str, Scene); 9] = [
            ("phone", iphone_3d),
            ("tablet", |s| select_running(s, "pixel_tablet", (1280, 800), Shape::Rounded)),
            ("ipad", |s| select_running(s, "D4", (834, 1210), Shape::Rounded)),
            ("round watch", |s| select_running(s, "wear_round", (454, 454), Shape::Round)),
            ("apple watch", |s| select_running(s, "E5", (416, 496), Shape::Rounded)),
            ("tv", |s| select_running(s, "google_tv", (960, 540), Shape::Rectangle)),
            ("apple tv", |s| select_running(s, "F6", (960, 540), Shape::Rectangle)),
            ("foldable (unfolded)", |s| select_running(s, "pixel_fold", (552, 460), Shape::Rectangle)),
            ("carplay", carplay_scene),
        ];
        for (what, scene_fn) in kinds {
            for (zoom, pan) in [(0.0, [0.0, 0.0]), (0.6, [0.05, -0.04])] {
                let mut st = init();
                scene_fn(&mut st);
                view_3d(&mut st, 28.0, 14.0, 0);
                let mut camera = st.scene.view3d.view.camera_now();
                (camera.zoom, camera.pan) = (zoom, pan);
                st.scene.view3d.view.camera = scene::Motion::still(camera);
                let mut rt = Runtime::new(st, view::view, (1340.0, 870.0), Env::new(true, 2.0));
                rt.frame(0.0);
                rt.frame(1.0 / 60.0);
                let (w, h) = rt.state.screen_size();
                let (size, label) = ((w as f32, h as f32), format!("{what} zoom {zoom}"));
                // The middle is inside any screen, round ones included; a swipe through it goes
                // as continuous phases in order.
                let (a, _) = drawn_at(&rt, scene::Target::Device, [0.4, 0.5]).unwrap_or_else(|| panic!("{label}: drawn"));
                let (b, _) = drawn_at(&rt, scene::Target::Device, [0.5, 0.5]).expect("drawn");
                let (c, _) = drawn_at(&rt, scene::Target::Device, [0.6, 0.5]).expect("drawn");
                let sent = gesture(&mut rt, a, &[b], c);
                within(sent.first().and_then(|i| at(i, Phase::Down)), (0.4 * size.0, 0.5 * size.1), &format!("{label} down"));
                within(sent.iter().find_map(|i| at(i, Phase::Move)), (0.5 * size.0, 0.5 * size.1), &format!("{label} move"));
                within(sent.last().and_then(|i| at(i, Phase::Up)), (0.6 * size.0, 0.5 * size.1), &format!("{label} up"));
                assert!(
                    matches!(sent.first(), Some(Input::Down(..))) && sent.iter().filter(|i| matches!(i, Input::Up(..))).count() == 1,
                    "{label}: {sent:?}"
                );
                // Beside the body: the camera's, nothing for the device.
                let ([sx, sy, ..], _) = rt.presented("scene-3d").expect("slot");
                let sent = gesture(&mut rt, [sx + 3.0, sy + 3.0], &[], [sx + 3.0, sy + 3.0]);
                assert!(sent.is_empty(), "{label}: a press off the screen sent {sent:?}");
            }
        }
    }

    /// The same point is the same pixel from any side the screen can be seen from, spun a
    /// quarter, turned over, or turned by the guest's orientation; beside the screen and on a
    /// screen turned away the press is the camera's.
    #[test]
    fn a_spun_or_rotated_device_maps_by_its_upright_frame_and_a_turned_away_screen_is_the_cameras() {
        for spin in [1, 2, 3] {
            let mut rt = runtime(|s| {
                iphone_3d(s);
                view_3d(s, 25.0, 15.0, 1);
            });
            rt.state.scene.view3d.view.spin = scene::Motion::still(-spin as f32 * std::f32::consts::FRAC_PI_2);
            rt.frame(1.0 / 60.0);
            let (p, _) = drawn_at(&rt, scene::Target::Device, [0.3, 0.7]).expect("drawn");
            let sent = gesture(&mut rt, p, &[], p);
            within(sent.first().and_then(|i| at(i, Phase::Down)), (0.3 * 402.0, 0.7 * 874.0), &format!("spun {spin}"));
        }
        // The guest's own orientation: a landscape phone shown upright 800x360.
        let mut rt = runtime(|s| {
            turned_scene(s);
            view_3d(s, -35.0, 20.0, 0);
        });
        assert_eq!(rt.state.screen_size(), (800, 360));
        let (p, _) = drawn_at(&rt, scene::Target::Device, [0.8, 0.25]).expect("drawn");
        let sent = gesture(&mut rt, p, &[], p);
        within(sent.first().and_then(|i| at(i, Phase::Down)), (0.8 * 800.0, 0.25 * 360.0), "landscape");
        // Beside the device the drag orbits.
        let ([sx, sy, ..], _) = rt.presented("scene-3d").expect("slot");
        let before = rt.state.scene.view3d.view.camera_now();
        let sent = gesture(&mut rt, [sx + 4.0, sy + 4.0], &[], [sx + 40.0, sy + 30.0]);
        assert!(sent.is_empty(), "{sent:?}");
        assert_ne!(rt.state.scene.view3d.view.camera_now(), before, "the camera moved");
        // Turned over, the back faces the camera: there is no screen to touch.
        let mut rt = runtime(|s| {
            iphone_3d(s);
            view_3d(s, 0.0, 0.0, 0);
            s.scene.view3d.view.flip = scene::Motion::still(std::f32::consts::PI);
        });
        let ([sx, sy, sw, sh], _) = rt.presented("scene-3d").expect("slot");
        let before = rt.state.scene.view3d.view.camera_now();
        let sent = gesture(&mut rt, [sx + sw / 2.0, sy + sh / 2.0], &[], [sx + sw / 2.0 + 60.0, sy + sh / 2.0]);
        assert!(sent.is_empty(), "no touch through the back: {sent:?}");
        assert_ne!(rt.state.scene.view3d.view.camera_now(), before, "the drag orbited");
    }

    /// A half-folded Duo: each panel's half of the inner screen maps to its own pixels through
    /// the hinge, and a point the other panel stands in front of isn't pressed.
    #[test]
    fn a_half_folded_duo_maps_each_panel_to_its_own_half_and_a_covered_point_is_not_pressed() {
        for scene_fn in [duo_half_scene as fn(&mut State), foldable_half_scene] {
            let mut rt = runtime(scene_fn);
            let (w, h) = rt.state.screen_size();
            let (ow, oh) = (w as f32, h as f32);
            let ([sx, sy, sw, sh], _) = rt.presented("scene-3d").expect("slot");
            let mut seen = 0;
            let mut hidden = 0;
            let mut halves = [0, 0];
            for u in [0.1, 0.3, 0.45, 0.55, 0.7, 0.9] {
                for v in [0.1, 0.5, 0.9] {
                    let uv = [u, v];
                    let (p, _) = drawn_at(&rt, scene::Target::Device, uv).expect("drawn");
                    let sent = gesture(&mut rt, p, &[], p);
                    // The device's pixel is the point's own when nothing stands in front of it.
                    let Some(down) = sent.first().and_then(|i| at(i, Phase::Down)) else {
                        hidden += 1;
                        continue;
                    };
                    // Whatever it pressed is drawn at that point of the slot.
                    let back = scene::project(&rt.state, [sw, sh], scene::Target::Device, [down.0 / ow, down.1 / oh]).expect("drawn");
                    assert!(
                        (sx + back[0] - p[0]).abs() < 2.0 && (sy + back[1] - p[1]).abs() < 2.0,
                        "{uv:?}: {down:?} is drawn at {back:?}, not {p:?}"
                    );
                    if (down.0 / ow - u).abs() < 0.01 && (down.1 / oh - v).abs() < 0.01 {
                        seen += 1;
                        halves[usize::from(u > 0.5)] += 1;
                    }
                }
            }
            assert!(
                halves[0] > 0 && halves[1] > 0,
                "points on both panels reach their own pixels: {halves:?} ({seen} of 18, {hidden} covered)"
            );
        }
    }

    /// A Pixel Fold folded most of the way and seen from the side its panels fold toward: the
    /// near panel stands in front of part of the inner screen, which isn't pressed there (and
    /// never reaches a wrong pixel instead); what the near panel leaves open is.
    #[test]
    fn a_panel_standing_in_front_of_the_inner_screen_hides_the_part_behind_it() {
        for (angle, yaw) in [(40.0, 40.0), (20.0, 70.0)] {
            let mut st = init();
            foldable_scene(&mut st);
            view_3d(&mut st, yaw, 10.0, 0);
            scene::rest_hinge(&mut st, angle);
            let mut rt = Runtime::new(st, view::view, (1340.0, 870.0), Env::new(true, 2.0));
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            let (w, h) = rt.state.screen_size();
            let (mut covered, mut open) = (0, 0);
            for u in [0.1, 0.3, 0.45, 0.55, 0.7, 0.9] {
                for v in [0.1, 0.5, 0.9] {
                    let Some((p, _)) = drawn_at(&rt, scene::Target::Device, [u, v]) else { continue };
                    match gesture(&mut rt, p, &[], p).first().and_then(|i| at(i, Phase::Down)) {
                        None => covered += 1,
                        Some((x, y)) => {
                            assert!(
                                (x / w as f32 - u).abs() < 0.01 && (y / h as f32 - v).abs() < 0.01,
                                "{angle}/{yaw}: ({u}, {v}) reached {x},{y}"
                            );
                            open += 1;
                        }
                    }
                }
            }
            assert!(covered > 0 && open > 0, "{angle}/{yaw}: {covered} covered, {open} open");
        }
    }

    /// What a pointer move over the 3D view costs now that it casts a ray at the drawn body:
    /// the scene rebuilt from the state and one ray, over the screen (stops at the first hit),
    /// beside the body, and on the back of a body seen from behind (every part is tested).
    /// `cargo test --release -- --ignored --nocapture pointer_cost`.
    #[test]
    #[ignore = "a measurement"]
    fn pointer_cost() {
        let rt = runtime(iphone_3d);
        let ([_, _, w, h], _) = rt.presented("scene-3d").expect("slot");
        let (on, _) = drawn_at(&rt, scene::Target::Device, [0.5, 0.5]).expect("drawn");
        let ([sx, sy, ..], _) = rt.presented("scene-3d").expect("slot");
        let over = [on[0] - sx, on[1] - sy];
        for (what, at) in [("over the screen", over), ("beside the body", [3.0, 3.0])] {
            let n = 200;
            let t = std::time::Instant::now();
            for _ in 0..n {
                let pick = scene::pick(&rt.state, [w, h]).expect("3D on");
                std::hint::black_box(pick.at(at));
            }
            eprintln!("{what}: {:.3} ms per move (scene rebuilt and one ray)", t.elapsed().as_secs_f64() * 1000.0 / n as f64);
        }
        let pick = scene::pick(&rt.state, [w, h]).expect("3D on");
        let n = 2000;
        let t = std::time::Instant::now();
        for _ in 0..n {
            std::hint::black_box(pick.at(over));
        }
        eprintln!("one ray over the screen: {:.3} ms", t.elapsed().as_secs_f64() * 1000.0 / n as f64);
    }

    /// The head unit beside an iPhone is the CarPlay display's: a tap on it is a CarPlay touch
    /// at its own pixels, and the iPhone's screen beside it is the iPhone's.
    #[test]
    fn a_tap_on_the_companion_head_unit_is_a_carplay_touch_at_its_pixels() {
        let mut rt = runtime(|s| {
            scene::carplay_pair_scene(s);
            view_3d(s, 0.0, 0.0, 0);
        });
        assert!(scene::paired(&rt.state), "the head unit stands beside the iPhone");
        let (w, h) = (sim_core::carplay::WIDTH as f32, sim_core::carplay::HEIGHT as f32);
        let (p, _) = drawn_at(&rt, scene::Target::Companion, [0.25, 0.5]).expect("the head unit is drawn");
        let sent = gesture(&mut rt, p, &[], p);
        assert!(
            matches!(sent.first(), Some(Input::Companion(x, y, Phase::Down)) if (x - 0.25 * w).abs() <= 1.0 && (y - 0.5 * h).abs() <= 1.0),
            "{sent:?}"
        );
        assert!(matches!(sent.last(), Some(Input::Companion(_, _, Phase::Up))), "{sent:?}");
        let (p, _) = drawn_at(&rt, scene::Target::Device, [0.5, 0.5]).expect("the iPhone is drawn");
        let sent = gesture(&mut rt, p, &[], p);
        within(sent.first().and_then(|i| at(i, Phase::Down)), (0.5 * 402.0, 0.5 * 874.0), "the iPhone");
    }

    /// A pointer over the drawn screen is the device's cursor, beside it the open hand, and a
    /// screen drawn at a tilt is hovered where it is drawn, not where the flat one lies.
    #[test]
    fn the_cursor_follows_the_drawn_screen() {
        let mut rt = runtime(iphone_3d);
        let (p, _) = drawn_at(&rt, scene::Target::Device, [0.5, 0.5]).expect("drawn");
        rt.pointer_move(p[0], p[1]);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.scene.view3d.view.over_screen);
        let ([sx, sy, ..], _) = rt.presented("scene-3d").expect("slot");
        rt.pointer_move(sx + 3.0, sy + 3.0);
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.scene.view3d.view.over_screen);
    }

    /// One click on the 3D view must not blur the device: keys still reach it.
    #[test]
    fn keys_still_reach_the_device_after_a_click_on_the_3d_view() {
        let mut rt = runtime(three_d);
        press(&mut rt, "scene-3d");
        rt.state.inputs.clear();
        rt.key(KeyEvent::from(Key::Text("a".into())));
        rt.key(KeyEvent::from(Key::Enter));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.inputs.len(), 2, "{:?}", rt.state.inputs);
        assert!(matches!(&rt.state.inputs[0], Input::Key(KeyAction::Strokes(s)) if s[0].usage == 0x04));
    }

    #[test]
    fn cmd_3_toggles_the_3d_view_where_the_compositor_draws_it() {
        let mut rt = polled_runtime(demo);
        rt.on_key = Some(on_key);
        rt.state.scene.view3d.supported = true;
        rt.key(cmd('3'));
        rt.frame(1.0 / 60.0);
        assert!(rt.state.scene.view3d.on);
        assert!(rt.find("scene-3d").is_some());
        assert_eq!(rt.state.status.as_deref(), Some(scene::ON));
        rt.key(cmd('3'));
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.scene.view3d.on);
        assert!(rt.find("scene-3d").is_none());
        assert_eq!(rt.state.status, None, "off says nothing");
        // No compositor (live Rust editing): the toggle says why it does nothing.
        rt.state.scene.view3d.supported = false;
        rt.key(cmd('3'));
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.scene.view3d.on);
        assert_eq!(rt.state.status.as_deref(), Some(scene::UNAVAILABLE));
        assert!(rt.find("scene-3d").is_none());
    }

    /// #954: the flat screen is the 3D view's texture, so ⌘3 lands it whole where the compositor
    /// samples it from the first frame: not faded in from black over Rune's entrance fade (a black
    /// face for ~0.3 s), not sliding there on a spring. Off again, the flat view is whole at once.
    /// A Duo's hinge controls say its angle from that first frame.
    #[test]
    fn cmd_3_shows_the_screen_whole_on_the_first_3d_frame() {
        for (name, scene) in [("android", android_scene as fn(&mut State)), ("demo", demo), ("duo", duo_scene)] {
            let mut rt = polled_runtime(scene);
            rt.on_key = Some(on_key);
            rt.state.scene.view3d.supported = true;
            run_for(&mut rt, 1.0);
            let flat = rt.presented("device-screen").expect("the flat screen");
            rt.key(cmd('3'));
            rt.frame(1.0 / 60.0);
            let (slot, _) = rt.presented("scene-3d").unwrap_or_else(|| panic!("{name}: the slot on the first frame"));
            let (screen, opacity) = rt.presented("device-screen").expect("the screen under the slot");
            assert_eq!(opacity, 1.0, "{name}: the scene's texture is whole, not fading in");
            let (w, h) = rt.state.screen_size();
            let bleed = scene::bleed(&rt.state);
            let want = scene::screen_rect(slot, 1.0, [bezel::BAND, w as f32 / h as f32, bleed[0], bleed[1]]);
            assert!(
                screen.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.01),
                "{name}: where it is sampled at once: {screen:?} vs {want:?}"
            );
            if name == "duo" {
                let said = hinge_el(&rt, "hinge-angle").text.unwrap_or_default();
                assert_eq!(said, "177° opened", "{name}: the slider says the open Duo's angle from the first frame");
            }
            run_for(&mut rt, 1.0);
            rt.key(cmd('3'));
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.presented("device-screen"), Some(flat), "{name}: 3D off, the flat screen whole where it was");
        }
    }

    /// Runs frames at 60 Hz for `secs`.
    fn run_for(rt: &mut Runtime<State>, secs: f64) {
        for _ in 0..(secs * 60.0).round() as usize {
            rt.frame(1.0 / 60.0);
        }
    }

    /// A foldable in the 3D view, open flat: the iPhone Duo's inner screen, the Pixel Fold's.
    fn duo_3d(s: &mut State) {
        duo_scene(s);
        s.scene.view3d = scene::Toggle { on: true, supported: true, ..scene::Toggle::default() };
    }

    fn fold_3d(s: &mut State) {
        foldable_scene(s);
        s.scene.view3d = scene::Toggle { on: true, supported: true, ..scene::Toggle::default() };
    }

    fn hinge_el(rt: &Runtime<State>, key: &str) -> rune::ElementInfo {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("{key} is on screen"))
    }

    fn hinge_target(rt: &Runtime<State>) -> f32 {
        rt.state.scene.hinge.track.as_ref().map(scene::hinge::Track::target).expect("track")
    }

    /// A media capture (`SIMEE_MEDIA=1`) leaves the hinge controls out and the body where it was
    /// (#944): the controls are pinned over the stage, so nothing else moves.
    #[test]
    fn media_capture_hides_the_hinge_controls_without_moving_the_body() {
        let shown = runtime(duo_half_scene);
        assert!(shown.find("hinge-slider").is_some(), "the controls show by default");
        let media = runtime(|s| {
            duo_half_scene(s);
            s.media = true;
        });
        for key in ["hinge-slider", "hinge-toggle", "hinge-angle"] {
            assert!(media.find(key).is_none(), "{key} hidden");
        }
        assert_eq!(shown.presented("scene-3d").map(|p| p.0), media.presented("scene-3d").map(|p| p.0), "same slot");
        assert_eq!(shown.find("device-screen").is_some(), media.find("device-screen").is_some());
    }

    /// #1440: the environment's frame-time HUD and a foldable's hinge controls share the stage's
    /// bottom-left corner: the HUD sits above the controls, and at the corner's own inset where
    /// there are none.
    #[test]
    fn the_environment_hud_clears_the_hinge_controls() {
        fn lit(scene: fn(&mut State)) -> impl Fn(&mut State) {
            move |s| {
                scene(s);
                s.scene.envfx.fix(&sim_body::environment::Settings { name: "daylight".into(), ..Default::default() });
                s.scene.envfx.set_hud("16.0 ms avg · p95 16.5 · 62 fps · high");
            }
        }
        let mut s = init();
        lit(fold_3d)(&mut s);
        // `polled_runtime` takes a plain fn: build the runtime from the prepared state.
        let mut rt = Runtime::new(s, view::view, (1340.0, 870.0), Env::new(true, 2.0));
        rt.poll = Some(poll);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        let (hud, hinge) = (hinge_el(&rt, scene::environment::HUD_KEY).target, hinge_el(&rt, "hinge-controls").target);
        assert!(hud[1] + hud[3] <= hinge[1], "the HUD {hud:?} is above the hinge controls {hinge:?}");
        assert_eq!(hud[0], hinge[0], "and in the same column");
        let mut s = init();
        lit(iphone_3d)(&mut s);
        let rt = {
            let mut rt = Runtime::new(s, view::view, (1340.0, 870.0), Env::new(true, 2.0));
            rt.frame(0.0);
            rt
        };
        assert!(rt.find("hinge-controls").is_none() && rt.find(scene::environment::HUD_KEY).is_some());
    }

    /// #1485: the record button sits above a foldable's hinge controls in 3D, and at its own inset
    /// where there are none.
    #[test]
    fn the_record_button_clears_the_hinge_controls() {
        let bottom = |rt: &Runtime<State>, key: &str| {
            let e = hinge_el(rt, key).target;
            e[1] + e[3]
        };
        let mut rt = polled_runtime(fold_3d);
        rt.frame(1.0 / 60.0);
        let (bar, hinge) = (hinge_el(&rt, record::BAR_KEY).target, hinge_el(&rt, "hinge-controls").target);
        assert!(bar[1] + bar[3] <= hinge[1], "the record bar {bar:?} is above the hinge controls {hinge:?}");
        let mut rt = polled_runtime(iphone_3d);
        rt.frame(1.0 / 60.0);
        let stage = hinge_el(&rt, "stage-area").target;
        assert!(rt.find("hinge-controls").is_none());
        assert!(stage[1] + stage[3] - bottom(&rt, record::BAR_KEY) <= record::INSET + 0.5, "a phone keeps the plain inset");
    }

    /// One hinge path for every foldable (#154): the toggle and the slider set one target, and the
    /// drawn hinge sweeps there on its profile's curve along the body's own hinge, for the iPhone
    /// Duo and the Pixel Fold alike.
    #[test]
    fn every_foldable_folds_by_the_same_toggle_slider_and_motion() {
        for (name, scene) in [("iPhone Duo", duo_3d as fn(&mut State)), ("Pixel Fold", fold_3d)] {
            let mut rt = polled_runtime(scene);
            rt.frame(1.0 / 60.0);
            let (range, profile) =
                rt.state.scene.hinge.track.as_ref().map(|k| (k.range, k.profile)).unwrap_or_else(|| panic!("{name}: a hinge track"));
            let open = scene::hinge::opened(profile, range);
            assert_eq!(scene::hinge_angle(&rt.state), Some(open), "{name}: open, as its inner screen says");
            assert!(hinge_el(&rt, "hinge-angle").text.is_some_and(|t| t.ends_with("° opened")), "{name}");
            // The toggle shuts it by the same motion.
            press(&mut rt, "hinge-toggle");
            assert_eq!(rt.state.scene.hinge.track.as_ref().map(scene::hinge::Track::target), Some(range.0), "{name}");
            let sweep = rt.state.scene.hinge.track.as_ref().map(scene::hinge::Track::seconds).expect("track");
            assert!((sweep - profile.close.seconds * f64::from(open / 180.0)).abs() < 1e-6, "{name}: the profile's close");
            run_for(&mut rt, sweep / 2.0);
            let mid = scene::hinge_angle(&rt.state).expect("drawn");
            assert!(mid > range.0 && mid < open, "{name}: on its way, not snapped: {mid}");
            run_for(&mut rt, sweep);
            assert_eq!(scene::hinge_angle(&rt.state), Some(range.0), "{name}: shut");
            assert!(hinge_el(&rt, "hinge-angle").text.is_some_and(|t| t.ends_with("closed")), "{name}");
            assert!(!rt.state.scene.hinge.track.as_ref().expect("track").moving(rt.state.scene.view3d.view.clock), "{name}: at rest");
            // And opens it flat again.
            press(&mut rt, "hinge-toggle");
            run_for(&mut rt, profile.open.seconds + 0.1);
            assert_eq!(scene::hinge_angle(&rt.state), Some(open), "{name}");
            // A drag on the slider moves the target continuously across the whole range.
            let r = hinge_el(&rt, "hinge-slider").rect;
            let y = r[1] + r[3] / 2.0;
            rt.pointer_down(r[0] + r[2] * 0.75, y);
            rt.frame(1.0 / 60.0);
            let quarter = |f: f32| range.0 + f * (range.1 - range.0);
            assert!((hinge_target(&rt) - quarter(0.75)).abs() < 2.0, "{name}: {}", hinge_target(&rt));
            assert!(rt.state.scene.hinge.track.as_ref().is_some_and(|k| k.dragging));
            let mut last = hinge_target(&rt);
            for f in [0.6, 0.45, 0.3] {
                rt.pointer_move(r[0] + r[2] * f, y);
                rt.frame(1.0 / 60.0);
                let now = scene::hinge_angle(&rt.state).expect("drawn");
                assert!(hinge_target(&rt) < last, "{name}: the target follows the hand");
                last = hinge_target(&rt);
                assert!(now > hinge_target(&rt), "{name}: the drawn hinge eases after it: {now} vs {}", hinge_target(&rt));
            }
            rt.pointer_up(r[0] + r[2] * 0.3, y);
            rt.frame(1.0 / 60.0);
            assert!(rt.state.scene.hinge.track.as_ref().is_some_and(|k| !k.dragging), "{name}: let go");
            run_for(&mut rt, profile.open.seconds + 0.1);
            // Where it was let go: there for a device that takes any angle, on the posture sent for
            // one that takes postures (the Duo: 54° is the book).
            let rest = scene::hinge::resting(profile, quarter(0.3));
            assert!((scene::hinge_angle(&rt.state).expect("drawn") - rest).abs() < 2.0, "{name}: lands where the device goes: {rest}");
        }
    }

    /// An iPhone Duo's inner screen is stored a quarter turn from upright: the view turns it
    /// upright, landscape, and in 3D the body lies as the device does, unrolled, hinge upright
    /// (#880). Folded, the cover screen shows as it is, on the body unrolled too.
    #[test]
    fn the_duo_shows_each_screen_upright_on_a_body_that_turns_with_it() {
        let mut rt = polled_runtime(duo_3d);
        rt.frame(1.0 / 60.0);
        let (w, h) = sim_core::duo::INNER_PX;
        assert_eq!((rt.state.screen_size(), rt.state.screen_rotation()), ((h, w), DUO_INNER_TURN), "upright: landscape");
        assert_eq!(rt.state.screen_view(), ((h, w), DUO_INNER_TURN), "read together, the same (#957)");
        let body = scene::body_for(&rt.state).expect("the Duo's body");
        let open = scene::place(&body, rt.state.screen_size(), rt.state.screen_rotation()).expect("placed");
        assert_eq!((open.display, open.quarters), (sim_core::screen_spec::Display::Inner, 0), "unfolded: the body unrolled");
        let shut = scene::place(&body, sim_core::duo::OUTER_PX, Rotation::Deg0).expect("placed");
        assert_eq!((shut.display, shut.quarters), (sim_core::screen_spec::Display::Outer, 0), "folded: the cover, unrolled");
        // The flat view draws the stored frame turned upright in a landscape box.
        let flat = polled_runtime(duo_scene);
        let [_, _, bw, bh] = hinge_el(&flat, "device-screen").rect;
        assert!(bw > bh, "a landscape screen: {bw}x{bh}");
        assert!(flat.find("device-pixels").is_some(), "the turned picture");
    }

    /// #957 item 1: a redraw takes a live screen's size and turn from one snapshot of the screen
    /// shown, so an iPhone Duo's fold swap between two reads can't box the cover and turn it as
    /// the inner screen. Before a device connects or its first frame, as it was.
    #[test]
    fn a_redraw_reads_a_live_screens_size_and_turn_once() {
        let (inner, outer) = (sim_core::duo::INNER_PX, sim_core::duo::OUTER_PX);
        let shared = device::Shared::default();
        shared.follow_screen(Some(DUO_INNER_TURN), Some(inner), false);
        let before = shared.view_reads.load(Ordering::Relaxed);
        assert_eq!(live_view_of(Some(&shared)), (Some(DUO_INNER_TURN.turned(inner)), DUO_INNER_TURN), "the inner screen, upright");
        assert_eq!(shared.view_reads.load(Ordering::Relaxed) - before, 1, "one snapshot");
        shared.follow_screen(Some(Rotation::Deg0), Some(outer), false);
        assert_eq!(live_view_of(Some(&shared)), (Some(outer), Rotation::Deg0), "folded: the cover, as it is");
        // The same answers as the size and the turn read apart, once the screen rests (#958).
        assert_eq!(live_view_of(Some(&shared)), (shared.size(), live_turn_of(Some(&shared))));
        let unframed = device::Shared::default();
        unframed.follow(Some(DUO_INNER_TURN), false);
        assert_eq!(live_view_of(Some(&unframed)), (None, DUO_INNER_TURN), "before its first frame");
        assert_eq!(live_view_of(None), (None, Rotation::Deg0), "before a device connects");
    }

    /// The live touch path on an iPhone Duo (#880): `apply` and `edge_touch` send a live device
    /// `live_point`'s answer for the window's turn, which lands an upright touch, and a bezel
    /// drag's edge, on the stored panel of the Duo's inner screen in portrait (a quarter turn).
    #[test]
    fn live_touches_on_a_duos_inner_screen_land_on_its_stored_panel() {
        use ScreenEdge::{Bottom, Left, Right, Top};
        let (inner, outer) = (sim_core::duo::INNER_PX, sim_core::duo::OUTER_PX);
        let turn = DUO_INNER_TURN;
        let (w, h) = inner;
        assert_eq!(turn.turned(inner), (h, w));
        let at = |p, edge| live_point_of(turn, Some(inner), p, edge);
        assert_eq!(at((0.0, (w - 1) as f32), Some(Bottom)), (((w - 1) as f32, (h - 1) as f32), Some(Right)), "home edge");
        assert_eq!(at(((h - 1) as f32, 0.0), Some(Top)), ((0.0, 0.0), Some(Left)));
        assert_eq!(at((0.0, 0.0), Some(Left)), ((0.0, (h - 1) as f32), Some(Bottom)));
        assert_eq!(at((1426.5, 1003.5), None), ((1003.0, 1426.0), None), "the center stays the center");
        // Unturned (the cover), and before a frame: as they are.
        assert_eq!(live_point_of(Rotation::Deg0, Some(outer), (10.5, 20.5), Some(Bottom)), ((10.5, 20.5), Some(Bottom)));
        assert_eq!(live_point_of(turn, None, (10.5, 20.5), None), ((10.5, 20.5), None));
        assert_eq!(live_turn_of(None), Rotation::Deg0, "before a device connects");
    }

    /// #912: the window turns a live iOS screen by the API's own turn (`sim_api::upright_turn`,
    /// which the capture thread reads into `Shared::turn`), counted once: on an iPhone, on an
    /// iPhone Duo's inner screen (whose interface orientation already counts its stored quarter)
    /// and on its cover, in every orientation, the window's turn, size, touches, bezel edges and
    /// saved frames are the API's screenshot's and inputs'. A Rotate shows at once the turn the
    /// API will read there; CarPlay's display never turns.
    ///
    /// The expected turns are written out (`expected`), not computed from the code under test:
    /// what `sim_api::upright_turn` answers for each screen with the device at each orientation,
    /// assuming the screen's `uiOrientation` is the device's orientation after its stored quarter
    /// (the Duo's inner screen; the device shots of #912, `duo-2-r1`/`duo-4-r3`, show it so).
    #[test]
    fn the_window_turns_a_live_screen_as_the_api_does() {
        use sim_core::form_factor::FormFactor;
        use sim_core::hid::Orientation;
        use sim_core::rotation::{Rotation, ios_upright};
        let iphone = "com.apple.CoreSimulator.SimDeviceType.iPhone-17";
        let duo = "com.apple.CoreSimulator.SimDeviceType.iPhone-Duo";
        use Rotation::{Deg0, Deg90, Deg180, Deg270};
        // Per screen, the API's turn with the device at portrait, landscape-right, upside down
        // and landscape-left (`Orientation::ALL`'s order), and the size shown at each.
        let (iw, ih) = sim_core::duo::INNER_PX;
        let (ow, oh) = sim_core::duo::OUTER_PX;
        let screens = [
            (iphone, Some(FormFactor::Phone), (1206, 2622), [Deg0, Deg90, Deg180, Deg270], [(1206, 2622), (2622, 1206)]),
            // The inner screen counts its stored quarter once, as `uiOrientation` already does.
            (duo, Some(FormFactor::Foldable), (iw, ih), [Deg90, Deg180, Deg270, Deg0], [(ih, iw), (iw, ih)]),
            (duo, Some(FormFactor::Foldable), (ow, oh), [Deg0, Deg90, Deg180, Deg270], [(ow, oh), (oh, ow)]),
        ];
        for (id, ff, raw, expected, shown_sizes) in screens {
            let stored = sim_core::duo::stored_turn(id, raw);
            for (i, o) in Orientation::ALL.into_iter().enumerate() {
                // What the screen reports (`uiOrientation`) with the device at `o`.
                let ui = Orientation::ALL[stored.then(o.rotation()).quarters() as usize];
                let api = ios_upright(id, ff, raw, Some(ui), || unreachable!("the screen says"));
                assert_eq!(api, expected[i], "{id} {raw:?} {o:?}: the API's turn");
                // The capture thread records it; the window shows the written-out turn and size.
                let shared = device::Shared::default();
                shared.follow_screen(Some(api), Some(raw), false);
                let turn = live_turn_of(Some(&shared));
                assert_eq!(turn, expected[i], "{id} {raw:?} {o:?}");
                assert_eq!(shared.size(), Some(shown_sizes[i % 2]), "{id} {raw:?} {o:?}");
                // A touch lands in the panel pixel the API's touch at the same upright point does
                // (the window's in whole pixels when turned; the API's keeps the fraction).
                let (sw, sh) = api.turned(raw);
                for p in [
                    (0.5, 0.5),
                    (f64::from(sw) - 0.5, 0.5),
                    (10.5, f64::from(sh) - 20.5),
                    (f64::from(sw / 2) + 0.5, f64::from(sh / 3) + 0.5),
                ] {
                    let (ax, ay) = api.upright_to_panel(p, raw);
                    let ((dx, dy), _) = live_point_of(turn, shared.panel_size(), (p.0 as f32, p.1 as f32), None);
                    assert_eq!((dx.floor(), dy.floor()), (ax.floor() as f32, ay.floor() as f32), "{id} {raw:?} {o:?} {p:?}");
                }
                // The home edge (the upright bottom) is the panel edge shown there.
                assert_eq!(
                    live_point_of(turn, Some(raw), (1.0, 1.0), Some(ScreenEdge::Bottom)).1,
                    Some(api.panel_edge(ScreenEdge::Bottom))
                );
                // A saved frame (⌘S) is the API's screenshot: the same turn of the same frame.
                let frame = sim_core::frame::Frame { width: 2, height: 3, rgba: (0..24).collect() };
                assert_eq!(sim_core::overlay::upright(frame.clone(), turn).rgba, sim_core::overlay::upright(frame, api).rgba);
                // A Rotate to `o` from anywhere shows the turn the API reads once the device is there
                // (an iPhone's interface stays put upside down: the turn shown stays).
                let from = Rotation::Deg270;
                let expected = if ff == Some(FormFactor::Phone) && o == Orientation::PortraitUpsideDown { from } else { api };
                assert_eq!(device::turn_at(id, ff, raw, o, from), expected, "{id} {raw:?} {o:?}");
                // A Duo's next Rotate turns on from the interface orientation the turn shown stands for.
                if id == duo {
                    assert_eq!(device::interface_of(id, raw, api), o, "{raw:?} {o:?}");
                }
                // CarPlay's display never turns, whatever the iPhone's orientation.
                shared.follow(Some(api), true);
                assert_eq!((live_turn_of(Some(&shared)), shared.size()), (Rotation::Deg0, Some(raw)), "CarPlay");
            }
        }
    }

    /// The main window's live turn itself (#903), not a formula re-derived beside it: the turn
    /// [`State::live_turn`] gives ([`live_turn_of`]) is the one the capture thread recorded by the
    /// API's rule (#912), for the demo scene's own devices. A landscape iPhone or iPad shows
    /// sideways if the orientation is dropped; a Duo's inner screen counts its stored quarter once,
    /// with the device's turn on top; CarPlay's display never turns.
    #[test]
    fn the_main_windows_live_turn_follows_the_devices_orientation() {
        use device::Shared;
        use sim_core::hid::Orientation::{LandscapeLeft, LandscapeRight, Portrait};
        let mut s = init();
        demo(&mut s);
        let shown = |s: &State, udid: &str, raw, o, carplay| {
            let d = s.devices.iter().find(|d| d.udid == udid).expect("a demo device");
            let shared = Shared::read_as(d, raw, o, carplay);
            (live_turn_of(Some(&shared)), shared.size(), s.carplay_shown_on(Some(&shared)))
        };
        let phone = (1206, 2622);
        assert_eq!(shown(&s, "A1", phone, LandscapeRight, false), (Rotation::Deg90, Some((2622, 1206)), false), "an iPhone");
        assert_eq!(shown(&s, "A1", phone, Portrait, false), (Rotation::Deg0, Some(phone), false));
        assert_eq!(live_turn_of(None), Rotation::Deg0, "no live device");
        // CarPlay's display, whatever the iPhone reads: upright.
        let car = (800, 480);
        assert_eq!(shown(&s, "A1", car, LandscapeRight, true), (Rotation::Deg0, Some(car), true), "CarPlay");
        // An iPad in landscape-left: three quarters, a landscape screen.
        let pad = (1668, 2420);
        assert_eq!(shown(&s, "D4", pad, LandscapeLeft, false), (Rotation::Deg270, Some((2420, 1668)), false), "an iPad");
        // A Duo's inner screen in landscape-right: its stored quarter, then the device's.
        duo_scene(&mut s);
        let inner = sim_core::duo::INNER_PX;
        assert_eq!(shown(&s, "H8", inner, LandscapeRight, false).0, Rotation::Deg180, "the Duo");
        assert_eq!(shown(&s, "H8", inner, Portrait, false).0, DUO_INNER_TURN);
        assert_eq!(shown(&s, "H8", inner, LandscapeRight, true).0, Rotation::Deg0, "the Duo's CarPlay");
    }

    /// One body through the whole fold (#154, owner 2026-11-29): stepping the hinge 0 → 180 → 0
    /// with the device's screen swapping at its boundary as a Duo's does, the scene draws the same
    /// body and mesh, frames it the same (no reframe, no camera flip), draws the angle asked for,
    /// and every screen face of a display that has been shown has a picture (live, or its last
    /// frame), for the iPhone Duo and the Pixel Fold alike.
    #[test]
    fn one_body_and_a_picture_on_every_face_through_the_whole_fold() {
        for (name, scene, outer, swap) in [
            ("iPhone Duo", duo_3d as fn(&mut State), (sim_core::duo::OUTER_PX, Rotation::Deg0), 85.0),
            ("Pixel Fold", fold_3d, ((237, 460), Rotation::Deg0), 30.0),
        ] {
            let mut rt = polled_runtime(scene);
            rt.frame(1.0 / 60.0);
            let inner = (rt.state.offline_size, rt.state.offline_turn);
            let first = scene::drawn(&rt.state).expect("drawn");
            let body = scene::body_for(&rt.state).expect("body");
            // The scene opened on the inner screen: that display has been shown.
            let mut kept = vec![scene::place(&body, rt.state.screen_size(), rt.state.screen_rotation()).expect("placed").display];
            let angles = (0..=36).map(|i| i as f32 * 5.0).chain((0..36).rev().map(|i| i as f32 * 5.0));
            for angle in angles {
                // The device shows its cover below the swap and its inner screen above.
                let ((w, h), turn) = if angle < swap { outer } else { inner };
                (rt.state.offline_size, rt.state.offline_turn) = ((w, h), turn);
                let range = rt.state.scene.hinge.track.as_ref().map(|k| k.range).expect("track");
                let profile = rt.state.scene.hinge.track.as_ref().map(|k| k.profile).expect("track");
                rt.state.scene.hinge.track = Some(scene::hinge::Track::new("x", range, profile, angle));
                rt.state.scene.hinge.track.as_mut().expect("track").device = rt.state.selected.clone().expect("selected");
                rt.frame(1.0 / 60.0);
                let (b, m, placement, hinge, back) = scene::drawn(&rt.state).expect("drawn");
                assert_eq!((b, m), (first.0, first.1), "{name} at {angle}: the same body and mesh");
                assert_eq!((placement.hinge, placement.quarters), (first.2.hinge, first.2.quarters), "{name} at {angle}: framed the same");
                assert!(!back, "{name} at {angle}: no camera flip");
                assert_eq!(hinge, scene::hinge::clamp(angle, range), "{name}: drawn at the angle");
                let live = scene::place(&body, rt.state.screen_size(), rt.state.screen_rotation()).expect("placed").display;
                if !kept.contains(&live) {
                    kept.push(live);
                }
                for s in &body.screens {
                    let source = scene::face_source(sim_body::body::Role::Screen(s.display), live, &kept);
                    assert_eq!(source, Some(s.display), "{name} at {angle}: the {:?} face shows its own frame", s.display);
                }
            }
        }
    }

    /// Both displays lit mid-fold (owner 2026-11-29): at 17°, 45° and 90° the cover and the inner
    /// faces each have a picture (their own frame, or the live one before theirs was ever shown)
    /// and are lit, on the Duo and the Pixel Fold, with the device on either screen.
    #[test]
    fn mid_fold_the_cover_and_the_inner_faces_are_both_lit() {
        use sim_body::body::{Display, Role};
        for id in ["iPhone-Duo", "pixel_fold"] {
            let body = sim_body::body::get(id).expect("body");
            let range = body.fold.expect("folds").hinge.range;
            let open = scene::hinge::opened(scene::hinge::profile(id), range);
            for angle in [17.0, 45.0, 90.0] {
                for live in [Display::Outer, Display::Inner] {
                    for kept in [vec![], vec![Display::Outer, Display::Inner]] {
                        for d in [Display::Outer, Display::Inner] {
                            assert!(scene::face_source(Role::Screen(d), live, &kept).is_some(), "{id} {angle}: {d:?} has a picture");
                            assert!(scene::hinge::face_light(d, angle, range, open) > 0.5, "{id} {angle}: {d:?} lit");
                        }
                    }
                }
            }
        }
    }

    /// Both screens on through a posture change (#896, owner 2026-11-29: "keep last known frame of
    /// the screen that was closed as the other one starts"). The iPhone Duo's screens go black
    /// for about 1.5 s while it changes posture: a lit frame, then black frames while the hinge
    /// sweeps (the face keeps the lit frame), then a lit frame (shown live). Outside a change a
    /// black screen is shown black, never frozen.
    #[test]
    fn a_duo_keeps_its_last_lit_frame_through_a_posture_changes_black_frames() {
        use scene::screen_hold::{HOLD_AFTER, Show};
        let mut rt = polled_runtime(duo_3d);
        let (w, h) = rt.state.pixels.size();
        let lit = rt.state.pixels.with_rgba(|_, _, px| px.to_vec()).expect("the scene's frame");
        let black = vec![0u8; lit.len()];
        // Lit long enough for the inner screen's frame to be kept.
        run_for(&mut rt, 1.0);
        assert_eq!(scene::held(&rt.state), Show::Live, "lit: live");
        // The toggle folds it: the hinge sweeps and the device's screens go black.
        press(&mut rt, "hinge-toggle");
        rt.state.pixels.set(w, h, black.clone());
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
            assert!(scene::hinge_angle(&rt.state).is_some());
            assert_eq!(scene::held(&rt.state), Show::Kept, "black mid-sweep: the last lit frame stays");
        }
        // Still black after the sweep landed, within the change's bound: still held.
        run_for(&mut rt, 2.0);
        assert_eq!(scene::held(&rt.state), Show::Kept, "the swap's black after the sweep");
        // The device lights a screen again: live.
        rt.state.pixels.set(w, h, lit.clone());
        rt.frame(1.0 / 60.0);
        assert_eq!(scene::held(&rt.state), Show::Live, "lit again: live");
        // Long after the change, a black screen (the screen off) shows black.
        run_for(&mut rt, HOLD_AFTER + 1.0);
        rt.state.pixels.set(w, h, black);
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
            assert_eq!(scene::held(&rt.state), Show::Live, "dark outside a change: shown dark");
        }
    }

    /// A posture change that never lights a screen again holds only until its bound.
    #[test]
    fn a_hold_ends_at_the_changes_bound() {
        use scene::screen_hold::{HOLD_AFTER, Show};
        let mut rt = polled_runtime(duo_3d);
        let (w, h) = rt.state.pixels.size();
        run_for(&mut rt, 1.0);
        press(&mut rt, "hinge-toggle");
        let sweep = rt.state.scene.hinge.track.as_ref().map(scene::hinge::Track::seconds).expect("track");
        rt.state.pixels.set(w, h, vec![0u8; (w * h * 4) as usize]);
        rt.frame(1.0 / 60.0);
        assert_eq!(scene::held(&rt.state), Show::Kept);
        run_for(&mut rt, sweep + HOLD_AFTER + 0.2);
        assert_eq!(scene::held(&rt.state), Show::Live, "past the bound: the black shows");
    }

    /// The hinge controls show only over a foldable in 3D, and the drawn body is the tracked one.
    #[test]
    fn the_hinge_controls_are_a_foldables_in_3d_only() {
        let mut flat = polled_runtime(duo_scene);
        flat.frame(1.0 / 60.0);
        assert!(flat.find("hinge-slider").is_none() && flat.state.scene.hinge.track.is_none(), "flat: none");
        let mut phone = polled_runtime(|s| {
            demo(s);
            s.scene.view3d = scene::Toggle { on: true, supported: true, ..scene::Toggle::default() };
        });
        phone.frame(1.0 / 60.0);
        assert!(phone.find("hinge-slider").is_none(), "a phone has no hinge");
        let mut duo = polled_runtime(duo_3d);
        duo.frame(1.0 / 60.0);
        assert!(duo.find("hinge-slider").is_some() && duo.find("hinge-toggle").is_some());
        // ⌘3 off: gone, and the track with it.
        duo.state.scene.view3d.on = false;
        duo.frame(1.0 / 60.0);
        assert!(duo.find("hinge-slider").is_none() && duo.state.scene.hinge.track.is_none());
    }

    /// The half-folded scenes rest where they say, by the same track.
    #[test]
    fn the_half_folded_scenes_rest_half_open() {
        for (scene, angle) in [(duo_half_scene as fn(&mut State), sim_core::duo::BOOK as f32), (foldable_half_scene, 100.0)] {
            let mut rt = polled_runtime(scene);
            rt.frame(1.0 / 60.0);
            assert_eq!(scene::hinge_angle(&rt.state), Some(angle));
            assert!(hinge_el(&rt, "hinge-angle").text.is_some_and(|t| t.ends_with("half-opened")));
        }
    }

    /// ⌘0 animates the 3D camera to face on: the window asks for frames only while it moves,
    /// then sleeps again. With the 3D view off the view keys are nobody's.
    #[test]
    fn view_keys_animate_the_3d_camera_and_then_the_window_sleeps() {
        let mut rt = polled_runtime(three_d);
        rt.on_key = Some(on_key);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.wake_deadline(), None, "a still 3D view sleeps");
        rt.key(cmd('0'));
        rt.frame(1.0 / 60.0);
        assert!(rt.state.scene.view3d.view.moving(), "face on animates");
        assert!(rt.wake_deadline().is_some(), "a running change asks for the next frame");
        run_for(&mut rt, 0.4);
        assert!(!rt.state.scene.view3d.view.moving());
        assert_eq!(rt.wake_deadline(), None, "landed: the window sleeps again");
        assert_eq!(rt.state.scene.view3d.view.camera_now(), scene::Camera::preset(scene::Preset::Face));
        // ⌘F turns the device over, ⌘2 moves the camera to the front view.
        rt.key(cmd('f'));
        rt.key(cmd('2'));
        run_for(&mut rt, 0.4);
        assert!(rt.state.scene.view3d.view.turn_now().flipped());
        assert_eq!(rt.state.scene.view3d.view.camera_now(), scene::Camera::preset(scene::Preset::Front));
        assert_eq!(rt.wake_deadline(), None);
        // Off, ⌘0 does nothing.
        rt.state.scene.view3d.on = false;
        rt.frame(1.0 / 60.0);
        rt.key(cmd('0'));
        rt.frame(1.0 / 60.0);
        assert!(rt.state.actions.is_empty() && !rt.state.scene.view3d.view.moving());
    }

    /// The toolbar has Face on and Flip while the 3D view shows, and a drag beside the device
    /// orbits the camera without touching it.
    #[test]
    fn the_3d_toolbar_and_a_drag_move_the_view() {
        let mut rt = polled_runtime(three_d);
        assert!(rt.find("face-on-button").is_some() && rt.find("flip-button").is_some());
        press(&mut rt, "flip-button");
        run_for(&mut rt, 0.4);
        assert!(rt.state.scene.view3d.view.turn_now().flipped());
        press(&mut rt, "face-on-button");
        run_for(&mut rt, 0.4);
        assert!(!rt.state.scene.view3d.view.turn_now().flipped());
        let before = rt.state.scene.view3d.view.camera_now();
        let ([x, y, w, h], _) = rt.presented("scene-3d").expect("the 3D slot is drawn");
        let (cx, cy) = (x + w / 2.0, y + h / 2.0);
        // From the slot's corner, beside the device.
        let (bx, by) = (x + 6.0, y + 6.0);
        rt.pointer_down(bx, by);
        rt.frame(1.0 / 60.0);
        rt.pointer_move(bx + 60.0, by);
        rt.frame(1.0 / 60.0);
        rt.pointer_move(bx + 120.0, by + 20.0);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(bx + 120.0, by + 20.0);
        rt.frame(1.0 / 60.0);
        let after = rt.state.scene.view3d.view.camera_now();
        assert!(after.yaw < before.yaw && after.pitch > before.pitch, "{before:?} -> {after:?}");
        assert!(rt.state.inputs.is_empty(), "no touch: {:?}", rt.state.inputs);
        assert_eq!(rt.wake_deadline(), None, "a drag asks for no wake");
        // A pinch over it zooms in.
        rt.magnify_event(rune::MagnifyEvent::new(0.5).at(cx, cy));
        rt.frame(1.0 / 60.0);
        assert!(rt.state.scene.view3d.view.camera_now().zoom > 0.5);
    }

    #[test]
    fn the_no_body_status_names_every_form_factor_now_that_each_has_a_body() {
        // No form factor lacks a body, so no scene can show the flat fallback; the status that a
        // future one would get lists them all.
        assert!(sim_core::form_factor::FormFactor::ALL.into_iter().all(sim_body::body::has_body));
        for name in ["phones", "tablets", "foldables", "watches", "TVs", "car head units", "XR headsets and glasses"] {
            assert!(scene::NO_BODY.contains(name), "{name}: {}", scene::NO_BODY.as_str());
        }
        let mut rt = polled_runtime(vision_pro_scene);
        rt.on_key = Some(on_key);
        rt.state.scene.view3d.supported = true;
        rt.key(cmd('3'));
        rt.frame(1.0 / 60.0);
        assert!(rt.state.scene.view3d.on);
        assert_ne!(rt.state.status.as_deref(), Some(scene::NO_BODY.as_str()), "a Vision Pro has a body");
        assert!(rt.find("scene-3d").is_some());
    }

    #[test]
    fn form_factor_scenes_show_their_device_in_3d_or_say_it_has_no_body() {
        use sim_core::platform::{AndroidOs, AppleOs, SubPlatform};
        type Scene = fn(&mut State);
        let cases: [(Scene, SubPlatform, (u32, u32)); 4] = [
            (auto_scene, SubPlatform::Android(AndroidOs::Automotive), (1024, 768)),
            (vision_pro_scene, SubPlatform::Apple(AppleOs::VisionOs), (1366, 1024)),
            (android_xr_scene, SubPlatform::Android(AndroidOs::Xr), (1280, 1279)),
            (glasses_scene, SubPlatform::Android(AndroidOs::Xr), (450, 450)),
        ];
        for (scene_fn, sub, size) in cases {
            let mut s = init();
            s.scene.view3d = scene::Toggle { on: true, supported: true, ..scene::Toggle::default() };
            scene_fn(&mut s);
            let d = s.selected_info().expect("a device is selected");
            let kind = d.kind().expect("a kind");
            assert_eq!((kind.sub_platform, s.offline_size), (sub, size), "{}", d.name);
            assert!(s.showing_screen(), "{}", d.name);
            // A body once its form factor has one; until then the flat screen and the reason.
            let body = scene::body_for(&s);
            assert_eq!(body.is_some(), sim_body::body::has_body(kind.form_factor), "{}", d.name);
            let status = if body.is_none() { Some(scene::NO_BODY.as_str()) } else { None };
            assert_eq!(s.status.as_deref(), status, "{}", d.name);
            if let Some(b) = body {
                let placed = scene::place(&b, size, sim_core::rotation::Rotation::Deg0).expect("placed");
                let screen = b.screen(placed.display).expect("the placed screen");
                // The frame lands on the body screen at its shape (either orientation), not a
                // fallback: a half-size scene (a headset's) is the same frame at half the pixels.
                let (px, size) = ((u64::from(screen.px.0), u64::from(screen.px.1)), (u64::from(size.0), u64::from(size.1)));
                assert!(px.0 * size.1 == px.1 * size.0 || px.0 * size.0 == px.1 * size.1, "{}: {px:?} vs {size:?}", d.name);
            }
        }
        // The glasses' body is built from the glasses' own screen, not the headset's.
        let mut s = init();
        glasses_scene(&mut s);
        let d = s.selected_info().expect("glasses");
        let tag = d.runtime_id.split(';').nth(2).expect("an image tag");
        let (w, h, _) = sim_core::form_factor::ANDROID_GLASSES_SCREEN;
        let p = d.kind().expect("a kind").image_profile(tag);
        assert_eq!((p.width, p.height), (w, h));
    }

    #[test]
    fn a_scenes_device_is_drawn_as_its_own_hardware() {
        // A device that isn't running here has no screen to check: its device type's row is its
        // body, so the demo's Pixels are Pixels, not generic slabs (#590).
        type Scene = fn(&mut State);
        let cases: [(Scene, &str); 8] = [
            (demo, "iPhone-17"),
            (android_scene, "pixel_9"),
            (pixel_pro_scene, "pixel_9_pro"),
            (iphone_pro_scene, "iPhone-17-Pro"),
            (tablet_scene, "pixel_tablet"),
            (foldable_scene, "pixel_fold"),
            (apple_watch_scene, "Apple-Watch-Series-10-46mm"),
            (watch_ultra_scene, "Apple-Watch-Ultra-3-49mm"),
        ];
        for (scene_fn, id) in cases {
            let mut s = init();
            s.scene.view3d = scene::Toggle { on: true, supported: true, ..scene::Toggle::default() };
            scene_fn(&mut s);
            let b = scene::body_for(&s).unwrap_or_else(|| panic!("{id}: a body"));
            assert_eq!(b.id, id);
            assert!(matches!(b.source, sim_body::body::Source::Published(_)), "{id}: a published row");
            // The scene's frame goes on the row's front screen, upright.
            let placed = scene::place(&b, s.screen_size(), sim_core::rotation::Rotation::Deg0).expect("placed");
            assert_eq!((placed.face, placed.quarters), (sim_core::screen_spec::Face::Front, 0), "{id}");
        }
        // An AVD with a hardware definition the table doesn't list still gets a generic body.
        let mut s = init();
        watch_scene(&mut s);
        assert!(matches!(scene::body_for(&s).expect("a watch").source, sim_body::body::Source::Generic(_)));
    }

    fn text_of(rt: &Runtime<State>, key: &str) -> String {
        let e = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("{key} rendered"));
        e.text.or(e.label).unwrap_or_default()
    }

    #[test]
    fn devices_and_title_carry_platform_labels() {
        let rt = runtime(demo);
        assert_eq!(text_of(&rt, "device-platform:A1"), "iOS");
        assert_eq!(text_of(&rt, "device-platform:D4"), "iPadOS");
        assert_eq!(text_of(&rt, "device-platform:E5"), "watchOS");
        assert_eq!(text_of(&rt, "device-title"), "iPhone 17");
        assert_eq!(
            device_menu::details(&rt.state).as_deref(),
            Some("iPhone 17 · iOS · Phone · Booted"),
            "the details are the title's tooltip"
        );
        let row = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("device-row:D4")).and_then(|e| e.label);
        assert_eq!(row.as_deref(), Some("iPad Pro 11-inch (M4), iPadOS · Tablet"));
    }

    #[test]
    fn the_device_list_groups_platforms() {
        let rt = runtime(demo);
        assert_eq!(text_of(&rt, "platform-ios"), "iOS");
        assert_eq!(text_of(&rt, "platform-android"), "Android");
        assert_eq!(text_of(&rt, "device-platform:F6"), "tvOS");
        assert_eq!(text_of(&rt, "device-platform:G7"), "visionOS");
        assert_eq!(text_of(&rt, "device-platform:pixel_9"), "Android");
        assert_eq!(text_of(&rt, "device-platform:wear_round"), "Wear OS");
        assert_eq!(text_of(&rt, "device-platform:google_tv"), "Android TV");
        assert_eq!(text_of(&rt, "device-platform:automotive"), "Android Automotive");
    }

    #[test]
    fn android_devices_get_android_controls_and_their_console() {
        let mut rt = runtime(android_scene);
        assert_eq!(text_of(&rt, "device-title"), "pixel_9");
        assert_eq!(
            device_menu::details(&rt.state).as_deref(),
            Some("pixel_9 · Android · Phone · Booted"),
            "the details are the title's tooltip"
        );
        for key in ["back-button", "home-button", "recents-button", "lock-button", "rotate-button", "android-tools-pane", "log-0", "log-3"]
        {
            assert!(rt.find(key).is_some(), "{key} rendered");
        }
        for key in ["appearance-button", "ios-tools", "fold-half", "crown-up"] {
            assert!(rt.find(key).is_none(), "{key} is iOS- or form-factor-specific");
        }
        press(&mut rt, "back-button");
        press(&mut rt, "rotate-button");
        assert_eq!(rt.state.actions, vec![Action::Button(Button::Back), Action::Rotate]);
    }

    #[test]
    fn form_factors_get_their_own_controls() {
        let mut rt = runtime(foldable_scene);
        press(&mut rt, "fold-half");
        assert_eq!(rt.state.actions, vec![Action::Fold(Posture::HalfOpened)]);
        let mut rt = runtime(watch_scene);
        assert!(rt.find("recents-button").is_none());
        press(&mut rt, "crown-down");
        assert_eq!(rt.state.actions, vec![Action::Rotary(1)]);
        let mut rt = runtime(tv_scene);
        assert!(rt.find("rotate-button").is_none());
        press(&mut rt, "dpad-select");
        assert_eq!(rt.state.actions, vec![Action::Button(Button::DpadCenter)]);
        // Apple's: the crown and side button on a watch, the Siri Remote on a TV.
        let mut rt = runtime(apple_watch_scene);
        assert_eq!(text_of(&rt, "device-title"), "Apple Watch Series 10 (46mm)");
        assert_eq!(
            device_menu::details(&rt.state).as_deref(),
            Some("Apple Watch Series 10 (46mm) · watchOS · Watch · Booted"),
            "the details are the title's tooltip"
        );
        assert!(rt.find("lock-button").is_none() && rt.find("rotate-button").is_none());
        press(&mut rt, "crown-up");
        press(&mut rt, "side-button");
        assert_eq!(rt.state.actions, vec![Action::Rotary(-1), Action::Button(Button::Side)]);
        let mut rt = runtime(apple_tv_scene);
        press(&mut rt, "back-button");
        press(&mut rt, "dpad-left");
        assert_eq!(rt.state.actions, vec![Action::Button(Button::Menu), Action::Button(Button::DpadLeft)]);
    }

    #[test]
    fn round_watches_get_a_round_screen() {
        let rt = runtime(watch_scene);
        let ([_, _, w, h], _) = rt.presented("device-screen").expect("screen drawn");
        assert!((w - h).abs() < 1.0, "a square box for a round screen: {w}x{h}");
        assert_eq!(rt.state.shape, Shape::Round);
        assert!(view::screen_radius(Shape::Round, w) >= w / 2.0);
        assert!(view::screen_radius(Shape::Rounded, w) < w / 4.0);
    }

    /// The body a state draws, as a pointer: two states pick the same row or the same nothing.
    fn body_ptr(s: &State) -> Option<*const sim_body::body::Body> {
        scene::body_for(s).as_ref().map(Arc::as_ptr)
    }

    /// The headless `carplay` scene: an iPhone on iOS 26 with its CarPlay display on, shown in
    /// the iPhone's place at the car display's 800x480, with the toggle to turn it off.
    #[test]
    fn the_carplay_scene_shows_the_car_display_in_the_iphones_place() {
        let rt = runtime(carplay_scene);
        assert_eq!(text_of(&rt, "device-title"), "iPhone 17");
        assert_eq!(
            device_menu::details(&rt.state).as_deref(),
            Some("iPhone 17 · iOS · Phone · Booted"),
            "the details are the title's tooltip"
        );
        assert!(rt.state.carplay_shown());
        assert_eq!(rt.state.screen_size(), (sim_core::carplay::WIDTH, sim_core::carplay::HEIGHT));
        let ([_, _, w, h], _) = rt.presented("device-screen").expect("screen drawn");
        assert!((w / h - 800.0 / 480.0).abs() < 0.01, "the car display's shape: {w}x{h}");
        assert!(rt.find("carplay-button").is_some());
        // An iPhone on iOS 27 has the toggle too: CarPlay renders there through a shim (#831).
        let rt = runtime(|s| {
            demo(s);
            s.selected = Some("C3".into());
        });
        assert!(rt.find("home-button").is_some() && rt.find("carplay-button").is_some());
    }

    /// While the CarPlay display shows, the 3D view draws the car head unit's body
    /// (`CarPlay-800x480`), not the iPhone's; with no such body (#503) it stays flat and says so.
    #[test]
    fn body_selection_picks_the_carplay_body_while_the_display_shows() {
        let iphone = runtime(demo);
        let carplay = runtime(carplay_scene);
        assert!(body_ptr(&iphone.state).is_some(), "the iPhone has a body");
        assert_eq!(body_ptr(&carplay.state), sim_body::body::get(scene::CARPLAY_BODY).as_ref().map(Arc::as_ptr));
        assert_ne!(body_ptr(&carplay.state), body_ptr(&iphone.state), "never the iPhone's body on the car display");
        let mut rt = polled_runtime(carplay_scene);
        rt.on_key = Some(on_key);
        rt.state.scene.view3d.supported = true;
        rt.key(cmd('3'));
        rt.frame(1.0 / 60.0);
        assert!(rt.state.scene.view3d.on);
        if sim_body::body::get(scene::CARPLAY_BODY).is_none() {
            assert_eq!(rt.state.status.as_deref(), Some(scene::NO_BODY.as_str()));
            assert!(rt.find("scene-3d").is_none(), "no head unit body yet: flat");
            assert!(rt.find("device-screen").is_some());
        } else {
            assert!(rt.find("scene-3d").is_some(), "the head unit is drawn");
        }
    }

    /// A drag on the CarPlay view lands at CarPlay's pixels (the 800x480 car display, not the
    /// iPhone's screen); the live device normalizes them by that size for `carplay_touch`.
    #[test]
    fn touches_on_the_carplay_view_map_to_carplay_pixels() {
        let mut rt = runtime(carplay_scene);
        let ([x, y, w, h], _) = rt.presented("device-screen").expect("screen drawn");
        rt.pointer_down(x + w * 0.25, y + h * 0.75);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(x + w * 0.25, y + h * 0.75);
        rt.frame(1.0 / 60.0);
        let near = |a: f32, b: f32| (a - b).abs() < 2.0;
        assert!(
            matches!(rt.state.inputs.first(), Some(Input::Down(px, py)) if near(*px, 200.0) && near(*py, 360.0)),
            "{:?}",
            rt.state.inputs
        );
        assert!(matches!(rt.state.inputs.last(), Some(Input::Up(..))), "{:?}", rt.state.inputs);
    }

    /// The toggle turns the CarPlay display off: the iPhone's own screen, its size and its body
    /// come back; on again shows the car display.
    #[test]
    fn toggling_carplay_off_returns_to_the_iphone_screen() {
        let iphone = runtime(demo);
        let mut rt = polled_runtime(carplay_scene);
        press(&mut rt, "carplay-button");
        run_for(&mut rt, 0.5);
        assert!(!rt.state.carplay_shown());
        assert_eq!(rt.state.screen_size(), iphone.state.screen_size());
        assert_eq!(body_ptr(&rt.state), body_ptr(&iphone.state));
        let ([_, _, w, h], _) = rt.presented("device-screen").expect("screen drawn");
        assert!(h > w, "the iPhone's portrait screen again: {w}x{h}");
        press(&mut rt, "carplay-button");
        rt.frame(1.0 / 60.0);
        assert!(rt.state.carplay_shown());
        assert_eq!(rt.state.screen_size(), (800, 480));
    }

    /// The headless `android-car` scene: a Pixel 9 with the Android Auto head unit in the phone's
    /// place at the DHU's 1280x720, the car button to turn it off, and the phone back when it is.
    #[test]
    fn the_android_car_scene_shows_the_head_unit_in_the_phones_place() {
        let phone = runtime(android_scene);
        let mut rt = polled_runtime(android_car_scene);
        assert!(rt.find("car-button").is_some());
        assert_eq!(rt.state.screen_size(), car::DEFAULT_SIZE);
        let ([_, _, w, h], _) = rt.presented("device-screen").expect("screen drawn");
        assert!((w / h - 1280.0 / 720.0).abs() < 0.01, "the head unit's shape: {w}x{h}");
        press(&mut rt, "car-button");
        run_for(&mut rt, 0.5);
        assert_eq!(rt.state.screen_size(), phone.state.screen_size(), "the phone again");
        let ([_, _, w, h], _) = rt.presented("device-screen").expect("screen drawn");
        assert!(h > w, "the phone's portrait screen: {w}x{h}");
        press(&mut rt, "car-button");
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.screen_size(), car::DEFAULT_SIZE);
    }

    /// A head unit that exited puts the phone back and says so.
    #[test]
    fn an_exited_head_unit_returns_to_the_phone() {
        let mut rt = polled_runtime(android_car_scene);
        rt.state.car.end_for_test();
        run_for(&mut rt, 0.2);
        assert_eq!(rt.state.screen_size(), (360, 800));
        assert_eq!(rt.state.status.as_deref(), Some("The Android Auto head unit exited"));
    }

    /// What the fake API's calls asked for, in order: `(method, device)`.
    static API_CALLS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

    /// An API that answers every call at once and records it: no device or service is reached.
    fn fake_api(_: &mut sim_api::Session, method: &str, params: &serde_json::Value) -> Result<serde_json::Value, String> {
        let device = params["device"].as_str().unwrap_or_default().to_owned();
        API_CALLS.lock().unwrap_or_else(|e| e.into_inner()).push((method.to_owned(), device));
        Ok(serde_json::Value::Null)
    }

    /// The Android Auto button's API calls: `car_start` to turn on, `car_stop` to turn off, and no
    /// `car_start` (it would refuse) for a head unit already running.
    #[test]
    fn the_car_job_starts_attaches_and_stops() {
        static CAR_CALLS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
        fn car_api(_: &mut sim_api::Session, method: &str, params: &serde_json::Value) -> Result<serde_json::Value, String> {
            CAR_CALLS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((method.to_owned(), params["device"].as_str().unwrap_or_default().to_owned()));
            Ok(serde_json::Value::Null)
        }
        let calls = || CAR_CALLS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        car_job(car_api, "pixel_9", true, || false).expect("start");
        car_job(car_api, "pixel_9", true, || true).expect("attach");
        car_job(car_api, "pixel_9", false, || panic!("off never asks")).expect("stop");
        assert_eq!(calls(), [("car_start".to_string(), "pixel_9".to_string()), ("car_stop".to_string(), "pixel_9".to_string())]);
    }

    /// A start that lands after the window left its device, or after the button turned it off,
    /// shows nothing and ends its poller.
    #[test]
    fn a_start_that_lost_its_device_shows_nothing() {
        let slot = car::Slot::default();
        let make = |u: &str| car::Car::synthetic(u, (800, 480), vec![0; 800 * 480 * 4]);
        let g = slot.begin("pixel_9");
        slot.keep_for("pixel_fold");
        assert!(!slot.show_started(g, make("pixel_9")), "the window moved to another device");
        assert!(!slot.shows("pixel_9"));
        let g = slot.begin("pixel_9");
        slot.keep_for("pixel_9");
        assert!(slot.show_started(g, make("pixel_9")), "the same device keeps its start");
        let g = slot.begin("pixel_9");
        slot.clear();
        assert!(!slot.show_started(g, make("pixel_9")), "turned off meanwhile");
        assert!(!slot.shows("pixel_9"));
    }

    /// #251: an Android Home or Lock whose key can't reach the emulator's display socket says so
    /// on the status line ("home failed: ..."); one that reaches it shows nothing.
    #[test]
    #[cfg(unix)]
    fn a_failed_android_home_or_lock_shows_on_the_status_line() {
        let connect = |s: &mut State, dir: &std::path::Path| {
            s.offline = false;
            s.offline_screen = false;
            let console =
                work::Worker::start("test-console", android::lookup(sim_android::Android::default(), "pixel_9".into()), s.outbox.clone());
            s.screen = Some(android::Screen::connect("pixel_9", dir.to_path_buf(), 1080, console).expect("connect"));
        };
        for (button, name) in [(Button::Home, "home"), (Button::Lock, "lock")] {
            // The pin: a display socket that takes the key leaves the status line alone.
            let (dir, lines) = recording_display(&format!("ok-{name}"));
            let mut rt = polled_runtime(android_car_scene);
            rt.update(|s, _| connect(s, &dir));
            rt.frame(1.0 / 60.0);
            rt.update(|s, tx| {
                s.car.clear();
                s.status = None;
                press_button(s, button, 0.0, tx);
                assert_eq!(s.status, None, "{name}");
            });
            let _ = lines;
            let _ = std::fs::remove_dir_all(&dir);

            // The emulator end gone: the press fails and says which control.
            let dir = std::path::PathBuf::from("/tmp").join(format!("rs-main-dead-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("simee")).expect("dir");
            let listener = std::os::unix::net::UnixListener::bind(sim_android::display::socket(&dir)).expect("bind");
            let mut rt = polled_runtime(android_car_scene);
            rt.update(|s, _| connect(s, &dir));
            let (conn, _) = listener.accept().expect("accept");
            drop((conn, listener));
            rt.update(|s, tx| {
                s.car.clear();
                for _ in 0..200 {
                    press_button(s, button, 0.0, tx);
                    if s.status.is_some() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                let status = s.status.clone().unwrap_or_default();
                assert!(status.starts_with(&format!("{name} failed: ")), "{name}: {status:?}");
            });
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// #1969: while the head unit shows, home, lock and ⌘V never reach the hidden phone (no key
    /// line on its display socket, no paste), and each says why; with it off they do.
    #[test]
    #[cfg(unix)]
    fn home_lock_and_paste_do_not_reach_the_phone_under_the_head_unit() {
        let (dir, lines) = recording_display("car-drops");
        let mut rt = polled_runtime(android_car_scene);
        rt.update(|s, _| {
            s.offline = false;
            s.offline_screen = false;
            let console =
                work::Worker::start("test-console", android::lookup(sim_android::Android::default(), "pixel_9".into()), s.outbox.clone());
            s.screen = Some(android::Screen::connect("pixel_9", dir.clone(), 1080, console).expect("connect"));
        });
        rt.frame(1.0 / 60.0);
        let keys = || lines.lock().expect("lines").iter().filter(|l| l.starts_with("key ")).count();
        rt.update(|s, tx| {
            for b in [Button::Home, Button::Lock] {
                s.status = None;
                press_button(s, b, 0.0, tx);
                assert_eq!(s.status.as_deref(), Some(HEAD_UNIT_SHOWS));
            }
            s.status = None;
            // Over the cap, a paste that reached the phone would say so instead.
            android_paste(s, &"x".repeat(sim_core::paste::MAX_TYPE_CHARS + 1));
            assert_eq!(s.status.as_deref(), Some(HEAD_UNIT_SHOWS));
        });
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(keys(), 0, "{:?}", lines.lock().expect("lines"));
        rt.update(|s, tx| {
            s.car.clear();
            press_button(s, Button::Home, 0.0, tx);
        });
        let start = std::time::Instant::now();
        while keys() == 0 {
            assert!(start.elapsed() < Duration::from_secs(5), "home reaches the phone with the head unit off");
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// #1969: the car button runs `car_start` through the device's job and shows the head unit; a
    /// press while a start is in flight cancels it (no second start), and its landing shows nothing.
    #[test]
    fn the_car_button_starts_through_the_job_and_a_second_press_cancels() {
        static CALLS: Mutex<Vec<String>> = Mutex::new(Vec::new());
        fn api(_: &mut sim_api::Session, method: &str, _: &serde_json::Value) -> Result<serde_json::Value, String> {
            CALLS.lock().unwrap_or_else(|e| e.into_inner()).push(method.to_owned());
            Ok(serde_json::Value::Null)
        }
        let calls = || CALLS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut s = init();
        s.api = api;
        s.offline = false;
        s.selected = Some("pixel_9".into());
        s.android_backend = Some(sim_android::Android::default());
        toggle_car(&mut s);
        assert_eq!(s.jobs.label("pixel_9"), Some("Starting Android Auto…"));
        finish_jobs(&mut s);
        assert_eq!(calls(), ["car_start"]);
        assert!(s.car.shows("pixel_9"), "the head unit shows in the phone's place");
        // A start in flight (begun, not landed): the next press cancels it and starts nothing.
        s.car.clear();
        let g = s.car.begin("pixel_9");
        toggle_car(&mut s);
        assert!(!s.jobs.any() && !s.car.starting("pixel_9"));
        assert_eq!(s.status.as_deref(), Some("Android Auto start cancelled"));
        assert!(!s.car.show_started(g, car::Car::synthetic("pixel_9", (8, 8), vec![0; 256])), "its landing shows nothing");
        assert_eq!(calls(), ["car_start"], "no second start");
    }

    /// #1976: while the head unit shows, rotate and a foldable's Fold buttons never reach the
    /// hidden phone and say why; with it off they go to the phone again.
    #[test]
    #[cfg(unix)]
    fn rotate_and_fold_do_not_reach_the_phone_under_the_head_unit() {
        let (dir, _lines) = recording_display("car-rotate");
        let mut rt = polled_runtime(android_car_scene);
        rt.update(|s, _| {
            s.offline = false;
            s.offline_screen = false;
            let console =
                work::Worker::start("test-console", android::lookup(sim_android::Android::default(), "pixel_9".into()), s.outbox.clone());
            s.screen = Some(android::Screen::connect("pixel_9", dir.clone(), 1080, console).expect("connect"));
        });
        rt.frame(1.0 / 60.0);
        rt.update(|s, tx| {
            for action in [Action::Rotate, Action::Fold(Posture::Closed), Action::Fold(Posture::HalfOpened)] {
                s.status = None;
                s.actions.push(action.clone());
                poll(s, 0.0, tx);
                assert_eq!(s.status.as_deref(), Some(HEAD_UNIT_SHOWS), "{action:?}");
            }
            s.car.clear();
            s.status = None;
            assert!(!head_unit_hides_phone(s) && s.status.is_none(), "the phone takes rotate and fold again");
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    /// #1976: press, cancel, then press again while the cancelled start's job still runs: the
    /// third press is refused and leaves no start wanted, so the press after the job lands starts
    /// a head unit (not another "cancelled").
    #[test]
    fn a_press_refused_while_a_cancelled_start_runs_leaves_no_stale_start() {
        static HOLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
        static STARTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        fn api(_: &mut sim_api::Session, method: &str, _: &serde_json::Value) -> Result<serde_json::Value, String> {
            if method == "car_start" {
                STARTS.fetch_add(1, Ordering::SeqCst);
                let start = std::time::Instant::now();
                while HOLD.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(5) {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            Ok(serde_json::Value::Null)
        }
        let mut s = init();
        s.api = api;
        s.offline = false;
        s.selected = Some("pixel_9".into());
        s.android_backend = Some(sim_android::Android::default());
        toggle_car(&mut s);
        assert!(s.car.starting("pixel_9"));
        let start = std::time::Instant::now();
        while STARTS.load(Ordering::SeqCst) == 0 {
            assert!(start.elapsed() < Duration::from_secs(5), "the first start reached car_start");
            std::thread::sleep(Duration::from_millis(1));
        }
        toggle_car(&mut s);
        assert_eq!(s.status.as_deref(), Some("Android Auto start cancelled"));
        toggle_car(&mut s);
        assert_eq!(s.status.as_deref(), Some("Wait for Starting Android Auto… to finish"));
        assert!(!s.car.starting("pixel_9"), "a refused press wants no start");
        HOLD.store(false, Ordering::SeqCst);
        finish_jobs(&mut s);
        assert!(!s.car.shows("pixel_9"), "the cancelled start shows nothing");
        s.status = None;
        toggle_car(&mut s);
        assert_eq!(s.jobs.label("pixel_9"), Some("Starting Android Auto…"), "the next press starts");
        finish_jobs(&mut s);
        assert!(s.car.shows("pixel_9"), "and shows the head unit");
        assert_eq!(STARTS.load(Ordering::SeqCst), 2);
    }

    /// #1984: a start whose `car_start` fails shows the error and leaves no start wanted, so the
    /// next press starts a head unit (not "cancelled").
    #[test]
    fn a_failed_start_shows_its_error_and_the_next_press_starts_again() {
        static FAIL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
        static STARTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        fn api(_: &mut sim_api::Session, method: &str, _: &serde_json::Value) -> Result<serde_json::Value, String> {
            if method == "car_start" {
                STARTS.fetch_add(1, Ordering::SeqCst);
                if FAIL.load(Ordering::SeqCst) {
                    return Err("the head unit did not start".into());
                }
            }
            Ok(serde_json::Value::Null)
        }
        let mut s = init();
        s.api = api;
        s.offline = false;
        s.selected = Some("pixel_9".into());
        s.android_backend = Some(sim_android::Android::default());
        toggle_car(&mut s);
        finish_jobs(&mut s);
        assert!(s.status.as_deref().is_some_and(|m| m.ends_with("the head unit did not start")), "{:?}", s.status);
        assert!(!s.car.starting("pixel_9") && !s.car.shows("pixel_9"), "the failed start wants nothing");
        FAIL.store(false, Ordering::SeqCst);
        s.status = None;
        toggle_car(&mut s);
        assert_eq!(s.jobs.label("pixel_9"), Some("Starting Android Auto…"), "the next press starts");
        finish_jobs(&mut s);
        assert!(s.car.shows("pixel_9"), "and shows the head unit");
        assert_eq!(STARTS.load(Ordering::SeqCst), 2);
    }

    /// A click on the head unit lands at its pixels, and the press and release is its `tap`.
    #[test]
    fn a_click_on_the_head_unit_is_a_tap_at_its_pixels() {
        let mut rt = runtime(android_car_scene);
        let ([x, y, w, h], _) = rt.presented("device-screen").expect("screen drawn");
        rt.pointer_down(x + w * 0.25, y + h * 0.5);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(x + w * 0.25, y + h * 0.5);
        rt.frame(1.0 / 60.0);
        let near = |a: f32, b: f32| (a - b).abs() < 2.0;
        let inputs = rt.state.inputs.clone();
        assert!(matches!(inputs.first(), Some(Input::Down(px, py)) if near(*px, 320.0) && near(*py, 360.0)), "{inputs:?}");
        let (Some(Input::Down(dx, dy)), Some(Input::Up(ux, uy))) = (inputs.first(), inputs.last()) else { panic!("{inputs:?}") };
        let slot = &rt.state.car;
        assert!(slot.touch(*dx, *dy, Phase::Down).is_none());
        assert!(matches!(slot.touch(*ux, *uy, Phase::Up), Some(sim_android::dhu::Command::Tap { x: 320, y: 360 })));
    }

    /// A Duo fold while that device's CarPlay attaches waits: the attach holds the device's job
    /// until its call returns, so a second job can't start beside it. Another device folds, by
    /// the API's `fold` (a stand-in here, so no service is called).
    #[test]
    fn a_fold_waits_for_the_job_on_its_device() {
        let mut s = init();
        s.api = fake_api;
        let (release, gate) = std::sync::mpsc::channel::<()>();
        assert!(s.run_job("duo", "Attaching CarPlay…", move || gate.recv().map_err(|e| e.to_string())));
        apple_fold(&mut s, "duo".into(), Posture::Closed);
        assert_eq!(s.jobs.label("duo"), Some("Attaching CarPlay…"), "the attach keeps the device");
        assert_eq!(s.status.as_deref(), Some("Wait for Attaching CarPlay… to finish"));
        apple_fold(&mut s, "other-duo".into(), Posture::Closed);
        assert_eq!(s.jobs.label("other-duo"), Some("Folding…"), "another device's fold runs");
        release.send(()).expect("release");
        finish_jobs(&mut s);
        let calls = API_CALLS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(calls, [("fold".to_string(), "other-duo".to_string())], "only the other device folded");
        assert_eq!(s.status.as_deref(), Some("Wait for Attaching CarPlay… to finish"), "and it failed nothing");
    }

    /// Polls until every job has finished and reported.
    fn finish_jobs(s: &mut State) {
        let start = std::time::Instant::now();
        while s.jobs.any() {
            for done in s.jobs.finished() {
                if let Err(e) = done.result {
                    s.status = Some(format!("{}: {e}", s.device_name(&done.udid)));
                }
            }
            assert!(start.elapsed() < Duration::from_secs(5), "the jobs finished");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Boots that wait for their device's gate: `release(udid, result)` ends one. The booted
    /// devices are recorded in the order they were asked for.
    type Gate = (String, std::sync::mpsc::Sender<Result<(), String>>);

    #[derive(Clone, Default)]
    struct FakeBoots {
        gates: Arc<Mutex<Vec<Gate>>>,
        booted: Arc<Mutex<Vec<String>>>,
    }

    impl FakeBoots {
        fn booter(&self) -> jobs::Booter {
            let me = self.clone();
            Arc::new(move |info: &DeviceInfo| -> Option<jobs::Work> {
                let (tx, rx) = std::sync::mpsc::channel();
                me.gates.lock().expect("gates").push((info.udid.clone(), tx));
                me.booted.lock().expect("booted").push(info.udid.clone());
                Some(Box::new(move || rx.recv().unwrap_or(Ok(()))))
            })
        }

        fn release(&self, udid: &str, result: Result<(), String>) {
            let gates = self.gates.lock().expect("gates");
            let (_, tx) = gates.iter().find(|(u, _)| u == udid).expect("a boot of it");
            tx.send(result).expect("release");
        }

        fn booted(&self) -> Vec<String> {
            self.booted.lock().expect("booted").clone()
        }
    }

    fn admit(_: &mut sim_api::Session, _: &str, _: &serde_json::Value) -> Result<serde_json::Value, String> {
        Ok(serde_json::json!({"verdict": "admit"}))
    }

    fn hold(_: &mut sim_api::Session, _: &str, p: &serde_json::Value) -> Result<serde_json::Value, String> {
        let n = p["count"].as_u64().unwrap_or(1) as usize;
        Ok(admission::demo_answer("hold", n, 0, (62.0, 91.0), &["memory: used 91% > 85%"]))
    }

    /// The demo list, polled as the app runs, with boots that wait for the test and an
    /// admission check that admits.
    /// 970 points tall: the boots press the demo list's last rows, which must sit above the left
    /// pane's bottom group (Resources, Tooling, Recordings, Camera sources, API; #1372).
    fn booting_runtime(boots: &FakeBoots, call: admission::Call) -> Runtime<State> {
        let mut s = init();
        demo(&mut s);
        let mut rt = Runtime::new(s, view::view, (1340.0, 970.0), Env::new(true, 2.0));
        rt.frame(0.0);
        rt.poll = Some(poll);
        rt.state.offline_screen = false;
        rt.state.booter = Some(boots.booter());
        rt.state.admission = admission::Gate::with_call(call);
        rt
    }

    /// Runs frames until `what` holds.
    fn until(rt: &mut Runtime<State>, what: &str, f: impl Fn(&Runtime<State>) -> bool) {
        let start = std::time::Instant::now();
        while !f(rt) {
            assert!(start.elapsed() < Duration::from_secs(5), "{what}");
            std::thread::sleep(Duration::from_millis(2));
            rt.frame(1.0 / 60.0);
        }
    }

    fn shown(rt: &Runtime<State>, key: &str) -> Option<String> {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.text.clone())
    }

    /// #558: booting device A and then selecting shut-down device B shows B as Shutdown, with
    /// no booting stage and its own Boot button; the sidebar counts A's boot. Selecting A shows
    /// its boot. A's failure names A.
    #[test]
    fn another_devices_boot_is_not_the_selected_devices() {
        let boots = FakeBoots::default();
        let mut rt = booting_runtime(&boots, admit);
        press(&mut rt, "device-row:B2"); // iPhone 17 Pro Max, shut down: one click boots it
        assert_eq!(boots.booted(), ["B2"]);
        assert_eq!(rt.state.selected.as_deref(), Some("B2"));
        assert_eq!(shown(&rt, "busy").as_deref(), Some("Booting…"));
        assert!(rt.find("boot-button").is_none());
        assert!(rt.find("window-busy").is_none(), "the shown device's boot isn't counted beside Refresh");
        // B: another shut-down device, selected only.
        let (x, y) = rt.find("device-row:D4").expect("iPad row");
        rt.physical_input(rune::PhysicalInput::Modifiers(rune::Mods { alt: true, ..rune::Mods::default() }));
        rt.frame(1.0 / 60.0);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        rt.physical_input(rune::PhysicalInput::Modifiers(rune::Mods::default()));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.selected.as_deref(), Some("D4"));
        glide(&mut rt);
        assert_eq!(boots.booted(), ["B2"], "⌥-click selected without booting");
        let details = device_menu::details(&rt.state);
        assert!(details.as_deref().is_some_and(|t| t.ends_with("· Shutdown")), "{details:?}");
        assert!(rt.find("busy").is_none(), "no booting indicator on D4");
        assert!(rt.find("boot-button").is_some(), "D4 can be booted");
        assert!(rt.find("placeholder").is_some());
        assert!(rt.elements().iter().all(|e| e.text.as_deref() != Some("Waiting for the device to finish booting…")), "no booting stage");
        assert_eq!(shown(&rt, "window-busy").as_deref(), Some("1 device booting"));
        // Back on A: its boot shows.
        let (x, y) = rt.find("device-row:B2").expect("B2 row");
        rt.physical_input(rune::PhysicalInput::Modifiers(rune::Mods { alt: true, ..rune::Mods::default() }));
        rt.frame(1.0 / 60.0);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        rt.physical_input(rune::PhysicalInput::Modifiers(rune::Mods::default()));
        rt.frame(1.0 / 60.0);
        assert_eq!(shown(&rt, "busy").as_deref(), Some("Booting…"));
        assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Waiting for the device to finish booting…")));
        boots.release("B2", Err("no display".into()));
        until(&mut rt, "B2's boot reported", |rt| !rt.state.jobs.any());
        assert_eq!(rt.state.status.as_deref(), Some("iPhone 17 Pro Max: no display"));
        assert!(rt.find("busy").is_none());
    }

    /// Two boots at once: each finishes and reports on its own, and the stage follows the one
    /// selected.
    #[test]
    fn two_concurrent_boots_finish_and_report_on_their_own() {
        let boots = FakeBoots::default();
        let mut rt = booting_runtime(&boots, admit);
        press(&mut rt, "device-row:B2"); // B2
        // The list's last rows sit under its bottom group until scrolled to, as a user would.
        rt.update(|_, tx| tx.scroll_into_view("device-row:pixel_fold".to_owned()));
        glide(&mut rt);
        press(&mut rt, "device-row:pixel_fold"); // pixel_fold
        assert_eq!(boots.booted(), ["B2", "pixel_fold"]);
        assert!(rt.state.jobs.booting("B2") && rt.state.jobs.booting("pixel_fold"));
        assert_eq!(shown(&rt, "window-busy").as_deref(), Some("1 device booting"));
        // Both rows sit under "Booted" while they boot.
        let order = list::order(&rt.state);
        assert_eq!(&order[..4], [8, 1, 0, 7], "pixel_fold and B2, the last focused, then iPhone 17, pixel_9");
        boots.release("pixel_fold", Err("emulator exited".into()));
        until(&mut rt, "pixel_fold's boot reported", |rt| !rt.state.jobs.booting("pixel_fold"));
        assert_eq!(rt.state.status.as_deref(), Some("pixel_fold: emulator exited"));
        assert!(rt.state.jobs.booting("B2"), "B2 still boots");
        assert!(rt.find("busy").is_none(), "pixel_fold, selected, is done");
        assert_eq!(shown(&rt, "window-busy").as_deref(), Some("1 device booting"), "B2's");
        boots.release("B2", Ok(()));
        until(&mut rt, "B2's boot reported", |rt| !rt.state.jobs.any());
        assert_eq!(rt.state.status.as_deref(), Some("pixel_fold: emulator exited"), "B2's success says nothing over it");
        assert!(rt.find("window-busy").is_none());
    }

    /// One click on a shut-down device goes through admission as the Boot button does: a hold
    /// shows the sheet and boots nothing until it's answered; Return on a focused row is a click.
    #[test]
    fn click_to_boot_goes_through_admission() {
        let boots = FakeBoots::default();
        let mut rt = booting_runtime(&boots, hold);
        press(&mut rt, "device-row:C3"); // iPhone 18 Pro
        assert_eq!(rt.state.selected.as_deref(), Some("C3"));
        assert!(boots.booted().is_empty(), "held: nothing boots yet");
        let sheet = rt.state.admission.sheet.clone().expect("the sheet asks");
        assert_eq!(sheet.request.devices, [("C3".to_string(), "iPhone 18 Pro".to_string())]);
        rt.update(|s, _| admission::choose(s, admission::Choice::BootAnyway));
        rt.frame(1.0 / 60.0);
        assert_eq!(boots.booted(), ["C3"]);
        boots.release("C3", Ok(()));
        until(&mut rt, "C3 booted", |rt| !rt.state.jobs.any());
        // Return on a focused shut-down row boots it too (admitted this time).
        rt.state.admission = admission::Gate::with_call(admit);
        rt.update(|_, tx| tx.focus("device-row:E5", false));
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent::from(Key::Enter));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.selected.as_deref(), Some("E5"));
        assert_eq!(boots.booted(), ["C3", "E5"]);
        boots.release("E5", Ok(()));
        until(&mut rt, "E5 booted", |rt| !rt.state.jobs.any());
    }

    /// #565: a click on the row of a device that's out in its own window and stopped there only
    /// brings that window forward. It boots nothing: not that device, and not the device the
    /// main window had selected (the pop-out takes the selection, so a boot of "the selected
    /// one" would have been that other device's).
    #[test]
    fn a_click_on_a_stopped_popped_out_device_boots_nothing() {
        let boots = FakeBoots::default();
        let mut rt = booting_runtime(&boots, admit);
        rt.state.offline_screen = true; // A1's synthetic screen, to pop out
        rt.state.actions.push(Action::PopOut("A1".into()));
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.state.popouts.is_open("A1"));
        // A1 shuts down elsewhere; its window stays open, stopped.
        rt.state.devices.iter_mut().filter(|d| d.udid == "A1").for_each(|d| d.state = DeviceState::Shutdown);
        rt.frame(1.0 / 60.0);
        // The main window selects shut-down B2 without booting it (⌥-click).
        let (x, y) = rt.find("device-row:B2").expect("B2 row");
        rt.physical_input(rune::PhysicalInput::Modifiers(rune::Mods { alt: true, ..rune::Mods::default() }));
        rt.frame(1.0 / 60.0);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        rt.physical_input(rune::PhysicalInput::Modifiers(rune::Mods::default()));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.selected.as_deref(), Some("B2"));
        press(&mut rt, "device-row:A1");
        rt.frame(1.0 / 60.0);
        assert!(boots.booted().is_empty(), "neither A1 nor the selected B2 boots: {:?}", boots.booted());
        assert_eq!(rt.state.selected.as_deref(), Some("B2"), "A1's window came forward instead");
        // A Boot names its device: B2's boots B2, whatever is selected.
        rt.state.selected = Some("C3".into());
        rt.state.actions.push(Action::Boot("B2".into()));
        rt.frame(1.0 / 60.0);
        assert_eq!(boots.booted(), ["B2"]);
        rt.state.actions.push(Action::Boot("A1".into()));
        rt.frame(1.0 / 60.0);
        assert_eq!(boots.booted(), ["B2"], "a device in its own window isn't booted here");
        assert_eq!(rt.state.status.as_deref(), Some("iPhone 17 is in its own window: close it to boot it here"));
        boots.release("B2", Ok(()));
        until(&mut rt, "B2 booted", |rt| !rt.state.jobs.any());
    }

    /// #565: the search highlight follows its device when the list reorders. ↓ to a shut-down
    /// match and Return boots it, which moves it under "Booted" above the others; a second
    /// Return acts on that same device (booting: selected only), not on the match that slid
    /// into its old place.
    #[test]
    fn the_search_highlight_follows_its_device_when_the_list_reorders() {
        let boots = FakeBoots::default();
        let mut rt = booting_runtime(&boots, admit);
        rt.on_key = Some(on_key);
        rt.key(cmd('k'));
        for c in "pixel".chars() {
            rt.key(KeyEvent::from(Key::Text(c.to_string())));
        }
        rt.frame(1.0 / 60.0);
        let before = list::order(&rt.state);
        assert_eq!(before.len(), 3, "pixel_9 (booted), pixel_fold, pixel_tablet");
        rt.key(KeyEvent::from(Key::Down));
        rt.key(KeyEvent::from(Key::Down));
        rt.frame(1.0 / 60.0);
        let picked = rt.state.devices[list::highlighted(&rt.state).expect("a match")].udid.clone();
        assert_eq!(list::highlighted(&rt.state), before.last().copied(), "the last match");
        rt.key(KeyEvent::from(Key::Enter));
        rt.frame(1.0 / 60.0);
        assert_eq!(boots.booted(), std::slice::from_ref(&picked));
        let after = list::order(&rt.state);
        assert_ne!(after, before, "the boot moved it up");
        assert_eq!(rt.state.devices[list::highlighted(&rt.state).expect("a match")].udid, picked, "the highlight went with it");
        rt.key(KeyEvent::from(Key::Enter));
        rt.frame(1.0 / 60.0);
        assert_eq!(boots.booted(), std::slice::from_ref(&picked), "the second Return boots no other device");
        boots.release(&picked, Ok(()));
        until(&mut rt, "booted", |rt| !rt.state.jobs.any());
    }

    /// #565: a focused row is its device's, not its place's: a rescan that lists a new AVD above
    /// it (a farm lane creating one) leaves Return on the device the user focused.
    #[test]
    fn return_on_a_focused_row_boots_its_device_after_a_rescan() {
        let boots = FakeBoots::default();
        let mut rt = booting_runtime(&boots, admit);
        rt.update(|_, tx| tx.focus("device-row:E5", false));
        rt.frame(1.0 / 60.0);
        rt.state.devices.insert(0, android_info("lane-x-1", FormFactor::Phone, "android-36;google_apis", DeviceState::Shutdown));
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent::from(Key::Enter));
        rt.frame(1.0 / 60.0);
        assert_eq!(boots.booted(), ["E5"], "the focused Apple Watch boots, not what moved into its index");
        assert_eq!(rt.state.selected.as_deref(), Some("E5"));
        boots.release("E5", Ok(()));
        until(&mut rt, "E5 booted", |rt| !rt.state.jobs.any());
    }

    /// #575, #594: on a focused row Return selects and boots a shut-down device, ⌥Return selects
    /// only and never boots, with or without the window's key handler, and after the list moved.
    #[test]
    fn option_return_on_a_focused_row_selects_and_never_boots() {
        for window_keys in [false, true] {
            let boots = FakeBoots::default();
            let mut rt = booting_runtime(&boots, admit);
            rt.on_key = window_keys.then_some(on_key as fn(&mut State, &KeyEvent, &mut Tx) -> bool);
            rt.update(|_, tx| tx.focus("device-row:E5", false));
            rt.frame(1.0 / 60.0);
            for _ in 0..3 {
                rt.key(KeyEvent { key: Key::Enter, mods: rune::Mods { alt: true, ..rune::Mods::default() } });
                rt.frame(1.0 / 60.0);
            }
            assert_eq!(rt.state.selected.as_deref(), Some("E5"), "⌥Return selects the focused row");
            assert!(boots.booted().is_empty(), "⌥Return never boots: {:?}", boots.booted());
            rt.state.devices.insert(0, android_info("lane-x-1", FormFactor::Phone, "android-36;google_apis", DeviceState::Shutdown));
            rt.frame(1.0 / 60.0);
            rt.key(KeyEvent { key: Key::Enter, mods: rune::Mods { alt: true, ..rune::Mods::default() } });
            rt.frame(1.0 / 60.0);
            assert!(boots.booted().is_empty(), "nor after a rescan moved the row");
            rt.key(KeyEvent::from(Key::Enter));
            rt.frame(1.0 / 60.0);
            assert_eq!(boots.booted(), ["E5"], "plain Return still boots it");
            boots.release("E5", Ok(()));
            until(&mut rt, "E5 booted", |rt| !rt.state.jobs.any());
        }
    }

    thread_local! {
        static SEARCH_CARET: std::cell::Cell<Option<[f32; 4]>> = const { std::cell::Cell::new(None) };
    }

    fn caret_view(s: &State, cx: &mut rune::Cx<State>) -> rune::El {
        SEARCH_CARET.set(cx.caret(list::SEARCH_KEY));
        view::view(s, cx)
    }

    /// #574: the search field has a fixed height and its text sits in the middle of it, by
    /// `align_y`, not by padding.
    #[test]
    fn the_search_text_is_centered_in_its_fixed_height_field() {
        let mut s = init();
        demo(&mut s);
        let mut rt = Runtime::new(s, caret_view, (1240.0, 870.0), Env::new(true, 2.0));
        rt.frame(0.0);
        rt.key(cmd('k'));
        rt.on_key = Some(on_key);
        rt.key(cmd('k'));
        for c in "pix".chars() {
            rt.key(KeyEvent::from(Key::Text(c.to_string())));
        }
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let ([_, y, _, h], _) = rt.presented(list::SEARCH_KEY).expect("search drawn");
        assert_eq!(h, list::SEARCH_HEIGHT, "a fixed height, not the text's plus padding");
        let [_, cy, _, ch] = SEARCH_CARET.get().expect("the focused field has a caret");
        assert!(ch < h - 4.0, "the field is taller than its text: caret {ch} in {h}");
        let (field_mid, caret_mid) = (y + h / 2.0, cy + ch / 2.0);
        assert!((field_mid - caret_mid).abs() <= 1.0, "text centered: field middle {field_mid}, caret middle {caret_mid}");
    }

    /// The search: ⌘K focuses it, typing filters and ranks, ↓ ↑ move through the matches,
    /// Return boots the highlighted one if it's shut down (⌥Return only selects), Escape clears.
    #[test]
    fn the_search_field_filters_and_its_keys_move_and_pick() {
        let boots = FakeBoots::default();
        let mut rt = booting_runtime(&boots, admit);
        rt.on_key = Some(on_key);
        rt.key(cmd('k'));
        rt.frame(1.0 / 60.0);
        assert!(rt.state.list.search.focused, "⌘K focuses the search");
        for c in "17 26.5".chars() {
            rt.key(KeyEvent::from(Key::Text(c.to_string())));
        }
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.list.search.text, "17 26.5");
        assert_eq!(list::order(&rt.state), [0, 1], "the iPhone 17s on iOS 26.5, the booted one first");
        assert!(rt.find("device-row:D4").is_none(), "the rest are hidden");
        assert_eq!(list::highlighted(&rt.state), Some(0));
        rt.key(KeyEvent::from(Key::Down));
        rt.key(KeyEvent::from(Key::Down));
        rt.frame(1.0 / 60.0);
        assert_eq!(list::highlighted(&rt.state), Some(1), "↓ stops at the last match");
        assert_eq!(rt.state.list.search.text, "17 26.5", "the arrows don't edit the query");
        rt.key(KeyEvent::from(Key::Up));
        rt.frame(1.0 / 60.0);
        assert_eq!(list::highlighted(&rt.state), Some(0));
        rt.key(KeyEvent::from(Key::Down));
        rt.key(KeyEvent { key: Key::Enter, mods: rune::Mods { alt: true, ..rune::Mods::default() } });
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.selected.as_deref(), Some("B2"));
        assert!(boots.booted().is_empty(), "⌥Return selects only");
        rt.key(KeyEvent::from(Key::Enter));
        rt.frame(1.0 / 60.0);
        assert_eq!(boots.booted(), ["B2"], "Return boots the shut-down match");
        // Typing more starts again at the top.
        rt.key(KeyEvent::from(Key::Text(" ".into())));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.list.highlight.as_deref(), Some("A1"), "on the first match, pinned");
        rt.key(KeyEvent::from(Key::Escape));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.list.search.text, "", "Escape clears");
        assert!(rt.state.list.search.focused, "and keeps the field");
        assert!(rt.find("device-row:D4").is_some(), "every group is back");
        rt.key(KeyEvent::from(Key::Escape));
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.list.search.focused, "Escape on an empty field leaves it");
        boots.release("B2", Ok(()));
        until(&mut rt, "B2 booted", |rt| !rt.state.jobs.any());
    }

    /// ⌘F focuses the search only while the list has focus; elsewhere it's the 3D view's.
    #[test]
    fn cmd_f_focuses_the_search_from_the_list() {
        let mut rt = polled_runtime(demo);
        rt.on_key = Some(on_key);
        rt.key(cmd('f'));
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.list.search.focused, "nothing focused: not the list's");
        press(&mut rt, "device-row:A1"); // booted: selected, and the row has focus
        rt.key(cmd('f'));
        rt.frame(1.0 / 60.0);
        assert!(rt.state.list.search.focused);
    }

    #[test]
    fn drags_map_to_android_device_pixels() {
        let mut rt = runtime(android_scene);
        let ([x, y, w, h], _) = rt.presented("device-screen").expect("screen drawn");
        assert_eq!(rt.state.screen_size(), (360, 800));
        rt.pointer_down(x + w * 0.5, y + h * 0.25);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(x + w * 0.5, y + h * 0.25);
        rt.frame(1.0 / 60.0);
        let near = |a: f32, b: f32| (a - b).abs() < 2.0;
        assert!(
            matches!(rt.state.inputs.first(), Some(Input::Down(px, py)) if near(*px, 180.0) && near(*py, 200.0)),
            "{:?}",
            rt.state.inputs
        );
    }

    /// A turned phone's screen is upright: the view's box has the turned shape, the panel's
    /// picture is turned into it, and a drag lands at the upright screen's pixels (emu maps
    /// those onto the panel).
    #[test]
    fn a_turned_screen_is_drawn_upright_and_takes_upright_touches() {
        for (scene, upright) in [(turned_scene as fn(&mut State), (800, 360)), (turned_tablet_scene, (800, 1280))] {
            // The picture takes the box's size from its layout, so it fills the box the frame
            // after: at once, not springing there.
            let mut rt = runtime(scene);
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.state.screen_size(), upright);
            let ([x, y, w, h], _) = rt.presented("device-screen").expect("screen drawn");
            let ratio = upright.0 as f32 / upright.1 as f32;
            assert!((w / h - ratio).abs() < 0.02, "{upright:?}: the box is {w}x{h}");
            let ([px, py, pw, ph], _) = rt.presented("device-pixels").expect("the turned picture");
            // Its upright bounding box: the screen's own.
            assert!((px - x).abs() < 1.0 && (py - y).abs() < 1.0 && (pw - w).abs() < 1.0 && (ph - h).abs() < 1.0, "{:?}", [px, py, pw, ph]);
            rt.pointer_down(x + w * 0.75, y + h * 0.25);
            rt.frame(1.0 / 60.0);
            rt.pointer_up(x + w * 0.75, y + h * 0.25);
            rt.frame(1.0 / 60.0);
            let near = |a: f32, b: f32| (a - b).abs() < 2.0;
            let (ux, uy) = (upright.0 as f32 * 0.75, upright.1 as f32 * 0.25);
            assert!(
                matches!(rt.state.inputs.first(), Some(Input::Down(dx, dy)) if near(*dx, ux) && near(*dy, uy)),
                "{upright:?}: {:?}",
                rt.state.inputs
            );
        }
        // Unturned, nothing is drawn turned.
        let rt = runtime(android_scene);
        assert!(rt.find("device-pixels").is_none());
    }

    /// A half turn keeps the screen's size (landscape-right to landscape-left): the poll still
    /// redraws, so the screen shows the new turn without waiting for anything else to change.
    #[test]
    fn a_turn_that_keeps_the_size_redraws() {
        let mut rt = polled_runtime(turned_scene);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.drawn_turn, Rotation::Deg90);
        let size = rt.state.screen_size();
        assert!(!rt.update_if(|s, tx| poll(s, 1.0, tx)), "nothing changed");
        rt.state.offline_turn = Rotation::Deg270;
        assert!(rt.update_if(|s, tx| poll(s, 1.0, tx)), "the poll redraws");
        assert_eq!((rt.state.drawn_turn, rt.state.screen_size()), (Rotation::Deg270, size));
    }

    /// The poll reads the selected device's saved environment from the state directory the window
    /// resolves (#1565): here a folder of the test's own holding a forest for `pixel_9`. Every other
    /// test resolves none, so a developer's saved environments never reach them.
    #[test]
    fn a_saved_environment_is_read_from_the_state_dir_the_window_resolves() {
        let dir = std::env::temp_dir().join(format!("simee-desktop-saved-env-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let forest = sim_body::environment::Settings { name: "forest".into(), ..Default::default() };
        sim_api::EnvironmentStore::at(dir.join("environment")).write("pixel_9", &forest).expect("saved");
        let state = state_dir::for_test(&dir);
        let mut rt = polled_runtime(turned_scene);
        assert!(rt.update_if(|s, tx| poll(s, 1.0, tx)), "the saved forest redraws");
        assert_eq!(rt.state.scene.envfx.resolved().map(|r| r.name), Some("forest"));
        drop(state);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A drag that starts just below an iPad's screen is a touch from its bottom edge, from the
    /// edge pixel up to where the pointer goes; one on the screen stays an ordinary touch.
    #[test]
    fn a_drag_from_the_bezel_comes_in_from_that_edge() {
        use sim_core::gesture::ScreenEdge;
        let mut rt = runtime(ipad_scene);
        let ([x, y, w, h], _) = rt.presented("device-screen").expect("screen drawn");
        let (dw, dh) = rt.state.screen_size();
        let near = |a: f32, b: f32| (a - b).abs() < 2.0;
        // A quarter along the edge: the record bar (#1053) covers the middle of the stage's bottom.
        rt.pointer_down(x + w * 0.25, y + h + bezel::BAND * 0.5);
        rt.frame(1.0 / 60.0);
        rt.pointer_move(x + w * 0.25, y + h * 0.5);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(x + w * 0.25, y + h * 0.5);
        rt.frame(1.0 / 60.0);
        let inputs = std::mem::take(&mut rt.state.inputs);
        assert!(
            matches!(inputs.first(), Some(Input::Edge(px, py, Phase::Down, ScreenEdge::Bottom)) if near(*px, dw as f32 * 0.25) && near(*py, dh as f32 - 1.0)),
            "{inputs:?}"
        );
        assert!(
            inputs.iter().any(|i| matches!(i, Input::Edge(_, py, Phase::Move, ScreenEdge::Bottom) if near(*py, dh as f32 * 0.5))),
            "{inputs:?}"
        );
        assert!(matches!(inputs.last(), Some(Input::Edge(_, _, Phase::Up, ScreenEdge::Bottom))), "{inputs:?}");
        assert_eq!(rt.state.bezel.edge, None, "the drag ended");

        // Above the top-right corner: Control Center's edge.
        rt.pointer_down(x + w - 4.0, y - bezel::BAND * 0.5);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(x + w - 4.0, y + h * 0.3);
        rt.frame(1.0 / 60.0);
        let inputs = std::mem::take(&mut rt.state.inputs);
        assert!(matches!(inputs.first(), Some(Input::Edge(_, py, Phase::Down, ScreenEdge::Top)) if *py == 0.0), "{inputs:?}");

        // On the screen it's a touch; far outside the bezel, nothing.
        rt.pointer_down(x + w * 0.25, y + h - 2.0);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(x + w * 0.25, y + h * 0.5);
        rt.frame(1.0 / 60.0);
        let inputs = std::mem::take(&mut rt.state.inputs);
        assert!(matches!(inputs.first(), Some(Input::Down(..))), "{inputs:?}");
        assert!(!inputs.iter().any(|i| matches!(i, Input::Edge(..))), "{inputs:?}");
        if x > bezel::BAND * 2.0 + 10.0 {
            rt.pointer_down(x - bezel::BAND * 2.0, y + h * 0.5);
            rt.frame(1.0 / 60.0);
            rt.pointer_up(x, y + h * 0.5);
            rt.frame(1.0 / 60.0);
            assert!(rt.state.inputs.is_empty(), "{:?}", rt.state.inputs);
        }
    }

    /// A click on the bezel that never moves does nothing (on Android its touch would tap the
    /// screen's edge pixel); the touch-down is held until the drag has moved a few points.
    #[test]
    fn a_click_on_the_bezel_does_nothing_until_it_drags() {
        use sim_core::gesture::ScreenEdge;
        for scene in [ipad_scene as fn(&mut State), android_scene] {
            let mut rt = runtime(scene);
            let ([x, y, w, h], _) = rt.presented("device-screen").expect("screen drawn");
            let at = (x + w * 0.5, y + h + bezel::BAND * 0.5);
            rt.pointer_down(at.0, at.1);
            rt.frame(1.0 / 60.0);
            rt.pointer_move(at.0 + 1.0, at.1 - 2.0);
            rt.frame(1.0 / 60.0);
            rt.pointer_up(at.0 + 1.0, at.1 - 2.0);
            rt.frame(1.0 / 60.0);
            assert!(rt.state.inputs.is_empty(), "a click sends nothing: {:?}", rt.state.inputs);
            assert_eq!(rt.state.bezel.press, None);

            // Past the threshold: down at the press, then the moves, then up.
            rt.pointer_down(at.0, at.1);
            rt.frame(1.0 / 60.0);
            rt.pointer_move(at.0, at.1 - 3.0);
            rt.frame(1.0 / 60.0);
            assert!(rt.state.inputs.is_empty(), "still under the threshold: {:?}", rt.state.inputs);
            rt.pointer_move(at.0, at.1 - bezel::DRAG_THRESHOLD - 4.0);
            rt.frame(1.0 / 60.0);
            rt.pointer_move(at.0, y + h * 0.5);
            rt.frame(1.0 / 60.0);
            rt.pointer_up(at.0, y + h * 0.5);
            rt.frame(1.0 / 60.0);
            let inputs = std::mem::take(&mut rt.state.inputs);
            let phases: Vec<_> = inputs.iter().map(|i| if let Input::Edge(_, _, p, e) = i { (*p, *e) } else { panic!("{i:?}") }).collect();
            assert_eq!(phases.first(), Some(&(Phase::Down, ScreenEdge::Bottom)), "{inputs:?}");
            assert!(phases.len() >= 3 && phases[1..phases.len() - 1].iter().all(|p| p.0 == Phase::Move), "{inputs:?}");
            assert_eq!(phases.last(), Some(&(Phase::Up, ScreenEdge::Bottom)), "{inputs:?}");
        }
    }

    /// Android's edge gestures are ordinary touches from the edge: a bezel drag on an Android phone
    /// starts on the left edge pixel (gesture navigation's back); a TV has no bezel.
    #[test]
    fn android_bezel_drags_start_on_the_edge_and_tvs_have_no_bezel() {
        use sim_core::gesture::ScreenEdge;
        let mut rt = runtime(android_scene);
        let ([x, y, w, h], _) = rt.presented("device-screen").expect("screen drawn");
        assert!(rt.find("device-bezel").is_some());
        rt.pointer_down(x - bezel::BAND * 0.5, y + h * 0.5);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(x + w * 0.3, y + h * 0.5);
        rt.frame(1.0 / 60.0);
        assert!(
            matches!(rt.state.inputs.first(), Some(Input::Edge(px, _, Phase::Down, ScreenEdge::Left)) if *px == 0.0),
            "{:?}",
            rt.state.inputs
        );
        // Turned a quarter, the edge pixels are the upright screen's (800x360), which emu maps
        // onto the panel as it does any touch: the bottom edge is y 359, not the panel's 799.
        let mut rt = runtime(turned_scene);
        rt.frame(1.0 / 60.0);
        let ([x, y, w, h], _) = rt.presented("device-screen").expect("screen drawn");
        assert_eq!(rt.state.screen_size(), (800, 360));
        rt.pointer_down(x + w * 0.5, y + h + bezel::BAND * 0.5);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(x + w * 0.5, y + h * 0.5);
        rt.frame(1.0 / 60.0);
        let near = |a: f32, b: f32| (a - b).abs() < 2.0;
        assert!(
            matches!(rt.state.inputs.first(), Some(Input::Edge(px, py, Phase::Down, ScreenEdge::Bottom)) if near(*px, 400.0) && *py == 359.0),
            "{:?}",
            rt.state.inputs
        );
        let rt = runtime(tv_scene);
        assert!(rt.find("device-bezel").is_none());
        let rt = runtime(apple_tv_scene);
        assert!(rt.find("device-bezel").is_none());
    }

    #[test]
    fn edge_moves_coalesce_but_keep_their_ends() {
        use sim_core::gesture::ScreenEdge::Bottom;
        let inputs = vec![
            Input::Edge(1.0, 9.0, Phase::Down, Bottom),
            Input::Edge(1.0, 8.0, Phase::Move, Bottom),
            Input::Edge(1.0, 7.0, Phase::Move, Bottom),
            Input::Edge(1.0, 6.0, Phase::Up, Bottom),
        ];
        assert_eq!(
            coalesce_moves(inputs),
            [
                Input::Edge(1.0, 9.0, Phase::Down, Bottom),
                Input::Edge(1.0, 7.0, Phase::Move, Bottom),
                Input::Edge(1.0, 6.0, Phase::Up, Bottom)
            ]
        );
    }

    #[test]
    fn empty_scene_shows_placeholders() {
        let rt = runtime(empty);
        assert!(rt.find("devices-empty").is_some());
        assert!(rt.find("placeholder").is_some());
        assert!(rt.find("device-screen").is_none());
    }

    #[test]
    fn buttons_queue_actions() {
        let mut rt = runtime(demo);
        press(&mut rt, "home-button");
        press(&mut rt, "lock-button");
        press(&mut rt, "device-row:B2");
        // B2 is shut down: one click selects and boots it.
        assert_eq!(
            rt.state.actions,
            vec![Action::Button(Button::Home), Action::Button(Button::Lock), Action::Select("B2".into()), Action::Boot("B2".into())]
        );
    }

    #[test]
    fn drags_map_to_device_pixels() {
        let mut rt = runtime(demo);
        let ([x, y, w, h], _) = rt.presented("device-screen").expect("screen drawn");
        let (dw, dh) = rt.state.screen_size();
        rt.pointer_down(x + w * 0.25, y + h * 0.5);
        rt.frame(1.0 / 60.0);
        rt.pointer_move(x + w * 0.75, y + h * 0.5);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(x + w * 0.75, y + h * 0.5);
        rt.frame(1.0 / 60.0);
        let inputs = &rt.state.inputs;
        let near = |a: f32, b: f32| (a - b).abs() < 2.0;
        assert!(
            matches!(inputs.first(), Some(Input::Down(px, py)) if near(*px, dw as f32 * 0.25) && near(*py, dh as f32 * 0.5)),
            "{inputs:?}"
        );
        assert!(inputs.iter().any(|i| matches!(i, Input::Move(px, _) if near(*px, dw as f32 * 0.75))), "{inputs:?}");
        assert!(matches!(inputs.last(), Some(Input::Up(px, _)) if near(*px, dw as f32 * 0.75)), "{inputs:?}");
    }

    #[test]
    fn the_tools_pane_renders_and_its_panes_load_in_the_sidebar() {
        let mut rt = runtime(demo);
        for key in [
            "pane-host",
            "sidebar-tabs",
            "ios-kind",
            "ios-runtime",
            "overlay-blended-layers",
            "toggle-contrast",
            "text-larger",
            "bio-face-match",
            "status-demo",
            "location-tokyo",
        ] {
            assert!(rt.find(key).is_some(), "{key} rendered");
        }
        press(&mut rt, "overlay-blended-layers");
        press(&mut rt, "text-larger");
        assert_eq!(
            rt.state.actions,
            vec![Action::Debug(debug::DebugAction::ToggleOverlay(2)), Action::Debug(debug::DebugAction::TextSize(1))]
        );
        rt.state.actions.clear();
        rt.poll = Some(poll);
        // #662: network, storage and processes are the sidebar's panes, never the canvas's.
        let panel = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("pane-host")).expect("the sidebar").target;
        let inside = |rt: &Runtime<State>, key: &str| {
            let e = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("{key}"));
            e.target[0] >= panel[0] && e.target[0] < panel[0] + panel[2]
        };
        for (tab, row, pane) in [
            ("sidebar-tab-network", "net-lte", sidebar::PaneId::Network),
            ("sidebar-tab-network", "net-traffic", sidebar::PaneId::Network),
            ("sidebar-tab-network", "requests", sidebar::PaneId::Network),
            ("sidebar-tab-storage", "container-0", sidebar::PaneId::Storage),
            ("sidebar-tab-processes", "process-0", sidebar::PaneId::Processes),
        ] {
            press(&mut rt, tab);
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.state.debug.pane, Some(pane), "{tab}");
            assert!(inside(&rt, row), "{row} is in the sidebar on {tab}");
            let stage = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("stage")).expect("the stage").target;
            assert!(panel[0] >= stage[0] + stage[2] - 0.5, "the canvas is still the device's alone on {tab}");
        }
        press(&mut rt, "sidebar-tab-network");
        assert!(rt.find("net-boot").is_some() && inside(&rt, "net-boot"), "Shape every process");
        assert!(rt.find("requests-empty").is_some(), "no activity yet");
        press(&mut rt, "sidebar-tab-tools");
        assert!(rt.find("overlay-blended-layers").is_some(), "the controls are the Tools pane");
        press(&mut rt, "sidebar-tab-logs");
        rt.poll = None;
        rt.state.actions.clear();
        press(&mut rt, "logs-2m");
        assert_eq!(rt.state.actions, vec![Action::Debug(debug::DebugAction::Logs("2m"))]);
    }

    #[test]
    fn every_icon_renders() {
        fn icon_view(_: &State, _: &mut rune::Cx<State>) -> rune::El {
            let mut r = rune::row();
            for (i, glyph) in icons::ALL.iter().enumerate() {
                r = r.child(rune::icon(glyph, 16.0).key(format!("icon-{i}")));
            }
            r
        }
        let mut rt = Runtime::new(init(), icon_view, (900.0, 100.0), Env::new(true, 2.0));
        rt.frame(0.0);
        for i in 0..icons::ALL.len() {
            assert!(rt.find(&format!("icon-{i}")).is_some(), "icon {i}");
        }
    }

    /// 1000 moves between two polls send one, the last, before the up; downs, ups and keys keep
    /// their places.
    #[test]
    fn queued_moves_coalesce_to_the_newest_before_the_up() {
        let mut inputs = vec![Input::Down(0.0, 0.0)];
        inputs.extend((1..=1000).map(|i| Input::Move(i as f32, 0.0)));
        inputs.push(Input::Up(1000.0, 0.0));
        inputs.push(Input::Down(5.0, 5.0));
        inputs.push(Input::Move(6.0, 6.0));
        inputs.push(Input::Key(KeyAction::Home));
        inputs.push(Input::Move(7.0, 7.0));
        inputs.push(Input::Move(8.0, 8.0));
        inputs.push(Input::Up(8.0, 8.0));
        assert_eq!(
            coalesce_moves(inputs),
            [
                Input::Down(0.0, 0.0),
                Input::Move(1000.0, 0.0),
                Input::Up(1000.0, 0.0),
                Input::Down(5.0, 5.0),
                Input::Move(6.0, 6.0),
                Input::Key(KeyAction::Home),
                Input::Move(8.0, 8.0),
                Input::Up(8.0, 8.0),
            ]
        );
    }

    /// A scan replaces the list, resolves a `booted` selection when a refresh asked, and an
    /// AVD that failed to resolve says why instead of asking again.
    #[test]
    fn scans_update_the_list_and_selection() {
        let mut s = init();
        demo(&mut s);
        s.offline = false;
        s.selected = Some("booted".into());
        s.scan.resolve_pending = true;
        let mut devices = s.devices.clone();
        for d in &mut devices {
            d.state = if d.udid == "pixel_fold" { DeviceState::Booted } else { DeviceState::Shutdown };
        }
        assert!(s.apply_scan(scan::Scan { devices: devices.clone(), ..scan::Scan::default() }));
        assert_eq!(s.selected.as_deref(), Some("pixel_fold"));
        assert!(s.scan.connect_pending, "waits for a scan that resolves the AVD");
        let failed = scan::Scan {
            devices: devices.clone(),
            selected: Some("pixel_fold".into()),
            android: Some(Err("pixel_fold: config unreadable".into())),
            ..scan::Scan::default()
        };
        s.apply_scan(failed);
        assert_eq!(s.status.as_deref(), Some("pixel_fold: config unreadable"));
        assert!(!s.scan.connect_pending && s.screen.is_none(), "no retry loop for an AVD that can't resolve");
        assert!(!s.apply_scan(scan::Scan { devices, ..scan::Scan::default() }), "same list: nothing changed");
    }

    /// A `SIMEE_DEVICE` naming no listed device selects nothing (the empty stage), not a booted
    /// one, and is selected if a later scan lists it (a lane emulator that boots after the window
    /// opens) unless the user picked another device first (#554).
    #[test]
    fn an_unknown_device_selects_nothing_until_it_appears() {
        let mut s = init();
        demo(&mut s);
        s.offline = false;
        let all = s.devices.clone();
        let without: Vec<DeviceInfo> = all.iter().filter(|d| d.udid != "pixel_fold").cloned().collect();
        s.selected = Some("pixel_fold".into());
        s.scan.resolve_pending = true;
        s.apply_scan(scan::Scan { devices: without.clone(), ..scan::Scan::default() });
        assert_eq!(s.selected, None, "pixel_fold isn't listed, and a booted device isn't selected instead");
        s.apply_scan(scan::Scan { devices: without.clone(), ..scan::Scan::default() });
        assert_eq!(s.selected, None, "still waiting");
        s.apply_scan(scan::Scan { devices: all.clone(), ..scan::Scan::default() });
        assert_eq!(s.selected.as_deref(), Some("pixel_fold"), "selected once listed");
        assert!(s.scan.connect_pending);
        // Picking another device first ends the wait.
        s.selected = Some("pixel_fold".into());
        s.scan.resolve_pending = true;
        s.apply_scan(scan::Scan { devices: without.clone(), ..scan::Scan::default() });
        s.selected = Some("A1".into());
        s.apply_scan(scan::Scan { devices: all, ..scan::Scan::default() });
        assert_eq!(s.selected.as_deref(), Some("A1"));
    }

    /// #1465: `SIMEE_DEVICE` as the adb serial of a running emulator selects its AVD, and a serial
    /// no emulator has says so in the status line.
    #[test]
    fn an_adb_serial_selects_its_avd() {
        let mut s = init();
        demo(&mut s);
        s.offline = false;
        let devices = s.devices.clone();
        let running = vec![("pixel_9".to_owned(), "emulator-5780".to_owned())];
        s.selected = Some("emulator-5780".into());
        s.scan.resolve_pending = true;
        s.apply_scan(scan::Scan { devices: devices.clone(), running: running.clone(), ..scan::Scan::default() });
        assert_eq!(s.selected.as_deref(), Some("pixel_9"));
        s.selected = Some("emulator-5999".into());
        s.scan.resolve_pending = true;
        s.apply_scan(scan::Scan { devices, running, ..scan::Scan::default() });
        assert_eq!(s.selected, None);
        let status = s.status.as_deref().expect("a status");
        assert!(status.contains("emulator-5999") && status.contains("emulator-5780 (pixel_9)"), "{status}");
    }

    /// #1465: `SIMEE_DEVICE` takes any identifier a device has (UDID in any case, display name,
    /// AVD name, adb serial), and a name that matches nothing is said plainly in the window.
    #[test]
    fn simee_device_takes_every_identifier_and_says_when_none_matches() {
        let mut s = init();
        demo(&mut s);
        s.offline = false;
        let devices = s.devices.clone();
        let running = vec![("pixel_9".to_owned(), "emulator-5780".to_owned())];
        for (query, expected) in [("a1", "A1"), ("iPhone 17", "A1"), ("pixel_9", "pixel_9"), ("emulator-5780", "pixel_9")] {
            s.selected = Some(query.into());
            s.scan.resolve_pending = true;
            s.apply_scan(scan::Scan { devices: devices.clone(), running: running.clone(), ..scan::Scan::default() });
            assert_eq!(s.selected.as_deref(), Some(expected), "{query}");
        }
        let mut rt = runtime(|s| {
            demo(s);
            s.offline = false;
            s.selected = Some("Pixel_Nope".into());
            s.scan.resolve_pending = true;
        });
        rt.state.apply_scan(scan::Scan { devices, running, ..scan::Scan::default() });
        rt.frame(0.0);
        let line = element(&rt, "status").text.unwrap_or_default();
        assert!(line.starts_with("SIMEE_DEVICE: waiting for `Pixel_Nope`: nothing listed has"), "{line}");
        assert!(line.contains("UDID, AVD name or name"), "{line}");
    }

    /// A listed name or UDID resolves, and one that isn't listed selects nothing (#554).
    #[test]
    fn an_unknown_device_selects_nothing() {
        let mut s = init();
        demo(&mut s);
        s.offline = false;
        let devices = s.devices.clone();
        assert!(devices.iter().any(|d| d.state == DeviceState::Booted), "the demo has a booted device to fall back to");
        for (query, expected) in [("no-such-device", None), ("iPhone 17", Some("A1")), ("pixel_9", Some("pixel_9"))] {
            s.selected = Some(query.into());
            s.scan.resolve_pending = true;
            s.apply_scan(scan::Scan { devices: devices.clone(), ..scan::Scan::default() });
            assert_eq!(s.selected.as_deref(), expected, "{query}");
        }
        s.selected = Some("no-such-device".into());
        s.scan.resolve_pending = true;
        s.apply_scan(scan::Scan { devices, ..scan::Scan::default() });
        assert!(s.selected_info().is_none(), "the empty stage");
    }

    fn element(rt: &Runtime<State>, key: &str) -> rune::ElementInfo {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("{key} rendered"))
    }

    /// The selected device's row stands out from the sidebar (and says it's selected to
    /// assistive technology); the others don't, and the highlight follows a new selection.
    #[test]
    fn the_selected_device_is_highlighted() {
        let mut rt = polled_runtime(demo);
        let sel = view::selection(rune::tok::theme(true), true);
        let (row0, row1) = (element(&rt, "device-row:A1"), element(&rt, "device-row:B2"));
        assert!(row0.item_selected && !row1.item_selected, "only iPhone 17 is selected");
        assert_eq!(row0.fill, sel.fill, "the selected row is tinted");
        assert_ne!(row1.fill, sel.fill);
        assert_eq!(element(&rt, "device-bar:A1").fill, sel.bar, "and marked with the accent bar");
        assert_eq!(element(&rt, "device-bar:B2").fill.a, 0.0, "the bar's slot is empty on the others");
        // The press's frame asks for the next, whose poll selects.
        press(&mut rt, "device-row:B2");
        rt.frame(1.0 / 60.0);
        assert!(element(&rt, "device-row:B2").item_selected && !element(&rt, "device-row:A1").item_selected);
    }

    /// WCAG contrast of two opaque colors (linear light in, as Rune's colors are).
    fn contrast(a: rune::Color, b: rune::Color) -> f32 {
        let (la, lb) = (a.luminance() + 0.05, b.luminance() + 0.05);
        la.max(lb) / la.min(lb)
    }

    /// In both themes: the row's text (and its badge, drawn in the primary text color when
    /// selected) reads at 4.5:1 on the tint, and the accent bar stands at 3:1 against the sidebar.
    #[test]
    fn the_selection_highlight_has_accessible_contrast_in_light_and_dark() {
        for dark in [true, false] {
            let t = rune::tok::theme(dark);
            let sel = view::selection(t, dark);
            assert!(contrast(t.text, sel.fill) >= 4.5, "text on the tint (dark: {dark}): {}", contrast(t.text, sel.fill));
            assert!(contrast(sel.bar, t.card) >= 3.0, "bar on the sidebar (dark: {dark}): {}", contrast(sel.bar, t.card));
            assert_ne!(sel.fill, t.card, "the tint differs from the sidebar (dark: {dark})");
        }
    }

    /// Rune polls again after a frame's handlers (rune#2391): what a press, a touch or a keystroke
    /// queues is performed in the frame that handled it, with no wake asked for, so the window
    /// sleeps again at once.
    #[test]
    fn work_a_handler_queues_is_performed_in_its_frame() {
        let mut rt = polled_runtime(demo);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.wake_deadline(), None, "a still window sleeps");
        let before = rt.state.selected.clone();
        for key in ["device-row:B2", "home-button", "overlay-blended-layers", "text-larger", "pane-reload"] {
            press(&mut rt, key);
            assert!(rt.state.actions.is_empty(), "{key}: performed in its frame");
            assert_eq!(rt.wake_deadline(), None, "{key}: no wake, the window sleeps");
        }
        assert!(rt.state.selected.is_some() && rt.state.selected != before, "device-B2 was selected in its frame");
        let ([x, y, w, h], _) = rt.presented("device-screen").expect("screen drawn");
        rt.pointer_down(x + w * 0.5, y + h * 0.5);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.inputs.is_empty(), "a touch is performed in its frame: {:?}", rt.state.inputs);
        assert_eq!(rt.wake_deadline(), None, "a touch asks for no wake");
        rt.pointer_up(x + w * 0.5, y + h * 0.5);
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent::from(Key::Text("a".into())));
        rt.frame(1.0 / 60.0);
        assert!(rt.state.inputs.is_empty(), "a keystroke is performed in its frame: {:?}", rt.state.inputs);
        assert_eq!(rt.wake_deadline(), None, "a keystroke asks for no wake");
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.wake_deadline(), None, "a still window still sleeps");
    }

    /// A fake worker finishing queued work wakes the window, and the poll that wakes it shows
    /// the result.
    #[test]
    fn finished_work_wakes_the_window_and_the_next_poll_shows_it() {
        let woken = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let w = woken.clone();
        let mut rt = runtime(demo);
        rt.state.outbox = work::Outbox::new(Some(Arc::new(move || {
            w.fetch_add(1, Ordering::Relaxed);
        })));
        let worker = work::Worker::start("fake-worker", (), rt.state.outbox.clone());
        assert!(worker.run(|()| Ok(Some("rotated".into()))));
        let start = std::time::Instant::now();
        while woken.load(Ordering::Relaxed) == 0 {
            assert!(start.elapsed() < Duration::from_secs(5), "the worker woke the window");
            std::thread::sleep(Duration::from_millis(2));
        }
        let mut changed = false;
        rt.update(|s, tx| changed = poll(s, 1.0, tx));
        assert!(changed && rt.state.status.as_deref() == Some("rotated"));
    }

    /// A display socket that takes one client and records its lines.
    #[cfg(unix)]
    pub(crate) fn recording_display(name: &str) -> (std::path::PathBuf, Arc<Mutex<Vec<String>>>) {
        use std::io::BufRead;
        let dir = std::path::PathBuf::from("/tmp").join(format!("rs-main-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = std::os::unix::net::UnixListener::bind(sim_android::display::socket(&dir)).expect("bind");
        let lines = Arc::new(Mutex::new(Vec::new()));
        let l = lines.clone();
        std::thread::spawn(move || {
            let (conn, _) = listener.accept().expect("accept");
            for line in std::io::BufReader::new(conn).lines().map_while(Result::ok) {
                l.lock().expect("lines").push(line);
            }
        });
        (dir, lines)
    }

    /// #3441: while another owner holds the device's lease no input path reaches it: a key, Home,
    /// a stylus stroke and a two-finger gesture are all dropped; once the lease expires the same
    /// inputs go through.
    #[test]
    #[cfg(unix)]
    fn lease_notice_no_input_path_reaches_a_device_another_owner_holds() {
        static HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
        fn status(_: &mut sim_api::Session, _: &str, _: &serde_json::Value) -> Result<serde_json::Value, String> {
            let holder =
                HELD.load(std::sync::atomic::Ordering::SeqCst).then(|| serde_json::json!({"owner": "ci-runner", "expires_in_s": 30}));
            Ok(serde_json::json!({"device": "pixel_9", "action": "status", "held": holder.is_some(), "holder": holder, "observers": 0}))
        }
        let (dir, lines) = recording_display("lease-input");
        let mut rt = polled_runtime(android_scene);
        rt.update(|s, _| {
            s.api = status;
            s.selected = Some("pixel_9".into());
            s.lease.device = s.selected.clone();
            s.offline = false;
            s.offline_screen = false;
            let console =
                work::Worker::start("test-console", android::lookup(sim_android::Android::default(), "pixel_9".into()), s.outbox.clone());
            s.screen = Some(android::Screen::connect("pixel_9", dir.clone(), 1080, console).expect("connect"));
            s.lease.notice.apply(
                lease_notice::Status {
                    device: "pixel_9".into(),
                    holder: Some(lease_notice::Holder { owner: "ci-runner".into(), expires_in_s: 30 }),
                    observers: 0,
                },
                0,
            );
        });
        rt.frame(1.0 / 60.0);
        let settle = || std::thread::sleep(Duration::from_millis(300));
        let drive = |rt: &mut Runtime<State>| {
            rt.update(|s, tx| {
                s.stylus.on = true;
                s.inputs = vec![
                    Input::Key(KeyAction::Strokes(vec![sim_core::hid::keystroke('a').expect("a")])),
                    Input::Key(KeyAction::Home),
                    Input::Down(100.0, 100.0),
                    Input::Up(100.0, 100.0),
                ];
                s.fingers.queue = vec![([(10.0, 10.0), (20.0, 20.0)], Phase::Down), ([(10.0, 10.0), (20.0, 20.0)], Phase::Up)];
                poll(s, 0.0, tx);
                assert!(s.inputs.is_empty() && s.fingers.queue.is_empty(), "the queues were drained");
            });
            settle();
        };
        rt.update(|s, tx| {
            s.lease.notice.tick(1000);
            poll(s, 0.0, tx);
        });
        settle();
        let before = lines.lock().expect("lines").len();
        drive(&mut rt);
        assert_eq!(lines.lock().expect("lines").len(), before, "refused: {:?}", lines.lock().expect("lines"));
        // The lease ends: the same inputs reach the display socket.
        HELD.store(false, std::sync::atomic::Ordering::SeqCst);
        rt.update(|s, _| {
            s.lease.notice.apply(lease_notice::Status { device: "pixel_9".into(), holder: None, observers: 0 }, 0);
        });
        drive(&mut rt);
        assert!(lines.lock().expect("lines").len() > before, "allowed: {:?}", lines.lock().expect("lines"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Switching away from an Android device pauses its stream and keeps its last frame; switching
    /// back shows that frame at once (the same buffer, no placeholder, no reconnect) and asks the
    /// emulator for live frames again. With the window hidden it still says something (`hello 0`,
    /// staying paused): that write is what finds an emulator that went away meanwhile. The log
    /// panel never shows the device switched away from.
    #[test]
    #[cfg(unix)]
    fn a_paused_device_shows_its_last_frame_when_switched_back() {
        for visible in [true, false] {
            let (dir, lines) = recording_display(&format!("paused{visible}"));
            let mut rt = polled_runtime(android_scene);
            rt.update(|s, _| {
                s.offline = false;
                s.offline_screen = false;
                s.visible = visible;
                let console = work::Worker::start(
                    "test-console",
                    android::lookup(sim_android::Android::default(), "pixel_9".into()),
                    s.outbox.clone(),
                );
                let sc = android::Screen::connect("pixel_9", dir.clone(), 1080, console).expect("connect");
                sc.pixels.set(2, 1, vec![9; 8]);
                s.screen = Some(sc);
            });
            rt.frame(1.0 / 60.0);
            let shown = rt.state.screen.as_ref().map(|sc| sc.pixels.signature()).expect("a screen");
            // Away to a device that isn't running, and back.
            for udid in ["pixel_fold", "pixel_9"] {
                rt.state.debug.log_view.logs = vec![format!("{udid}'s predecessor's log")];
                rt.update(|s, _| s.actions.push(Action::Select(udid.into())));
                rt.frame(1.0 / 60.0);
                assert!(rt.state.debug.log_view.logs.is_empty(), "{udid}: {:?}", rt.state.debug.log_view.logs);
                if udid == "pixel_fold" {
                    assert!(rt.find("placeholder").is_some() && rt.state.screen.is_none(), "the fold isn't running");
                }
            }
            assert!(rt.find("placeholder").is_none() && rt.find("device-screen").is_some(), "the screen shows at once");
            let sc = rt.state.screen.as_ref().expect("the paused screen came back");
            assert_eq!(sc.pixels.signature(), shown, "the same buffer and frame, not a new one");
            assert_eq!(sc.pixels.rgba(), [9; 8]);
            let start = std::time::Instant::now();
            while lines.lock().expect("lines").len() < 5 {
                assert!(start.elapsed() < Duration::from_secs(5), "{:?}", lines.lock().expect("lines"));
                std::thread::sleep(Duration::from_millis(2));
            }
            let back = if visible { "hello 1080" } else { "hello 0" };
            assert_eq!(
                *lines.lock().expect("lines"),
                ["shm", "rotates", "hello 1080", "hello 0", back],
                "paused, then resumed (visible: {visible})"
            );
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// A stop keeps the device's paused screen until it finishes: a refused one gives it back, one
    /// that worked drops it.
    #[test]
    #[cfg(unix)]
    fn a_refused_stop_keeps_the_paused_screen() {
        let (dir, _lines) = recording_display("refused-stop");
        let mut rt = polled_runtime(android_scene);
        rt.update(|s, _| {
            let console =
                work::Worker::start("test-console", android::lookup(sim_android::Android::default(), "pixel_9".into()), s.outbox.clone());
            s.screen = Some(android::Screen::connect("pixel_9", dir.clone(), 1080, console).expect("connect"));
            s.pause_screen();
            assert_eq!(s.paused.len(), 1);
            s.stop_started("pixel_9");
            assert!(s.paused.is_empty(), "off the list while the stop runs");
            s.stop_finished("pixel_9", false);
            assert_eq!(s.paused.len(), 1, "refused: the device still runs, its screen comes back");
            s.stop_started("pixel_9");
            s.stop_finished("pixel_9", true);
            assert!(s.paused.is_empty() && s.stopped_paused.is_empty(), "stopped: nothing to come back to");
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    /// #1504: a Tools error about a device goes when the device stops, or another is selected.
    #[test]
    fn a_device_scoped_tools_error_goes_with_the_device() {
        let mut s = init();
        demo(&mut s);
        let udid = s.selected.clone().expect("a selected device");
        let msg = "Tools: dumpsys audio failed: no stream volumes in its output".to_owned();
        let set = |s: &mut State| {
            s.status = Some(msg.clone());
            s.status_device = Some((udid.clone(), msg.clone()));
        };
        set(&mut s);
        assert!(!s.drop_stale_device_status() && s.status.is_some(), "a running, selected device keeps it");
        s.stop_started(&udid);
        assert_eq!(s.status, None, "the device is shutting down");
        set(&mut s);
        s.stop_finished(&udid, true);
        assert!(s.drop_stale_device_status() && s.status.is_none(), "and stopped");
        let mut s = init();
        demo(&mut s);
        set(&mut s);
        s.selected = Some("pixel_9".into());
        assert!(s.drop_stale_device_status() && s.status.is_none(), "another device selected");
        // An untagged status line stays while a tagged one is held for a running device.
        let mut s = init();
        demo(&mut s);
        set(&mut s);
        s.status = Some("Wait for x".into());
        assert!(!s.drop_stale_device_status() && s.status.is_some(), "other status lines stay");
        s.selected = Some("pixel_9".into());
        assert!(!s.drop_stale_device_status() && s.status.is_some() && s.status_device.is_none(), "the tag goes, an untagged line stays");

        // A job's error belongs to the device it ran on, not the one on screen when it ended.
        let mut s = init();
        demo(&mut s);
        let note = |device: Option<&str>| debug::Note { device: device.map(str::to_owned), msg: "boom".into() };
        s.selected = Some("pixel_9".into());
        let n = note(Some(&udid));
        s.status_device = n.device.map(|u| (u, n.msg.clone()));
        s.status = Some(n.msg);
        assert!(s.drop_stale_device_status() && s.status.is_none(), "A's error isn't B's");
        // A success has no device, so it survives the device stopping.
        let n = note(None);
        s.status_device = n.device.map(|u| (u, n.msg.clone()));
        s.status = Some("recording to /tmp/x.mp4".into());
        s.stop_started("pixel_9");
        assert!(!s.drop_stale_device_status() && s.status.is_some(), "a success line survives");

        // Choosing another device answers the "waiting for" line.
        let mut s = init();
        s.status = Some("SIMEE_DEVICE: waiting for `x`".into());
        s.status_device = None;
        let mut rt = Runtime::new(s, view::view, (1000.0, 700.0), Env::new(true, 2.0));
        rt.poll = Some(poll);
        rt.update(|s, _| s.actions.push(Action::Select("pixel_9".into())));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.status, None, "selecting a device answers the waiting line");
    }

    /// #1504: the environment caption and the record button share the stage's bottom: the caption
    /// wraps left of the button, whatever the stage's width.
    #[test]
    fn the_environment_caption_clears_the_record_button() {
        for size in [(1340.0, 870.0), (1000.0, 700.0), (360.0, 700.0)] {
            let mut s = init();
            iphone_3d(&mut s);
            s.scene.envfx.fix(&sim_body::environment::Settings { name: "daylight".into(), ..Default::default() });
            s.scene.envfx.set_hud("16.0 ms avg · p95 16.5 · 62 fps · high");
            let mut rt = Runtime::new(s, view::view, size, Env::new(true, 2.0));
            rt.poll = Some(poll);
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            let (hud, bar) = (hinge_el(&rt, scene::environment::HUD_KEY).target, hinge_el(&rt, record::BAR_KEY).target);
            let (beside, above) = (hud[0] + hud[2] <= bar[0], hud[1] + hud[3] <= bar[1]);
            assert!(beside || above, "the caption {hud:?} clears the record bar {bar:?} at {size:?}");
            assert!(hud[0] >= 0.0 && hud[0] + hud[2] <= size.0, "the caption {hud:?} stays on the stage at {size:?}");
        }
    }

    /// #1465: the HUD's sky word follows cloud cover on a clear day, as drawn.
    #[test]
    fn the_environment_hud_names_the_cloud_cover() {
        for (cover, word) in [(0.0, ", clear,"), (0.5, ", partly cloudy,"), (0.9, ", overcast,")] {
            let mut s = init();
            iphone_3d(&mut s);
            s.scene.envfx.fix(&sim_body::environment::Settings { name: "sunlight".into(), cloud_cover: Some(cover), ..Default::default() });
            s.scene.envfx.set_hud("16.0 ms avg · p95 16.5 · 62 fps · high");
            let mut rt = Runtime::new(s, view::view, (1340.0, 870.0), Env::new(true, 2.0));
            rt.frame(0.0);
            let said = hinge_el(&rt, "env-hud-scene").text.unwrap_or_default();
            assert!(said.contains(word), "cloud cover {cover}: {said}");
        }
    }

    #[test]
    fn typing_on_the_focused_screen_queues_keystrokes() {
        let mut rt = runtime(demo);
        press(&mut rt, "device-screen");
        rt.state.inputs.clear();
        rt.key(KeyEvent::from(Key::Text("a".into())));
        rt.key(KeyEvent::from(Key::Enter));
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.inputs.len(), 2, "{:?}", rt.state.inputs);
        assert!(matches!(&rt.state.inputs[0], Input::Key(KeyAction::Strokes(s)) if s[0].usage == 0x04));
    }

    /// #1959: a click on the screen moves the keyboard from the sidebar's search to the device,
    /// so what is typed next reaches the device and not the query.
    #[test]
    fn a_click_on_the_screen_takes_the_keyboard_from_the_search() {
        let mut rt = runtime(demo);
        rt.on_key = Some(on_key);
        rt.key(cmd('k'));
        rt.frame(1.0 / 60.0);
        for c in "iphone".chars() {
            rt.key(KeyEvent::from(Key::Text(c.to_string())));
        }
        assert!(rt.state.list.search.focused);
        press(&mut rt, "device-screen");
        rt.state.inputs.clear();
        for c in "9235552418".chars() {
            rt.key(KeyEvent::from(Key::Text(c.to_string())));
        }
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.list.search.text, "iphone", "the query is left alone");
        assert_eq!(rt.state.inputs.len(), 10, "{:?}", rt.state.inputs);
    }

    /// #1959: host keys on the focused screen become the strokes sent to the device, in order:
    /// the digits, shifted letters and punctuation, and the editing keys with their shift.
    #[test]
    fn host_typing_on_the_screen_queues_the_strokes_for_each_key() {
        let mut rt = runtime(demo);
        press(&mut rt, "device-screen");
        rt.state.inputs.clear();
        for c in "9235552418hello, World!".chars() {
            rt.key(KeyEvent::from(Key::Text(c.to_string())));
        }
        let mut shift_left = KeyEvent::from(Key::Left);
        shift_left.mods.shift = true;
        for k in [KeyEvent::from(Key::Backspace), KeyEvent::from(Key::Tab), shift_left, KeyEvent::from(Key::Enter)] {
            rt.key(k);
        }
        rt.frame(1.0 / 60.0);
        let strokes: Vec<_> = rt
            .state
            .inputs
            .iter()
            .flat_map(|i| match i {
                Input::Key(KeyAction::Strokes(s)) => s.clone(),
                other => panic!("not a keystroke: {other:?}"),
            })
            .collect();
        let typed: String = "9235552418hello, World!".chars().collect();
        assert_eq!(&strokes[..typed.len()], &typed.chars().map(|c| sim_core::hid::keystroke(c).unwrap()).collect::<Vec<_>>()[..]);
        let editing: Vec<_> = strokes[typed.len()..].iter().map(|s| (s.usage, s.shift)).collect();
        // An iPhone keeps its named keys plain: Shift+← is ← there.
        assert_eq!(editing, [(0x2a, false), (0x2b, false), (0x50, false), (sim_core::hid::KEY_RETURN, false)]);
    }

    /// #1959: on an Android screen the host's Shift stays on a named key, so Shift+← selects.
    #[test]
    #[cfg(unix)]
    fn android_named_keys_keep_the_hosts_shift() {
        let (dir, _lines) = recording_display("shift");
        let mut rt = runtime(android_scene);
        rt.update(|s, _| {
            let console =
                work::Worker::start("test-console", android::lookup(sim_android::Android::default(), "pixel_9".into()), s.outbox.clone());
            s.screen = Some(android::Screen::connect("pixel_9", dir.clone(), 1080, console).expect("connect"));
        });
        rt.frame(1.0 / 60.0);
        press(&mut rt, "device-screen");
        rt.state.inputs.clear();
        for (key, shift) in [(Key::Left, true), (Key::Tab, true), (Key::Left, false)] {
            let mut k = KeyEvent::from(key);
            k.mods.shift = shift;
            rt.key(k);
        }
        rt.frame(1.0 / 60.0);
        let shifts: Vec<_> = rt
            .state
            .inputs
            .iter()
            .map(|i| match i {
                Input::Key(KeyAction::Strokes(s)) => (s[0].usage, s[0].shift),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(shifts, [(0x50, true), (0x2b, true), (0x50, false)]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// #1959: a long clipboard isn't cut at the stroke queue's limit: ⌘V hands the whole text to the
    /// console worker's `type`, and one over the API's cap says so.
    #[test]
    fn a_paste_over_the_stroke_queue_is_not_cut_and_one_over_the_cap_says_so() {
        let mut rt = runtime(android_scene);
        let long = "x".repeat(sim_core::paste::MAX_TYPE_CHARS + 1);
        rt.update(|s, _| android_paste(s, &long));
        assert!(rt.state.status.as_deref().is_some_and(|m| m.contains("5000")), "{:?}", rt.state.status);
        assert!(rt.state.inputs.is_empty(), "no keystrokes were queued from the clipboard");
    }

    /// #1959, on an Android scene with a real screen over a fake display socket: from the search
    /// box (⌘K, a query typed) or not, flat or in the 3D view, a click on the screen and then the
    /// number row's digits reach the socket as the number row's evdev keys, in order.
    #[test]
    #[cfg(unix)]
    fn host_digits_over_an_android_canvas_reach_the_display_socket() {
        for (case, search, view3d) in [("flat", false, false), ("search", true, false), ("3d", false, true), ("3d-search", true, true)] {
            let (dir, lines) = recording_display(&format!("digits-{case}"));
            let mut rt = polled_runtime(android_scene);
            rt.on_key = Some(on_key);
            rt.update(|s, _| {
                s.offline = false;
                s.offline_screen = false;
                if view3d {
                    s.scene.view3d = scene::Toggle { on: true, supported: true, ..scene::Toggle::default() };
                }
                let console = work::Worker::start(
                    "test-console",
                    android::lookup(sim_android::Android::default(), "pixel_9".into()),
                    s.outbox.clone(),
                );
                s.screen = Some(android::Screen::connect("pixel_9", dir.clone(), 1080, console).expect("connect"));
            });
            rt.frame(1.0 / 60.0);
            if search {
                rt.key(cmd('k'));
                rt.frame(1.0 / 60.0);
                for c in "iphone".chars() {
                    rt.key(KeyEvent::from(Key::Text(c.to_string())));
                }
            }
            press(&mut rt, if view3d { "scene-3d" } else { "device-screen" });
            for c in "9235552418".chars() {
                rt.key(KeyEvent::from(Key::Text(c.to_string())));
            }
            rt.frame(1.0 / 60.0);
            let start = std::time::Instant::now();
            while lines.lock().expect("lines").iter().filter(|l| l.starts_with("key ")).count() < 10 {
                assert!(start.elapsed() < Duration::from_secs(5), "{case}: {:?}", lines.lock().expect("lines"));
                std::thread::sleep(Duration::from_millis(5));
            }
            let keys: Vec<String> = lines.lock().expect("lines").iter().filter(|l| l.starts_with("key ")).cloned().collect();
            assert_eq!(keys, ["key 10", "key 3", "key 4", "key 6", "key 6", "key 6", "key 3", "key 5", "key 2", "key 9"], "{case}");
            assert_eq!(rt.state.list.search.text, if search { "iphone" } else { "" }, "{case}: the query is untouched");
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// #1959, as seen on an API 36 AVD: a click on the device's row in the list (how a device is
    /// picked) left focus on the row, and what was typed next reached nothing (Space and Return
    /// pressed the row). Now it reaches the shown Android device from the row and with nothing
    /// focused, while the search field still keeps what is typed into it.
    #[test]
    #[cfg(unix)]
    fn typing_after_picking_the_device_in_the_list_reaches_it() {
        for case in ["row", "nothing", "search"] {
            let (dir, _lines) = recording_display(&format!("row-{case}"));
            let mut rt = runtime(android_scene);
            rt.on_key = Some(on_key);
            rt.update(|s, _| {
                let console = work::Worker::start(
                    "test-console",
                    android::lookup(sim_android::Android::default(), "pixel_9".into()),
                    s.outbox.clone(),
                );
                s.screen = Some(android::Screen::connect("pixel_9", dir.clone(), 1080, console).expect("connect"));
            });
            rt.frame(1.0 / 60.0);
            match case {
                "row" => press(&mut rt, "device-row:pixel_9"),
                "search" => {
                    rt.key(cmd('k'));
                    rt.frame(1.0 / 60.0);
                }
                _ => {}
            }
            rt.state.inputs.clear();
            let text = "9235552418 hello, World!";
            for c in text.chars() {
                rt.key(KeyEvent::from(Key::Text(c.to_string())));
            }
            rt.key(KeyEvent::from(Key::Enter));
            rt.frame(1.0 / 60.0);
            let typed: Vec<_> = rt
                .state
                .inputs
                .iter()
                .filter_map(|i| match i {
                    Input::Key(KeyAction::Strokes(s)) => Some(s[0].usage),
                    _ => None,
                })
                .collect();
            if case == "search" {
                assert!(typed.is_empty(), "{case}: {typed:?}");
                assert_eq!(rt.state.list.search.text, text, "{case}: the query takes the typing");
            } else {
                let mut want: Vec<_> = text.chars().map(|c| sim_core::hid::keystroke(c).expect("US key").usage).collect();
                want.push(sim_core::hid::KEY_RETURN);
                assert_eq!(typed, want, "{case}: the space and Return too");
                assert_eq!(rt.state.selected.as_deref(), Some("pixel_9"), "{case}: the device stays picked");
            }
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn the_stylus_hovers_where_the_pointer_is_and_leaves_with_it() {
        let mut rt = runtime(demo);
        let (x, y) = rt.find("device-screen").expect("screen");
        rt.state.inputs.clear();
        rt.pointer_move(x, y);
        rt.frame(1.0 / 60.0);
        assert!(!rt.state.inputs.iter().any(|i| matches!(i, Input::Hover(..))), "no hover with the stylus off");
        rt.update(|s, _| s.stylus.on = true);
        rt.pointer_move(x + 1.0, y);
        rt.frame(1.0 / 60.0);
        let (w, h) = rt.state.screen_size();
        let hover = rt.state.inputs.iter().find_map(|i| if let Input::Hover(hx, hy) = i { Some((*hx, *hy)) } else { None });
        let (hx, hy) = hover.expect("a hover sample");
        assert!((hx - w as f32 / 2.0).abs() < w as f32 * 0.02 && (hy - h as f32 / 2.0).abs() < h as f32 * 0.02, "{hover:?} on {w}x{h}");
        rt.pointer_leave();
        rt.frame(1.0 / 60.0);
        assert!(matches!(rt.state.inputs.last(), Some(Input::Leave)), "{:?}", rt.state.inputs);
        // Offline (no Android screen) the toggle says why it does nothing.
        rt.update(|s, _| {
            s.stylus.on = false;
            toggle_stylus(s);
        });
        assert!(!rt.state.stylus.on && rt.state.status.as_deref() == Some("The stylus needs a running Android device"));
    }

    /// Switching to another device with the stylus on takes the pen out of range on the device
    /// switched away from, rather than leaving it hovering (or touching) there.
    #[test]
    fn switching_devices_takes_the_pen_out_of_range_first() {
        use sim_core::stylus::{PenPhase, PenSample};
        let sent = Arc::new(Mutex::new(Vec::new()));
        let s2 = sent.clone();
        let pen = stylus::Pen::start(
            Box::new(move || {
                let s = s2.clone();
                Ok(Box::new(move |p: &PenSample| {
                    s.lock().expect("sent").push(p.phase);
                    Ok(())
                }) as stylus::Sink)
            }),
            work::Outbox::default(),
        );
        pen.send(PenSample::new(5, 5, PenPhase::Hover));
        let mut rt = runtime(android_scene);
        rt.update(|s, tx| {
            s.offline = false;
            (s.stylus.on, s.stylus.pen) = (true, Some(pen));
            s.actions.push(Action::Select("pixel_fold".into()));
            poll(s, 0.0, tx);
        });
        assert!(!rt.state.stylus.on && rt.state.stylus.pen.is_none(), "the stylus is off for the next device");
        let start = std::time::Instant::now();
        while sent.lock().expect("sent").len() < 2 && start.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(*sent.lock().expect("sent"), [PenPhase::Hover, PenPhase::Leave]);
    }

    #[test]
    fn landscape_tablets_fit_a_laptop_display() {
        // Phones and portrait tablets keep the full-height screen.
        let tablet = Some(FormFactor::Tablet);
        let phone = fit_window((720, 1280), Some(FormFactor::Phone), false, [0.0; 2], false);
        assert_eq!(phone.1, android::SCREEN_POINTS + FIT_CHROME_H);
        assert!(
            fit_window((1600, 2560), tablet, false, [0.0; 2], false).1 == phone.1
                && fit_window((1600, 2560), tablet, false, [0.0; 2], false).0 < MAX_WINDOW_W
        );
        // A Pixel Tablet in landscape would be 1828 points wide at full height: it is shorter.
        let (w, h) = fit_window((2560, 1600), tablet, false, [0.0; 2], false);
        assert_eq!(w, MAX_WINDOW_W);
        let screen = (w - CHROME_W, h - FIT_CHROME_H);
        assert!((screen.0 / screen.1 - 1.6).abs() < 1e-3, "the screen keeps its aspect: {screen:?}");
    }

    /// The cap is for tablets: an unfolded Pixel Fold (1.2:1), a landscape automotive screen and
    /// a TV keep the full-height screen and the window they had before it.
    #[test]
    fn only_tablets_are_shown_shorter_to_fit_a_laptop() {
        let full = |(w, h): (u32, u32)| {
            let screen_w = android::SCREEN_POINTS * w as f32 / h as f32;
            (CHROME_W + screen_w.max(420.0), android::SCREEN_POINTS + FIT_CHROME_H)
        };
        for (size, ff) in [
            ((2208, 1840), FormFactor::Foldable),
            ((1920, 1080), FormFactor::Auto),
            ((1920, 1080), FormFactor::Tv),
            ((720, 1280), FormFactor::Phone),
        ] {
            assert_eq!(fit_window(size, Some(ff), false, [0.0; 2], false), full(size), "{ff:?} {size:?}");
        }
        assert_eq!(fit_window((2208, 1840), None, false, [0.0; 2], false), full((2208, 1840)), "an unknown form factor keeps its size");
        assert_eq!(fit_window((2560, 1600), Some(FormFactor::Tablet), false, [0.0; 2], false).0, MAX_WINDOW_W);
    }

    /// #662: a capped landscape tablet's fit budgets the panes as they are. At the defaults its
    /// screen is 728 points wide; a sidebar narrowed by 100 gives it back the 828 it had, hidden
    /// gives it all of the cap but the list, and the window stays at the cap. Other devices' windows move
    /// by the panes' difference, as before.
    #[test]
    fn a_tablets_fit_gives_the_screen_what_the_panes_leave() {
        let tablet = Some(FormFactor::Tablet);
        let screen = |delta: f32| {
            let (w, h) = fit_window_for((2560, 1600), tablet, false, [0.0; 2], delta, false);
            assert_eq!(w, MAX_WINDOW_W.min(CHROME_W + delta + android::SCREEN_POINTS * 1.6), "{delta}");
            (h - FIT_CHROME_H) * 1.6
        };
        assert!((screen(0.0) - 728.0).abs() < 0.5, "{}", screen(0.0));
        assert!((screen(-100.0) - 828.0).abs() < 0.5, "{}", screen(-100.0));
        let hidden = screen(-crate::panes::INSPECTOR_DEFAULT);
        assert!((hidden - (MAX_WINDOW_W - CHROME_W + crate::panes::INSPECTOR_DEFAULT)).abs() < 0.5, "hidden: {hidden}");
        // #718: the right sidebar at its widest (1100) would leave a sliver of screen, the window
        // far under its minimum height; the screen keeps its default size and the window grows
        // wider instead, by as much as the panes did.
        let widest = crate::panes::Side::Inspector.range().max - crate::panes::INSPECTOR_DEFAULT;
        for bezel in [false, true] {
            let default = fit_window_for((2560, 1600), tablet, bezel, [0.0; 2], 0.0, false);
            let (w, h) = fit_window_for((2560, 1600), tablet, bezel, [0.0; 2], widest, false);
            assert_eq!(h, default.1, "bezel {bezel}: as tall as at the defaults");
            assert!(h >= crate::panes::MIN_WINDOW.1 - 10.0, "bezel {bezel}: {h}");
            assert!((w - (default.0 + widest)).abs() < 0.5, "bezel {bezel}: wider instead: {w}");
        }
        let phone = fit_window((720, 1280), Some(FormFactor::Phone), false, [0.0; 2], false);
        assert_eq!(fit_window_for((720, 1280), Some(FormFactor::Phone), false, [0.0; 2], -100.0, false), (phone.0 - 100.0, phone.1));
    }

    /// A device with a bezel has a band of stage around its screen: the window budgets it, so
    /// the screen is drawn as tall as it was before the bezel; a landscape tablet keeps its
    /// laptop-sized window instead, its screen narrower by the band.
    /// #506: a pair's fit never asks for more than a laptop's width. The head unit beside the
    /// phone makes the margin several screens wide, and a phone's full-height screen with that
    /// margin would be a window about 2600 points across (tablets are held the same way).
    #[test]
    fn a_pairs_fit_is_held_to_the_laptop_width() {
        let phone = Some(FormFactor::Phone);
        let bleed = [2.4, 0.18];
        let unheld = fit_window((402, 874), phone, true, bleed, false);
        assert!(unheld.0 > 1.5 * MAX_WINDOW_W, "the full-height phone with the pair's margin is {} wide", unheld.0);
        let held = fit_window((402, 874), phone, true, bleed, true);
        assert!(held.0 <= MAX_WINDOW_W + 1.0, "{held:?}");
        assert!(held.1 < unheld.1, "the screen is shown shorter instead");
        assert!(fit_window((402, 874), phone, true, [0.02; 2], true).0 < MAX_WINDOW_W, "a small margin needs no holding");
    }

    /// #655 and #662 together: a pair's window is held to the laptop width with the sidebar open
    /// too, the panes' width counted inside the cap, so the screen gives up what the panes take.
    #[test]
    fn a_pairs_fit_counts_the_open_sidebar_inside_the_cap() {
        let mut s = init();
        scene::carplay_pair_scene(&mut s);
        s.scene.view3d = scene::Toggle { on: true, supported: true, ..Default::default() };
        assert!(scene::paired(&s), "the scene is a pair");
        let open = panes::chrome_delta(&s.prefs.current, true);
        s.prefs.current.inspector.visible = false;
        let hidden = panes::chrome_delta(&s.prefs.current, true);
        assert!(hidden < open, "hiding the sidebar narrows the panes: {hidden} < {open}");
        let (size, bleed) = ((402, 874), [2.4, 0.18]);
        let phone = Some(FormFactor::Phone);
        let with = fit_window_for(size, phone, true, bleed, open, true);
        let without = fit_window_for(size, phone, true, bleed, hidden, true);
        assert!(with.0 <= MAX_WINDOW_W + 1.0 && without.0 <= MAX_WINDOW_W + 1.0, "{with:?} {without:?}");
        assert!(with.1 < without.1, "the screen is shown shorter for the sidebar: {with:?} {without:?}");
        let unheld = fit_window_for(size, phone, true, bleed, open, false);
        assert!(unheld.0 > 1.5 * MAX_WINDOW_W, "without the pair the fit is {} wide", unheld.0);
    }

    #[test]
    fn the_fitted_window_budgets_the_bezel_band() {
        let band = 2.0 * bezel::BAND;
        let phone = fit_window((720, 1280), Some(FormFactor::Phone), true, [0.0; 2], false);
        assert_eq!(phone, (CHROME_W + android::SCREEN_POINTS * 0.5625 + band, android::SCREEN_POINTS + FIT_CHROME_H + band));
        let tablet = fit_window((2560, 1600), Some(FormFactor::Tablet), true, [0.0; 2], false);
        assert_eq!(tablet.0, MAX_WINDOW_W, "a landscape tablet stays within the laptop cap");
        assert_eq!(tablet.1, (MAX_WINDOW_W - CHROME_W - band) / 1.6 + FIT_CHROME_H + band);
        // No bezel, no band: a TV is the window it had.
        assert_eq!(
            fit_window((1920, 1080), Some(FormFactor::Tv), false, [0.0; 2], false),
            (CHROME_W + android::SCREEN_POINTS * 1920.0 / 1080.0, android::SCREEN_POINTS + FIT_CHROME_H)
        );
    }

    /// In the fitted window the screen is drawn at least [`android::SCREEN_POINTS`] tall, bezel or
    /// not (the headless layout has less chrome than the app, so more).
    #[test]
    fn a_phone_with_a_bezel_is_drawn_full_height_in_its_fitted_window() {
        let mut s = init();
        android_scene(&mut s);
        let size = s.screen_size();
        let bezel = s.selected_info().and_then(controls::bezel).is_some();
        assert!(bezel);
        let window = fit_window(size, Some(FormFactor::Phone), bezel, [0.0; 2], false);
        let mut rt = Runtime::new(s, view::view, window, Env::new(true, 2.0));
        rt.frame(0.0);
        let ([_, _, w, h], _) = rt.presented("device-screen").expect("screen drawn");
        assert!(h >= android::SCREEN_POINTS - 1.0, "the band took height from the screen: {w}x{h} in {window:?}");
    }

    /// The screen's rect, and the window, when `scene`'s device is fitted (for the 3D view or not)
    /// and shown with the 3D view on or off, with the sidebar's `pane` selected. The headless layout has
    /// its own chrome around the stage, so the viewport is the fitted window moved by the
    /// difference: the stage is as big as the fit budgets.
    fn fitted_screen(scene: fn(&mut State), fit_3d: bool, show_3d: bool, pane: sidebar::PaneId) -> ([f32; 4], (f32, f32)) {
        let layout = |s: State, size: (f32, f32)| {
            let mut rt = Runtime::new(s, view::view, size, Env::new(true, 2.0));
            for _ in 0..30 {
                rt.frame(1.0 / 60.0);
            }
            rt
        };
        let mut s = init();
        scene(&mut s);
        s.scene.view3d = scene::Toggle { supported: true, ..Default::default() };
        // The headless chrome: what the window has beyond the stage.
        let probe = (1500.0, 1000.0);
        let stage = layout(s, probe).presented("device-bezel").expect("the stage").0;
        let chrome = (probe.0 - stage[2], probe.1 - stage[3]);
        let mut s = init();
        scene(&mut s);
        s.scene.view3d = scene::Toggle { on: fit_3d, supported: true, ..Default::default() };
        let bezel = s.selected_info().and_then(controls::bezel).is_some();
        let form_factor = s.selected_info().and_then(|i| i.form_factor);
        let (w, h) = fit_window(s.screen_size(), form_factor, bezel, scene::bleed(&s), false);
        s.scene.view3d.on = show_3d;
        let size = (w - CHROME_W + chrome.0, h - FIT_CHROME_H + chrome.1);
        s.prefs.current.pane = Some(pane);
        let rt = layout(s, size);
        (rt.presented("device-screen").expect("the screen").0, (w, h))
    }

    /// #634: a fitted window shows the screen at the size it has flat, in 3D face on too: the
    /// window budgets the body's bezel past the screen, so a landscape phone (Pixel 9: bleed about
    /// 5%, a margin over the 24 pt band) and a foldable keep their screen when 3D comes on. A
    /// portrait phone's bezel is inside the band, so its window is the same size either way.
    #[test]
    fn a_fitted_window_shows_the_same_screen_flat_and_in_3d() {
        let scenes = [("landscape phone", turned_scene as fn(&mut State)), ("foldable", foldable_scene), ("portrait phone", android_scene)];
        for (name, scene) in scenes {
            let (flat, flat_window) = fitted_screen(scene, false, false, sidebar::PaneId::Tools);
            let (face_on, window) = fitted_screen(scene, true, true, sidebar::PaneId::Tools);
            let what = format!("{name}: flat {flat:?} in {flat_window:?}, 3D {face_on:?} in {window:?}");
            assert!(flat[3] >= android::SCREEN_POINTS - 1.0, "{what}");
            for i in 2..4 {
                assert!((flat[i] - face_on[i]).abs() < 0.01, "{what}");
            }
            if name == "portrait phone" {
                assert_eq!(flat_window, window, "{what}");
            } else {
                assert!(window.1 > flat_window.1, "the window budgets the bezel: {what}");
            }
        }
    }

    /// A landscape tablet keeps its laptop-sized window in 3D: its screen is a little narrower
    /// there, the margin comes out of it (the window can't grow past a laptop's display).
    #[test]
    fn a_landscape_tablet_stays_within_the_laptop_cap_in_3d() {
        let (flat, flat_window) = fitted_screen(tablet_scene, false, false, sidebar::PaneId::Tools);
        let (face_on, window) = fitted_screen(tablet_scene, true, true, sidebar::PaneId::Tools);
        assert_eq!((flat_window.0, window.0), (MAX_WINDOW_W, MAX_WINDOW_W));
        assert!(face_on[2] < flat[2] && face_on[2] > flat[2] * 0.95, "flat {flat:?}, 3D {face_on:?}");
        // The budget, not the cap alone: the 3D screen is the room over the body's reach, and it
        // keeps its aspect. A fit blind to the bleed would leave the stage's margin to eat more.
        let mut s = init();
        tablet_scene(&mut s);
        s.scene.view3d = scene::Toggle { on: true, supported: true, ..Default::default() };
        let bleed = scene::bleed(&s);
        assert!(bleed[0] > 0.0, "a tablet has a body: {bleed:?}");
        let budget = (MAX_WINDOW_W - CHROME_W) / (1.0 + 2.0 * bleed[0]);
        assert!((face_on[2] - budget).abs() < 1.0, "3D screen {face_on:?} is the room over the bleed {budget}");
        assert!((face_on[2] / face_on[3] - 1.6).abs() < 1e-2, "{face_on:?}");
    }

    /// #662: the canvas holds the device alone whatever pane the sidebar shows, so the fit and
    /// the screen are the same with the Network pane (the widest content) as with Tools, flat and
    /// in 3D: nothing a pane shows takes room from the device.
    #[test]
    fn the_sidebars_pane_never_changes_the_fit_or_the_screen() {
        for show_3d in [false, true] {
            let (tools, window) = fitted_screen(turned_scene, true, show_3d, sidebar::PaneId::Tools);
            for pane in sidebar::PaneId::ALL {
                let (screen, same) = fitted_screen(turned_scene, true, show_3d, pane);
                assert_eq!((screen, same), (tools, window), "{pane:?}, 3D {show_3d}");
            }
        }
    }

    /// The window a polled runtime asked for, after its first fit (the placement is read as that
    /// size, so the window counts as fitted until a test says otherwise).
    fn fitted_runtime(scene: fn(&mut State)) -> (Runtime<State>, (f32, f32)) {
        FIT_OFFLINE.with(|c| c.set(true));
        let mut rt = polled_runtime(scene);
        rt.state.scene.view3d = scene::Toggle { supported: true, ..Default::default() };
        rt.frame(1.0 / 60.0);
        let to = rt.state.fitted_to.expect("the first fit sized the window");
        (rt, to)
    }

    const DISPLAY: (u32, u32) = (6016, 3384);

    fn toggle_3d(rt: &mut Runtime<State>) {
        rt.state.scene.view3d.on = !rt.state.scene.view3d.on;
        rt.frame(1.0 / 60.0);
    }

    /// #634: a window still at its fitted size is refit when 3D comes on (the body's bezel needs
    /// more room) and when it goes off.
    #[test]
    fn a_fitted_window_refits_when_3d_toggles() {
        let (mut rt, flat) = fitted_runtime(turned_scene);
        panes::set_test_placement(Some(flat), DISPLAY);
        toggle_3d(&mut rt);
        let grown = rt.state.fitted_to.expect("refit");
        assert!(grown.1 > flat.1, "3D budgets the bezel: {flat:?} -> {grown:?}");
        panes::set_test_placement(Some(grown), DISPLAY);
        toggle_3d(&mut rt);
        assert_eq!(rt.state.fitted_to, Some(flat), "back to the flat fit");
        panes::set_test_placement(None, DISPLAY);
    }

    /// A window the user sized is left alone, either way: the 3D margin shrinks the screen.
    #[test]
    fn a_window_the_user_sized_is_not_refit_when_3d_toggles() {
        let (mut rt, flat) = fitted_runtime(turned_scene);
        panes::set_test_placement(Some((flat.0 + 80.0, flat.1 - 40.0)), DISPLAY);
        toggle_3d(&mut rt);
        assert_eq!(rt.state.fitted_to, Some(flat), "not resized on");
        toggle_3d(&mut rt);
        assert_eq!(rt.state.fitted_to, Some(flat), "not resized off");
        // Even if the user later drags it back to the fitted size, it was never refit: it is
        // fitted again from there.
        panes::set_test_placement(Some(flat), DISPLAY);
        toggle_3d(&mut rt);
        assert!(rt.state.fitted_to.is_some_and(|to| to.1 > flat.1), "fitted again once at its fit");
        panes::set_test_placement(None, DISPLAY);
    }

    /// A device with no body has nothing for 3D to budget: toggling it never resizes.
    #[test]
    fn a_device_with_no_body_is_not_refit_when_3d_toggles() {
        fn bodyless(s: &mut State) {
            select_running(s, "no_such_device", (360, 800), Shape::Rounded);
        }
        let (mut rt, flat) = fitted_runtime(bodyless);
        panes::set_test_placement(Some(flat), DISPLAY);
        toggle_3d(&mut rt);
        assert_eq!(scene::bleed(&rt.state), [0.0; 2], "no body, no bleed");
        assert_eq!(rt.state.fitted_to, Some(flat));
        panes::set_test_placement(None, DISPLAY);
    }

    /// The saved frame the window reopened at survives the first 3D toggle.
    #[test]
    fn the_saved_frame_is_kept_through_a_3d_toggle() {
        FIT_OFFLINE.with(|c| c.set(true));
        let mut rt = polled_runtime(turned_scene);
        rt.state.scene.view3d = scene::Toggle { supported: true, ..Default::default() };
        rt.state.panes.keep_window = rt.state.selected.clone();
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.fitted_to, None, "the saved frame is kept");
        panes::set_test_placement(Some((1000.0, 700.0)), DISPLAY);
        toggle_3d(&mut rt);
        toggle_3d(&mut rt);
        assert_eq!(rt.state.fitted_to, None, "and never replaced by a fit");
        panes::set_test_placement(None, DISPLAY);
    }

    /// A refit window stays within its display's usable area (below the menu bar, above the
    /// Dock) where it can (#819).
    #[test]
    fn a_grown_window_is_held_to_its_display() {
        let (mut rt, flat) = fitted_runtime(turned_scene);
        // A display 900 points tall, less a 37-point menu bar and a 128-point Dock: 735 points
        // the 3D fit can't pass.
        let small = (2880, 1800);
        panes::set_test_placement_in(Some(flat), small, Some(((0, 74), (2880, 1470))));
        toggle_3d(&mut rt);
        let to = rt.state.fitted_to.expect("refit");
        assert!(to.1 <= 735.0 + 0.01, "{to:?}");
        panes::set_test_placement(None, DISPLAY);
    }

    /// #819: the fit is held to the work area Rune reports, wherever the Dock is, and to the
    /// whole display where none is reported; never below the window's floor.
    #[test]
    fn a_fit_is_held_to_the_work_area() {
        fn placement(work_area: Option<((i32, i32), (u32, u32))>) -> rune::WindowPlacement {
            rune::WindowPlacement {
                position: (0, 0),
                content_position: (0, 0),
                content_size: (1600, 1200),
                scale: 2.0,
                maximized: false,
                minimized: false,
                full_screen: false,
                restore: None,
                display: Some(((0, 0), (2880, 1800))),
                work_area,
            }
        }
        let big = (3000.0, 3000.0);
        // A Dock on the left, 200 points wide, under a 37-point menu bar.
        let left_dock = placement(Some(((400, 74), (2480, 1726))));
        assert_eq!(fit_on_display(big, Some(&left_dock)), (1240.0, 863.0));
        assert_eq!(fit_on_display(big, Some(&placement(None))), (1440.0, 900.0), "the whole display");
        assert_eq!(fit_on_display((800.0, 600.0), Some(&left_dock)), (800.0, 600.0), "a fit that fits is kept");
        let tiny = placement(Some(((0, 0), (400, 400))));
        assert_eq!(fit_on_display(big, Some(&tiny)), (420.0, 420.0), "the floor");
        assert_eq!(fit_on_display(big, None), big, "no window to read");
    }

    /// #809: a phone shown in landscape is fitted within a small display on its first fit, not
    /// only on a refit, on iOS and Android.
    #[test]
    fn a_landscape_phone_s_first_fit_is_held_to_its_display() {
        fn landscape_iphone(s: &mut State) {
            demo(s);
            s.offline_size = (874, 402);
        }
        // A display 1440 by 900 points at 2x.
        let small = (2880, 1800);
        for (name, scene) in [("iOS", landscape_iphone as fn(&mut State)), ("Android", turned_scene)] {
            FIT_OFFLINE.with(|c| c.set(true));
            let mut rt = polled_runtime(scene);
            let size = rt.state.screen_size();
            assert!(size.0 > size.1, "{name}: landscape {size:?}");
            let unbounded = fit_window(size, Some(FormFactor::Phone), false, scene::fit_bleed(&rt.state), false);
            assert!(unbounded.0 > 1440.0, "{name}: the unbounded fit passes the display: {unbounded:?}");
            // Its usable area: 1240 by 863 points, beside a Dock on the left (#819).
            panes::set_test_placement_in(Some((800.0, 600.0)), small, Some(((400, 74), (2480, 1726))));
            rt.frame(1.0 / 60.0);
            let to = rt.state.fitted_to.expect("the first fit sized the window");
            panes::set_test_placement(None, DISPLAY);
            assert!(to.0 <= 1240.0 + 0.01 && to.1 <= 863.0 + 0.01, "{name}: {to:?}");
        }
    }

    #[test]
    fn the_gpu_backend_setting_names_either_backend() {
        assert_eq!(gpu_backend(Some("wgpu")), Ok(Some(rune::GpuBackend::Wgpu)));
        assert_eq!(gpu_backend(Some(" WGPU ")), Ok(Some(rune::GpuBackend::Wgpu)));
        assert_eq!(gpu_backend(Some("metal")), Ok(Some(rune::GpuBackend::Metal)));
    }

    /// Unset, empty or misspelt, the window keeps Rune's default (its native Metal backend on macOS).
    #[test]
    fn without_a_valid_gpu_backend_setting_the_default_stays() {
        assert_eq!(gpu_backend(None), Ok(None));
        assert_eq!(gpu_backend(Some("")), Ok(None));
        let err = gpu_backend(Some("vulkan")).expect_err("unknown backend");
        assert!(err.contains("SIMEE_GPU_BACKEND") && err.contains("vulkan"), "{err}");
    }

    /// What the panes show: the list, the panel, and resource mode in the list.
    fn panes_shown(rt: &Runtime<State>) -> (bool, bool, bool) {
        let on = |k: &str| rt.find(k).is_some();
        (on("device-list"), on("inspector-bar"), on("resources-host"))
    }

    /// #559, #560, #561: with the panel hidden and the list in resource mode, a selection change, a
    /// boot from here finishing (and the rescan after it), a periodic scan and an admission
    /// check that asks change neither, and log nothing.
    #[test]
    fn scans_boots_selections_and_admission_leave_the_panes_alone() {
        let boots = FakeBoots::default();
        let mut rt = booting_runtime(&boots, hold);
        rt.on_key = Some(on_key);
        rt.key(KeyEvent { key: Key::Command('i'), mods: rune::Mods { cmd: true, alt: true, ..rune::Mods::default() } });
        rt.key(KeyEvent { key: Key::Command('r'), mods: rune::Mods { cmd: true, alt: true, ..rune::Mods::default() } });
        rt.frame(1.0 / 60.0);
        assert_eq!(panes_shown(&rt), (true, false, true), "panel hidden, resource mode on");
        let logged = rt.state.panes.changes.clone();
        assert_eq!(logged.len(), 2, "{logged:?}");
        assert!(logged.iter().all(|c| c.cause == panes::Cause::Key));
        // A selection change, to a device with no screen.
        rt.state.actions.push(Action::Select("B2".into()));
        rt.frame(1.0 / 60.0);
        assert_eq!(panes_shown(&rt), (true, false, true), "a selection");
        // A periodic scan that changes the list.
        let mut devices = rt.state.devices.clone();
        devices.push(android_info("lane-x-1", FormFactor::Phone, "android-36;google_apis", DeviceState::Shutdown));
        rt.update(move |s, _| {
            s.apply_scan(scan::Scan { devices, ..scan::Scan::default() });
        });
        rt.frame(1.0 / 60.0);
        assert_eq!(panes_shown(&rt), (true, false, true), "a rescan");
        // An admission check that holds: its sheet asks, and is canceled.
        rt.state.admission = admission::Gate::with_call(hold);
        rt.state.actions.push(Action::Boot("B2".into()));
        until(&mut rt, "the sheet", |rt| rt.state.admission.sheet.is_some());
        assert_eq!(panes_shown(&rt), (true, false, true), "the admission sheet");
        admission::choose(&mut rt.state, admission::Choice::BootAnyway);
        rt.frame(1.0 / 60.0);
        // A boot from here finishing, and the rescan after it.
        until(&mut rt, "booting", |rt| rt.state.jobs.booting("B2"));
        rt.update(|s, _| s.devices.iter_mut().filter(|d| d.udid == "B2").for_each(|d| d.state = DeviceState::Booted));
        boots.release("B2", Ok(()));
        until(&mut rt, "booted", |rt| !rt.state.jobs.any());
        assert_eq!(panes_shown(&rt), (true, false, true), "a boot finishing");
        assert_eq!(rt.state.panes.changes, logged, "nothing but the two keys changed the panes");
        assert!(!rt.state.prefs.current.inspector.visible && panes::ViewItem::Resources.on(&rt.state));
    }

    /// The panel shows whether or not a screen does: selecting a shut-down device keeps it, with
    /// a note, and the Resources toggle stays in reach. Its tab bar stays too
    /// (#662): each pane says why it's empty.
    #[test]
    fn the_panel_stays_with_no_device_on_screen() {
        let mut rt = polled_runtime(demo);
        assert!(rt.find("pane-host").is_some() && rt.find("ios-tools").is_some());
        rt.state.offline_screen = false;
        rt.state.actions.push(Action::Select("B2".into()));
        rt.frame(1.0 / 60.0);
        assert!(rt.find("pane-host").is_some() && rt.find("sidebar-tabs").is_some() && rt.find("ios-tools").is_none());
        assert!(rt.find("pane-no-device").is_some(), "the pane says why it's empty");
        assert!(rt.find("resources-toggle").is_some());
        assert!(rt.find("inspector-toggle").is_some() && rt.find("sidebar-toggle").is_some());
        assert!(rt.state.panes.changes.is_empty());
    }

    /// #571: Return boots the match the list showed first, even when a scan lists a better one
    /// before it's pressed (a farm lane's new AVD), with no arrow key pressed in between.
    #[test]
    fn return_boots_the_first_match_shown_after_a_rescan_lists_a_better_one() {
        let boots = FakeBoots::default();
        let mut rt = booting_runtime(&boots, admit);
        rt.on_key = Some(on_key);
        rt.key(cmd('k'));
        for c in "pixel_f".chars() {
            rt.key(KeyEvent::from(Key::Text(c.to_string())));
        }
        rt.frame(1.0 / 60.0);
        let first = rt.state.devices[list::order(&rt.state)[0]].udid.clone();
        assert_eq!(first, "pixel_fold");
        rt.update(|s, _| s.devices.insert(0, android_info("pixel_f", FormFactor::Phone, "android-36;google_apis", DeviceState::Shutdown)));
        let order = list::order(&rt.state);
        assert_eq!(rt.state.devices[order[0]].udid, "pixel_f", "the new AVD ranks first");
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.devices[list::highlighted(&rt.state).expect("a match")].udid, "pixel_fold", "the highlight stays");
        rt.key(KeyEvent::from(Key::Enter));
        rt.frame(1.0 / 60.0);
        assert_eq!(boots.booted(), ["pixel_fold"]);
        boots.release("pixel_fold", Ok(()));
        until(&mut rt, "booted", |rt| !rt.state.jobs.any());
    }

    /// #571: a row's keys can't be a fixed key's or another row's, whatever the AVD is named.
    #[test]
    fn row_keys_never_collide_with_fixed_keys_or_each_other() {
        let mut rt = polled_runtime(demo);
        for name in ["screen", "title", "list", "x", "x-mark", "x-platform"] {
            rt.state.devices.push(android_info(name, FormFactor::Phone, "android-36;google_apis", DeviceState::Shutdown));
        }
        rt.frame(1.0 / 60.0);
        let keys: Vec<String> = rt.elements().into_iter().filter_map(|e| e.key).collect();
        let mut unique = keys.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), keys.len(), "every key is one element's");
        assert!(rt.find("device-row:screen").is_some() && rt.find("device-screen").is_some());
        assert!(rt.find("device-row:x-mark").is_some() && rt.find("device-mark:x").is_some());
    }

    /// #571: Boot on a device that's booting already (started elsewhere) says so.
    #[test]
    fn boot_on_a_booting_device_says_it_is_already_booting() {
        let boots = FakeBoots::default();
        let mut rt = booting_runtime(&boots, admit);
        rt.state.devices.iter_mut().filter(|d| d.udid == "B2").for_each(|d| d.state = DeviceState::Booting);
        rt.state.actions.push(Action::Select("B2".into()));
        rt.frame(1.0 / 60.0);
        press(&mut rt, "boot-button");
        assert!(boots.booted().is_empty());
        assert_eq!(rt.state.status.as_deref(), Some("iPhone 17 Pro Max is already booting"));
    }

    /// The whole window as the app draws it (the admission sheet included), polled, with boots
    /// that wait for the test and the check `call` on its own thread as in the live window.
    fn sheet_runtime(boots: &FakeBoots, call: admission::Call) -> Runtime<State> {
        let mut s = init();
        demo(&mut s);
        let mut rt = Runtime::new(s, admission::view, (1240.0, 870.0), Env::new(true, 2.0));
        rt.poll = Some(poll);
        rt.frame(0.0);
        rt.state.offline_screen = false;
        rt.state.booter = Some(boots.booter());
        rt.state.admission = admission::Gate::with_call(call);
        rt.state.admission.connect(Arc::new(|| {}));
        rt
    }

    /// Clicks `row` and waits for the threaded check's sheet.
    fn click_for_sheet(rt: &mut Runtime<State>, row: &str) {
        press(rt, row);
        until(rt, &format!("the sheet for {row} ({:?})", rt.state.status), |rt| rt.state.admission.sheet.is_some());
        rt.frame(1.0 / 60.0);
    }

    /// #585: "Don't ask again" ticked and then Cancel (or Escape) remembers nothing. The next
    /// boot of that kind (the same device clicked again, or its Boot button) shows the sheet
    /// again; nothing boots; and the status line says what happened at every step.
    #[test]
    fn dont_ask_again_with_cancel_remembers_nothing() {
        let boots = FakeBoots::default();
        let mut rt = sheet_runtime(&boots, hold);
        for round in 0..3 {
            click_for_sheet(&mut rt, "device-row:C3");
            press(&mut rt, "admission-dont-ask");
            assert!(rt.state.admission.sheet.as_ref().is_some_and(|s| s.dont_ask), "ticked");
            if round == 1 {
                rt.key(KeyEvent::from(Key::Escape));
                rt.frame(1.0 / 60.0);
            } else {
                press(&mut rt, "admission-cancel");
            }
            assert!(rt.state.admission.sheet.is_none() && !rt.state.admission.busy(), "round {round}: nothing waits");
            assert!(rt.state.admission.skip.is_empty(), "round {round}: nothing remembered");
            assert_eq!(rt.state.status.as_deref(), Some("Boot canceled: the host says hold. The next boot asks again"));
        }
        // The Boot button asks again too, and another iPhone (the same kind) is asked about.
        press(&mut rt, "boot-button");
        until(&mut rt, "the Boot button's sheet", |rt| rt.state.admission.sheet.is_some());
        rt.update(|s, _| admission::choose(s, admission::Choice::Cancel));
        rt.frame(1.0 / 60.0);
        click_for_sheet(&mut rt, "device-row:B2");
        assert_eq!(rt.state.admission.sheet.as_ref().map(|s| s.request.devices[0].0.as_str()), Some("B2"));
        assert!(boots.booted().is_empty(), "nothing booted");
    }

    /// #585: ticked with a choice that boots, it skips the check for that kind for the rest of
    /// the session (another kind is still asked about); unticked, the next boot asks again.
    #[test]
    fn dont_ask_again_with_a_boot_skips_the_next_check_of_its_kind() {
        let boots = FakeBoots::default();
        let mut rt = sheet_runtime(&boots, hold);
        // Unticked Boot anyway: asked again next time.
        click_for_sheet(&mut rt, "device-row:C3");
        press(&mut rt, "admission-boot-anyway");
        until(&mut rt, "C3 booting", |rt| rt.state.jobs.booting("C3"));
        assert!(rt.state.admission.skip.is_empty());
        click_for_sheet(&mut rt, "device-row:B2");
        // Ticked Boot anyway: the next iPhone boots without a check.
        press(&mut rt, "admission-dont-ask");
        press(&mut rt, "admission-boot-anyway");
        until(&mut rt, "B2 booting", |rt| rt.state.jobs.booting("B2"));
        assert!(rt.state.admission.skip.contains(&(Platform::Ios, FormFactor::Phone)));
        for udid in ["B2", "C3"] {
            boots.release(udid, Ok(()));
        }
        until(&mut rt, "booted", |rt| !rt.state.jobs.any());
        rt.update(|s, _| s.devices.iter_mut().filter(|d| d.udid == "C3").for_each(|d| d.state = DeviceState::Shutdown));
        press(&mut rt, "device-row:C3");
        assert!(rt.state.admission.sheet.is_none() && !rt.state.admission.busy(), "no check");
        assert_eq!(boots.booted(), ["C3", "B2", "C3"]);
        assert!(rt.state.status.as_deref().is_some_and(|s| s.contains("don't ask again")), "{:?}", rt.state.status);
        // An iPad is another kind: asked about.
        click_for_sheet(&mut rt, "device-row:D4");
        assert_eq!(boots.booted(), ["C3", "B2", "C3"]);
    }

    /// #585: "Checking…" is for the check only. When the check admits, or the sheet's Boot anyway
    /// goes ahead, the line clears, and the sheet showing clears it too.
    #[test]
    fn checking_clears_when_a_boot_proceeds() {
        let checking = |s: &State| s.status.as_deref().is_some_and(|t| t.contains("Checking"));
        // The check admits.
        let boots = FakeBoots::default();
        let mut rt = sheet_runtime(&boots, admit);
        press(&mut rt, "device-row:C3");
        until(&mut rt, "C3 booting", |rt| rt.state.jobs.booting("C3"));
        assert!(!checking(&rt.state), "admitted: {:?}", rt.state.status);
        boots.release("C3", Ok(()));
        // The check holds: the sheet clears the line, and Boot anyway keeps it clear.
        let boots = FakeBoots::default();
        let mut rt = sheet_runtime(&boots, hold);
        click_for_sheet(&mut rt, "device-row:C3");
        assert!(!checking(&rt.state), "sheet up: {:?}", rt.state.status);
        press(&mut rt, "admission-boot-anyway");
        until(&mut rt, "C3 booting", |rt| rt.state.jobs.booting("C3"));
        assert!(!checking(&rt.state), "Boot anyway: {:?}", rt.state.status);
        boots.release("C3", Ok(()));
        // The sheet's own choice clears a stale line even when nothing else does.
        let boots = FakeBoots::default();
        let mut rt = sheet_runtime(&boots, hold);
        click_for_sheet(&mut rt, "device-row:C3");
        rt.state.status = Some("Checking whether the host can take iPhone 18 Pro…".into());
        press(&mut rt, "admission-boot-anyway");
        assert!(!checking(&rt.state), "choose: {:?}", rt.state.status);
        until(&mut rt, "C3 booting", |rt| rt.state.jobs.booting("C3"));
        boots.release("C3", Ok(()));
    }

    /// #585: while a check runs the status line says so (never the last boot's refusal), a click
    /// on another device then says why it's dropped, and once the sheet is canceled a click
    /// asks again instead of being dropped.
    #[test]
    fn a_click_while_a_check_runs_and_after_cancel_is_never_silent() {
        static GATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        fn slow(s: &mut sim_api::Session, m: &str, p: &serde_json::Value) -> Result<serde_json::Value, String> {
            let start = std::time::Instant::now();
            while !GATE.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(5) {
                std::thread::sleep(Duration::from_millis(1));
            }
            hold(s, m, p)
        }
        let boots = FakeBoots::default();
        let mut rt = sheet_runtime(&boots, slow);
        rt.state.status = Some("Boot canceled: the host says hold. The next boot asks again".into());
        press(&mut rt, "device-row:C3");
        glide(&mut rt);
        assert!(rt.state.admission.busy() && rt.state.admission.sheet.is_none(), "the check runs");
        assert_eq!(rt.state.status.as_deref(), Some("Checking whether the host can take iPhone 18 Pro…"));
        press(&mut rt, "device-row:B2");
        assert_eq!(rt.state.status.as_deref(), Some("iPhone 17 Pro Max not booted: the admission check for iPhone 18 Pro is still open"));
        GATE.store(true, Ordering::Release);
        until(&mut rt, "the sheet", |rt| rt.state.admission.sheet.is_some());
        rt.frame(1.0 / 60.0);
        press(&mut rt, "admission-cancel");
        glide(&mut rt);
        click_for_sheet(&mut rt, "device-row:B2");
        assert_eq!(rt.state.admission.sheet.as_ref().map(|s| s.request.devices[0].0.as_str()), Some("B2"), "asked, not dropped");
        assert!(boots.booted().is_empty());
    }
}
