//! Dev overlays on the live screen (#190): a grid, the screen's keep-out (cutout and corners), a
//! ruler, and a magnifier with a color picker. The same on iOS and Android, from the Tools pane's
//! Dev overlays section and the command palette.
//!
//! - **Grid** every 8 points (or pixels: the unit switches), and the **safe area**: the cutout and
//!   the corners of simee's screen model ([`sim_core::overlay::Keepout`]), or on an iPhone or iPad
//!   iOS has reported, iOS's own cutout and safe-area insets ([`sim_core::ios_display`]). Both
//!   are laid out as fractions of the screen, so they sit right from the first frame and follow a
//!   resize.
//! - **Ruler:** with it on, a drag on the screen measures instead of touching: pixels, points and
//!   the angle, each end snapped to the nearest strong edge ([`sim_core::overlay::snap`]).
//! - **Magnifier:** with it on, a loupe follows the pointer at 4, 8 or 16 points per device
//!   pixel, and a click picks the pixel's color (hex, RGB, HSL). A second pick gives the two
//!   colors' WCAG contrast; a third starts a new pair. A swatch's press copies its hex.
//!
//! All of it is drawn by Rune over the screen, never into the device's frames (screenshots,
//! streams and recordings don't have it), and the layers over the screen are inert. The loupe
//! draws the screen again, larger and point-sampled: Android's shown pixels, upright or turned,
//! and on iOS the live zero-copy native surface itself (Rune point-samples a native surface under
//! `image_filter(Nearest)` since rune#2823, so the loupe copies nothing and shows the screen as it
//! is now). Pixels are read only for a press in ruler or magnifier mode, for a snap or a pick: one
//! capture (iOS) or one read of the shown frame (Android), kept until the next press and dropped
//! by Clear, a device switch, or the overlays hiding. The ruler, the picks and the loupe belong to the
//! device they were taken on: a device switch drops them, so a reading is never relabeled with
//! another device's density (#1862). Off, none of it is built, sampled or polled. It is the
//! main window's: pop-outs don't show it. The 3D view does: its screen texture is the flat
//! screen element, layers included, and its pointer reaches `on_point` through the projection.

use rune::tok::{radius, type_};
use rune::{Color, Drag, El, Icon, ImageFilter, Phase, Pixels, PointerEvent, SurfaceFit, Tx, col, el, row, text};
use sim_core::contrast::Rgb;
use sim_core::frame::Frame;
use sim_core::overlay::{self as geo, Keepout, Rect, Unit};
use sim_core::rotation::Rotation;

use crate::registry::Context;
use crate::tools::{Does, Look, Switch, Tool};
use crate::{Action, State};

/// The Tools pane's section.
pub const SECTION: &str = "dev-overlays";
/// The loupe's side, in points.
pub const LOUPE: f32 = 128.0;
/// How far the loupe sits from the pointer, in points.
const LOUPE_GAP: f32 = 18.0;
/// The magnifier's zooms: points per device pixel.
pub const ZOOMS: [u32; 3] = [4, 8, 16];
/// The record bar's height: its 30-point button and 5 points of padding above and below.
const RECORD_BAR_H: f32 = 40.0;

/// The readout's key, and its inset from the stage's corner.
pub const READOUT: &str = "overlay-readout";
const INSET: f32 = 8.0;

/// What a drag on the screen does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// Touches the device.
    #[default]
    Touch,
    Ruler,
    Loupe,
}

/// A change to the overlays: what their tools do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Grid,
    GridUnit,
    SafeArea,
    Ruler,
    Loupe,
    /// The magnifier's next zoom.
    Zoom,
    /// Forgets the ruler and the picked colors.
    Clear,
}

/// The frame a press read, upright, and the device it was read from. Kept as Rune pixels, so a
/// pick or a snap reads it in place.
#[derive(Clone, Debug)]
struct Snapshot {
    udid: String,
    pixels: Pixels,
}

/// The overlays' state, the main window's.
#[derive(Clone, Debug)]
pub struct Overlays {
    pub grid: bool,
    pub unit: Unit,
    /// The grid's step in `unit`.
    pub step: f32,
    pub safe_area: bool,
    pub mode: Mode,
    /// The ruler's ends, screen pixels.
    pub ruler: Option<[(f32, f32); 2]>,
    /// The pointer over the screen in magnifier mode: screen pixels.
    pub pointer: Option<(f32, f32)>,
    /// Points per device pixel in the loupe: one of [`ZOOMS`].
    pub zoom: u32,
    /// The picked colors: none, one, or a pair to compare.
    pub picks: Vec<Rgb>,
    /// The frame the last press read.
    snapshot: Option<Snapshot>,
    /// The device the ruler, the picks and the loupe's pointer were taken on (#1862): another
    /// device's are never drawn, and go at the next poll, so a reading is never relabeled with a
    /// density its device never had.
    marks_of: Option<String>,
}

impl Default for Overlays {
    fn default() -> Overlays {
        Overlays {
            grid: false,
            unit: Unit::Pt,
            step: 8.0,
            safe_area: false,
            mode: Mode::Touch,
            ruler: None,
            pointer: None,
            zoom: 8,
            picks: Vec::new(),
            snapshot: None,
            marks_of: None,
        }
    }
}

impl Overlays {
    /// Whether anything is drawn or a drag is taken.
    pub fn any(&self) -> bool {
        self.grid || self.safe_area || self.mode != Mode::Touch
    }

    /// Whether a command's tool is running: the one answer the Tools pane's buttons, the stage's
    /// label ([`Overlays::summary`]) and the drawing read. The magnifier's zoom and Clear are
    /// steps, not switches, so they never read on.
    pub fn on(&self, c: Command) -> bool {
        match c {
            Command::Grid => self.grid,
            Command::GridUnit => self.grid && self.unit == Unit::Px,
            Command::SafeArea => self.safe_area,
            Command::Ruler => self.mode == Mode::Ruler,
            Command::Loupe => self.mode == Mode::Loupe,
            Command::Zoom | Command::Clear => false,
        }
    }

    /// One line of what is on: `Grid 8 pt · Safe area · Ruler`.
    pub fn summary(&self) -> String {
        let mut on = Vec::new();
        if self.grid {
            on.push(format!("Grid {} {}", self.step, self.unit.label()));
        }
        if self.safe_area {
            on.push("Safe area".to_owned());
        }
        match self.mode {
            Mode::Ruler => on.push("Ruler: drag to measure".to_owned()),
            Mode::Loupe => on.push(format!("Magnifier {}x: click to pick", self.zoom)),
            Mode::Touch => {}
        }
        on.join(" · ")
    }
}

/// Runs a command.
pub fn apply(s: &mut State, c: Command) {
    let o = &mut s.overlays;
    let mode = |o: &mut Overlays, m: Mode| {
        o.mode = if o.mode == m { Mode::Touch } else { m };
        o.pointer = None;
        if o.mode == Mode::Touch {
            o.snapshot = None;
        }
    };
    match c {
        Command::Grid => o.grid = !o.grid,
        Command::GridUnit => o.unit = o.unit.other(),
        Command::SafeArea => o.safe_area = !o.safe_area,
        Command::Ruler => mode(o, Mode::Ruler),
        Command::Loupe => mode(o, Mode::Loupe),
        Command::Zoom => o.zoom = ZOOMS[(ZOOMS.iter().position(|&z| z == o.zoom).unwrap_or(0) + 1) % ZOOMS.len()],
        Command::Clear => {
            (o.ruler, o.picks, o.snapshot, o.marks_of) = (None, Vec::new(), None, None);
        }
    }
}

/// Whether the overlays show: a screen on the main window's stage, flat or in the 3D view (whose
/// screen texture is the flat screen element, so the layers drawn over it land on the body).
pub fn shown(s: &State) -> bool {
    let popped = s.selected.as_deref().is_some_and(|u| s.popouts.is_open(u));
    s.overlays.any() && s.showing_screen() && !popped
}

/// Whether a press or the pointer over the screen is the overlays' (ruler or magnifier mode)
/// rather than the device's: then no touch, edge swipe or stylus hover reaches it.
pub fn takes_pointer(s: &State) -> bool {
    s.overlays.mode != Mode::Touch && shown(s)
}

/// Each poll: drops the snapshot once nothing can read it (the overlays hidden or back to
/// touch) or it is another device's, and the ruler, the picks and the loupe's pointer once
/// another device is selected (#1862).
pub fn tidy(s: &mut State) {
    if s.overlays.snapshot.is_some() && (!takes_pointer(s) || snapshot_of(s).is_none()) {
        s.overlays.snapshot = None;
    }
    if !marks_shown(s) {
        let o = &mut s.overlays;
        (o.ruler, o.picks, o.pointer, o.marks_of) = (None, Vec::new(), None, None);
    }
}

/// Whether the ruler, the picks and the loupe's pointer are the selected device's: nothing taken,
/// or taken on it.
fn marks_shown(s: &State) -> bool {
    s.overlays.marks_of.is_none() || s.overlays.marks_of == s.selected
}

/// The ruler, the picks or the loupe's pointer were just taken on the selected device.
fn mark(s: &mut State) {
    if !marks_shown(s) {
        let o = &mut s.overlays;
        (o.ruler, o.picks, o.pointer) = (None, Vec::new(), None);
    }
    s.overlays.marks_of = s.selected.clone();
}

/// The snapshot, if it is the selected device's.
fn snapshot_of(s: &State) -> Option<&Snapshot> {
    s.overlays.snapshot.as_ref().filter(|sn| s.selected.as_deref() == Some(sn.udid.as_str()))
}

/// `f` on the selected device's snapshot, with screen pixel `p` scaled to the snapshot's own
/// size and that scale (snapshot pixels per screen pixel): emu streams a large screen downscaled,
/// and just after a rotation the shown frame is still the old one.
fn read<R>(s: &State, p: (f32, f32), f: impl FnOnce(geo::Image<'_>, (f32, f32), (f32, f32)) -> R) -> Option<R> {
    let (w, h) = s.screen_size();
    snapshot_of(s)?.pixels.with_rgba(|width, height, rgba| {
        let k = (width as f32 / w.max(1) as f32, height as f32 / h.max(1) as f32);
        f(geo::Image { width, height, rgba }, (p.0 * k.0, p.1 * k.1), k)
    })
}

// ----- the tools --------------------------------------------------------------------------------

/// The grid icon.
pub static GRID: Icon = Icon {
    name: "simee-grid",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><rect x="3.5" y="3.5" width="17" height="17" rx="2"/><path d="M9.2 3.5v17M14.8 3.5v17M3.5 9.2h17M3.5 14.8h17"/></g>"#,
};
/// A ruler.
pub static RULER: Icon = Icon {
    name: "simee-ruler",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M3 16.5 16.5 3 21 7.5 7.5 21 3 16.5Z"/><path d="m7 12.5 2 2M10 9.5l1.5 1.5M13 6.5l2 2"/></g>"#,
};
/// A loupe.
pub static LOUPE_ICON: Icon = Icon {
    name: "simee-loupe",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><circle cx="10.5" cy="10.5" r="6.5"/><path d="m15.5 15.5 5 5M10.5 8v5M8 10.5h5"/></g>"#,
};
/// A screen's safe area: a phone outline with an inner frame.
pub static SAFE: Icon = Icon {
    name: "simee-safe-area",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round"><rect x="5.5" y="2.5" width="13" height="19" rx="3"/><path d="M8.5 7h7v10h-7z" stroke-dasharray="2 1.6"/></g>"#,
};

/// The Dev overlays section's tools, on both platforms.
pub fn tools(ctx: &Context) -> Vec<Tool> {
    if ctx.platform.is_none() {
        return Vec::new();
    }
    let tool = |id: &str, label: &str, about: &str, icon: &'static Icon, c: Command| {
        let mut t = Tool::new(format!("overlay:{id}"), format!("tool-overlay-{id}"), label).about(about).section(SECTION, icon);
        t.does = Does::Act(Action::Overlay(c));
        // Zoom and Clear never read on, but share the row with the switches.
        t.look = Look::Pressed(Switch::Dev(c));
        t
    };
    vec![
        tool("grid", "Grid", "Show or hide a grid over the screen", &GRID, Command::Grid),
        tool("grid-unit", "Grid pt / px", "Step the grid in points or in pixels", &GRID, Command::GridUnit),
        tool(
            "safe-area",
            "Safe area",
            "Show or hide the screen's cutout and the area clear of it and the corners",
            &SAFE,
            Command::SafeArea,
        ),
        tool("ruler", "Ruler", "Drag on the screen to measure in pixels and points (snaps to edges)", &RULER, Command::Ruler),
        tool("loupe", "Magnifier", "A loupe under the pointer; click to pick a color, twice for contrast", &LOUPE_ICON, Command::Loupe),
        tool("zoom", "Zoom 4/8/16x", "Step the magnifier's zoom", &LOUPE_ICON, Command::Zoom),
        tool("clear", "Clear", "Forget the ruler and the picked colors", &crate::icons::CLOSE, Command::Clear),
    ]
}

// ----- input ------------------------------------------------------------------------------------

/// A drag on the screen in ruler or magnifier mode: measures or picks, and the device gets no
/// touch. False when the drag is the device's.
pub fn on_drag(s: &mut State, d: &Drag) -> bool {
    if !takes_pointer(s) {
        return false;
    }
    let (w, h) = s.screen_size();
    let p = (d.x / d.w.max(1.0) * w as f32, d.y / d.h.max(1.0) * h as f32);
    on_point(s, d.phase, p);
    true
}

/// One phase of a measuring or picking drag at screen pixel `p`: the flat view's drag and the 3D
/// view's, whose pointer reaches the pixel through the projection (#1220), both end here.
pub fn on_point(s: &mut State, phase: Phase, p: (f32, f32)) {
    if phase == Phase::Down {
        s.overlays.snapshot = snapshot(s);
    }
    if s.overlays.mode != Mode::Touch {
        mark(s);
    }
    match s.overlays.mode {
        Mode::Ruler => {
            let at = read(s, p, |img, q, k| {
                let (x, y) = geo::snap(img, q);
                (x / k.0.max(f32::EPSILON), y / k.1.max(f32::EPSILON))
            })
            .unwrap_or(p);
            let o = &mut s.overlays;
            o.ruler = match (phase, o.ruler) {
                (Phase::Down, _) | (_, None) => Some([at, at]),
                (_, Some([a, _])) => Some([a, at]),
            };
        }
        Mode::Loupe => {
            s.overlays.pointer = Some(p);
            if phase == Phase::Down {
                match read(s, p, |img, q, _| geo::pixel(img, q)).flatten() {
                    Some(c) => pick(&mut s.overlays.picks, c),
                    None => s.status = Some("The screen's pixels can't be read yet".into()),
                }
            }
        }
        Mode::Touch => {}
    }
}

/// A pick: the second of a pair, or the first of a new one.
fn pick(picks: &mut Vec<Rgb>, c: Rgb) {
    if picks.len() >= 2 {
        picks.clear();
    }
    picks.push(c);
}

/// The pointer over the screen: the loupe follows it in magnifier mode. Hovering reads no pixels:
/// the loupe draws the screen as it is drawn.
pub fn on_pointer(s: &mut State, p: &PointerEvent) {
    if s.overlays.mode == Mode::Loupe && shown(s) {
        mark(s);
        let (w, h) = s.screen_size();
        s.overlays.pointer = Some((p.x / p.w.max(1.0) * w as f32, p.y / p.h.max(1.0) * h as f32));
    }
}

/// Whether the loupe follows the pointer, so each move over the screen needs a redraw.
pub fn follows_pointer(s: &State) -> bool {
    s.overlays.mode == Mode::Loupe && shown(s)
}

/// The pointer over the drawn screen in the 3D view, at screen pixel `p`: the loupe follows it.
pub fn on_hover(s: &mut State, p: (f32, f32)) {
    if follows_pointer(s) {
        mark(s);
        s.overlays.pointer = Some(p);
    }
}

/// The pointer left the screen: the loupe goes.
pub fn on_leave(s: &mut State) {
    s.overlays.pointer = None;
}

/// The frame on screen, upright: a capture of the iOS framebuffer, or the Android (or headless)
/// frame the view shows, turned as the view turns it (an iPhone Duo's inner screen is stored a
/// quarter turn from upright, as a turned Android panel lies). Read once per press, never per frame.
fn snapshot(s: &State) -> Option<Snapshot> {
    let udid = s.selected.clone()?;
    let frame = match &s.live {
        Some(live) => live.capture().ok()?,
        // An Android frame that came as the emulator's surface: a one-shot copy of it.
        None => match &s.screen {
            Some(sc) => sc.capture()?,
            None => s.pixels.with_rgba(|width, height, rgba| Frame { width, height, rgba: rgba.to_vec() })?,
        },
    };
    let frame = geo::upright(frame, s.screen_rotation());
    let pixels = Pixels::new();
    pixels.set(frame.width, frame.height, frame.rgba);
    Some(Snapshot { udid, pixels })
}

// ----- geometry ---------------------------------------------------------------------------------

/// Device pixels per point for the screen shown: the platform's density (iOS's scale, Android's
/// dpi), scaled when the frame is drawn at another size than the panel's (a headless scene).
pub fn px_per_pt(s: &State) -> f32 {
    let Some(d) = s.selected_info() else { return 1.0 };
    let running = s.scan.android.as_ref().filter(|a| a.info.udid == d.udid).and_then(|a| a.profile().ok());
    let Some(density) = running.or_else(|| d.kind().map(|k| k.profile())).map(|p| p.density) else { return 1.0 };
    let (w, h) = s.screen_size();
    let panel = screen_of(s).map(|sc| sc.px.0.max(sc.px.1) as f32);
    geo::px_per_pt(density) * panel.map_or(1.0, |p| w.max(h) as f32 / p.max(1.0))
}

/// The body's screen that is showing: the one whose shape is the frame's.
fn screen_of(s: &State) -> Option<sim_core::screen_spec::Screen> {
    let body = crate::scene::body_for(s)?;
    let (w, h) = panel(s);
    let aspect = w as f32 / h.max(1) as f32;
    body.screens
        .iter()
        .filter(|sc| sc.face == sim_core::screen_spec::Face::Front)
        .min_by(|a, b| {
            let d = |sc: &sim_core::screen_spec::Screen| (sc.px.0 as f32 / sc.px.1.max(1) as f32 - aspect).abs();
            d(a).total_cmp(&d(b))
        })
        .cloned()
}

/// The frame's size as the panel lies (before the view turns it).
fn panel(s: &State) -> (u32, u32) {
    let (w, h) = s.screen_size();
    if s.screen_rotation().is_sideways() { (h, w) } else { (w, h) }
}

/// The keep-out on the screen shown, in its pixels; `None` without a screen model. On an Apple
/// device type iOS has reported ([`sim_core::ios_display`]), the cutout and the safe area are
/// iOS's own, not the model's; on a running Android device, the ones its window manager last
/// reported for the turn shown (`safe_area`, [`os_safe_area`]), until then the model's.
pub fn keepout(s: &State) -> Option<Keepout> {
    let (panel, turn) = (panel(s), s.screen_rotation());
    let k = Keepout::of(&screen_of(s)?, panel, turn);
    if let Some(a) = os_safe_area(s) {
        return Some(k.with_safe_area(a));
    }
    let measured = s
        .selected_info()
        .filter(|d| d.platform == sim_core::platform::Platform::Ios && !s.carplay_shown())
        .and_then(|d| sim_core::ios_display::get(&d.device_type_id));
    Some(match measured {
        Some(d) => k.with_display(d, panel, turn),
        None => k,
    })
}

/// The safe area the selected Android device's guest last reported, when it is for the turn
/// shown and the frame's shape (a folded foldable's outer screen is another shape).
pub fn os_safe_area(s: &State) -> Option<&sim_core::safe_area::SafeArea> {
    let d = s.selected_info().filter(|d| d.platform == sim_core::platform::Platform::Android)?;
    let (udid, a) = s.debug.safe_area.as_ref()?;
    let (w, h) = s.screen_size();
    let same_shape = (a.size.0 as f32 / a.size.1.max(1) as f32 - w as f32 / h.max(1) as f32).abs() < 0.01;
    (*udid == d.udid && a.rotation == s.screen_rotation() && same_shape).then_some(a)
}

/// The Android device whose guest the safe-area overlay asks for its insets now (#190): the
/// selected one while its live screen shows with the safe area on.
pub fn wants_os_safe_area(s: &State) -> Option<String> {
    let d = s.selected_info().filter(|d| d.platform == sim_core::platform::Platform::Android)?;
    (s.overlays.safe_area && shown(s) && s.screen.is_some()).then(|| d.udid.clone())
}

/// Where the loupe goes, in the screen element's points: below and right of the pointer `p`,
/// flipped to the other side of it on an axis where it would leave the `view`.
pub fn loupe_box(p: (f32, f32), view: (f32, f32)) -> (f32, f32) {
    let place = |at: f32, len: f32| if at + LOUPE_GAP + LOUPE <= len { at + LOUPE_GAP } else { (at - LOUPE_GAP - LOUPE).max(0.0) };
    (place(p.0, view.0), place(p.1, view.1))
}

/// Where the magnified screen lies inside the loupe so screen pixel `p` is at its center:
/// left, top, width and height in points, at `zoom` points per pixel of a `size` screen.
pub fn loupe_content(p: (f32, f32), size: (u32, u32), zoom: f32) -> [f32; 4] {
    [LOUPE / 2.0 - p.0 * zoom, LOUPE / 2.0 - p.1 * zoom, size.0 as f32 * zoom, size.1 as f32 * zoom]
}

// ----- drawing ----------------------------------------------------------------------------------

fn grid_color() -> Color {
    rune::oklcha(0.72, 0.2, 330.0, 0.45)
}

fn cutout_color() -> Color {
    rune::oklcha(0.65, 0.22, 25.0, 0.4)
}

fn safe_color() -> Color {
    rune::oklcha(0.78, 0.18, 150.0, 0.9)
}

fn ripple_color(alpha: f32) -> Color {
    rune::oklcha(0.8, 0.12, 240.0, alpha)
}

fn ruler_color() -> Color {
    rune::oklch(0.82, 0.17, 85.0)
}

/// `r` (screen pixels, on a `size` screen) as fractions of the parent, holding `body`: placed by
/// spacers, so it needs no laid-out size.
fn place(r: Rect, size: (f32, f32), body: El) -> El {
    let f = |v: f32, n: f32| (v / n.max(1.0)).clamp(0.0, 1.0);
    col().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).inert().child(el().w_full().h_frac(f(r[1], size.1))).child(
        row().w_full().h_frac(f(r[3], size.1)).child(el().h_full().w_frac(f(r[0], size.0))).child(body.h_full().w_frac(f(r[2], size.0))),
    )
}

/// A grid line `at` a fraction of the screen's width (`down`) or height, 1 point wide.
fn line(down: bool, at: f32, key: String) -> El {
    let at = at.clamp(0.0, 1.0);
    let stroke = el().key(key).fill(grid_color()).inert();
    match down {
        true => row().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).inert().child(el().h_full().w_frac(at)).child(stroke.w(1.0).h_full()),
        false => {
            col().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).inert().child(el().w_full().h_frac(at)).child(stroke.h(1.0).w_full())
        }
    }
}

/// The touch ripples (#3443): rings where a tap, or a gesture's start and end, landed, timed by
/// the poll's frame clock. None under reduce motion, and inert like every layer here.
fn ripples(device: El, s: &State) -> El {
    let (w, h) = s.screen_size();
    let (vw, vh) = s.screen_points;
    let frames = s.ripple.frames(s.ripple.now);
    if frames.is_empty() || vw <= 0.0 || w == 0 || h == 0 {
        return device;
    }
    device.children(frames.into_iter().enumerate().map(|(i, f)| {
        let (x, y) = (f.at.0 * vw / w as f32, f.at.1 * vh / h as f32);
        el().key(format!("overlay-ripple{i}"))
            .absolute(x - f.radius, y - f.radius)
            .size(f.radius * 2.0, f.radius * 2.0)
            .radius(f.radius)
            .border(2.0, ripple_color(f.alpha))
            .fill(ripple_color(f.alpha * 0.3))
            .instant_changes()
            .inert()
    }))
}

/// The grid's lines, the cutout and the safe area, and the ruler and the loupe: children of the
/// screen element, inert.
pub fn layer(device: El, s: &State) -> El {
    let device = ripples(device, s);
    if !shown(s) {
        return device;
    }
    let o = &s.overlays;
    let (w, h) = s.screen_size();
    let size = (w as f32, h as f32);
    let mut out = Vec::new();
    if o.grid {
        let step = geo::grid_step_px(o.step, o.unit, px_per_pt(s), (w, h));
        for (i, x) in geo::grid_lines(step, w).into_iter().enumerate() {
            out.push(line(true, x / size.0, format!("overlay-grid-x{i}")));
        }
        for (i, y) in geo::grid_lines(step, h).into_iter().enumerate() {
            out.push(line(false, y / size.1, format!("overlay-grid-y{i}")));
        }
    }
    if o.safe_area
        && let Some(k) = keepout(s)
    {
        let px_to = |v: f32| v * s.screen_points.0 / size.0.max(1.0);
        out.push(place(k.safe(), size, el().key("overlay-safe-area").border(1.5, safe_color()).inert()));
        if let Some((_, r)) = k.cutout {
            out.push(place(r, size, el().key("overlay-cutout").fill(cutout_color()).radius(px_to(r[3].min(r[2])) / 2.0).inert()));
        }
    }
    let (vw, vh) = s.screen_points;
    let to_pt = |(x, y): (f32, f32)| (x * vw / size.0.max(1.0), y * vh / size.1.max(1.0));
    let marks = marks_shown(s);
    if let Some([a, b]) = o.ruler.filter(|_| vw > 0.0 && marks) {
        let (pa, pb) = (to_pt(a), to_pt(b));
        let len = (pb.0 - pa.0).hypot(pb.1 - pa.1);
        let mid = ((pa.0 + pb.0) / 2.0, (pa.1 + pb.1) / 2.0);
        let angle = (pb.1 - pa.1).atan2(pb.0 - pa.0);
        out.push(
            el().key("overlay-ruler")
                .absolute(mid.0 - len / 2.0, mid.1 - 1.0)
                .w(len.max(1.0))
                .h(2.0)
                .fill(ruler_color())
                .rotate(angle)
                .instant_changes()
                .inert(),
        );
        for (i, p) in [pa, pb].into_iter().enumerate() {
            out.push(
                el().key(format!("overlay-ruler-end{i}"))
                    .absolute(p.0 - 3.5, p.1 - 3.5)
                    .size(7.0, 7.0)
                    .radius(3.5)
                    .fill(ruler_color())
                    .inert(),
            );
        }
    }
    if o.mode == Mode::Loupe
        && let Some(p) = o.pointer.filter(|_| vw > 0.0 && marks)
    {
        out.push(loupe(s, p, to_pt(p), (vw, vh)));
    }
    device.children(out)
}

/// What the loupe draws.
#[derive(Debug)]
enum LoupeSource<'a> {
    /// A native surface the screen element presents (the live iOS screen, or an Android frame
    /// that came as the emulator's surface), and how far it turns to show upright (an iPhone
    /// Duo's inner screen, a turned Android panel), as the screen element turns it.
    Native(&'a rune::NativeSurface, Rotation),
    /// The shown frame and how the panel lies (Android, or a headless scene).
    Pixels(&'a Pixels, Rotation),
}

/// What the loupe draws: on iOS (`live`) the native surface, point-sampled under
/// [`LOUPE_FILTER`]; on Android the surface when the newest frame is one; otherwise the shown
/// frame as the panel lies.
fn loupe_source(s: &State, live: bool) -> LoupeSource<'_> {
    if live {
        return LoupeSource::Native(&s.native, s.screen_rotation());
    }
    match &s.screen {
        Some(sc) if sc.on_surface() => LoupeSource::Native(&sc.native, s.screen_rotation()),
        Some(sc) => LoupeSource::Pixels(&sc.pixels, s.screen_rotation()),
        None => LoupeSource::Pixels(&s.pixels, s.screen_rotation()),
    }
}

/// How the loupe samples the screen, native surface or pixels: one block per device pixel.
const LOUPE_FILTER: ImageFilter = ImageFilter::Nearest;

/// The key of the loupe's turned picture: not the screen's `device-pixels`.
pub const LOUPE_PIXELS: &str = "overlay-loupe-pixels";

/// The loupe at screen pixel `p` (`at` in the element's points): the screen again, `zoom` points
/// a pixel, point-sampled, with the pixel under the pointer outlined.
fn loupe(s: &State, p: (f32, f32), at: (f32, f32), view: (f32, f32)) -> El {
    let (w, h) = s.screen_size();
    let zoom = s.overlays.zoom as f32;
    let [cl, ct, cw, ch] = loupe_content(p, (w, h), zoom);
    let content = el().key("overlay-loupe-screen").absolute(cl, ct).size(cw, ch).image_filter(LOUPE_FILTER).inert();
    let content = match loupe_source(s, s.live.is_some()) {
        LoupeSource::Native(native, turn) if turn != Rotation::Deg0 => {
            crate::view::turned_with(content, turn, cw / ch.max(1.0), 0.0, LOUPE_PIXELS, LOUPE_FILTER, |e| {
                e.native_surface(native, SurfaceFit::Fill)
            })
        }
        LoupeSource::Native(native, _) => content.native_surface(native, SurfaceFit::Fill),
        LoupeSource::Pixels(pixels, turn) if turn != Rotation::Deg0 => {
            crate::view::turned_as(content, pixels, turn, cw / ch.max(1.0), 0.0, LOUPE_PIXELS, LOUPE_FILTER)
        }
        LoupeSource::Pixels(pixels, _) => content.pixels_fit(pixels, SurfaceFit::Fill),
    };
    // The pixel under the pointer.
    let (px, py) = (cl + p.0.floor() * zoom, ct + p.1.floor() * zoom);
    let cell = el().key("overlay-loupe-pixel").absolute(px - 1.0, py - 1.0).size(zoom + 2.0, zoom + 2.0).border(1.0, Color::WHITE).inert();
    let (left, top) = loupe_box(at, view);
    el().key("overlay-loupe")
        .absolute(left, top)
        .size(LOUPE, LOUPE)
        .radius(radius::MD)
        .clip_rounded(radius::MD)
        .fill(Color::BLACK)
        .border(1.0, Color::WHITE.alpha(0.6))
        .inert()
        .child(content)
        .child(cell)
}

/// The readout over the stage's bottom-right corner, above the record bar (top-right in the 3D view): what is on, the ruler's reading, the picked
/// colors (a press copies one's hex) and their contrast.
pub fn readout(s: &State) -> Option<El> {
    if !shown(s) {
        return None;
    }
    let o = &s.overlays;
    let line = |key: &str, t: String| text(t).key(key.to_owned()).font(type_::MONO_CAPTION).color(Color::WHITE);
    // Over the top-right corner the readout covers the Dynamic Island once the stage is narrow or
    // a pick is long (#190): flat, it sits in the bottom-right corner, where no cutout is. The 3D
    // view's bottom-right is the look panel's.
    // Above the record bar (bottom center, 40 points tall), never over its button (#2147).
    let bar = if s.media { crate::record::INSET } else { crate::record::INSET.max(crate::scene::hud_bottom(s)) };
    let above = bar + RECORD_BAR_H + INSET;
    let pin = if s.scene.view3d.on { (None, Some(INSET), Some(INSET), None) } else { (None, None, Some(INSET), Some(above)) };
    let mut panel = col()
        .key(READOUT)
        .pin(pin.0, pin.1, pin.2, pin.3)
        .px(8.0)
        .py(5.0)
        .gap(3.0)
        .radius(radius::SM)
        .fill(Color::BLACK.alpha(0.6))
        .child(line("overlay-summary", o.summary()));
    // Another device's reading and picks aren't this one's (#1862).
    let none = Vec::new();
    let (ruler, picks) = if marks_shown(s) { (o.ruler, &o.picks) } else { (None, &none) };
    if let Some([a, b]) = ruler {
        panel = panel.child(line("overlay-measure", geo::measure(a, b, px_per_pt(s)).label()));
    }
    for (i, &c) in picks.iter().enumerate() {
        let hex = geo::hex(c);
        let copied = hex.clone();
        let swatch = el().size(12.0, 12.0).radius(2.0).fill(rgb(c)).border(1.0, Color::WHITE.alpha(0.5));
        panel = panel.child(
            row()
                .key(format!("overlay-pick-{i}"))
                .role("button")
                .label(format!("Copy {hex}"))
                .help(format!("Copy {hex}"))
                .gap(6.0)
                .center_y()
                .child(swatch)
                .child(line(&format!("overlay-pick-{i}-text"), format!("{hex}  {}  {}", geo::rgb_label(c), geo::hsl_label(c))))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    tx.copy(copied.clone());
                    s.status = Some(format!("Copied {copied}"));
                }),
        );
    }
    if let [a, b] = picks[..] {
        panel = panel.child(line("overlay-contrast", format!("Contrast {}", geo::contrast_label(a, b))));
    }
    Some(panel)
}

fn rgb([r, g, b]: Rgb) -> Color {
    Color { r: f32::from(r) / 255.0, g: f32::from(g) / 255.0, b: f32::from(b) / 255.0, a: 1.0 }
}

// ----- scenes -----------------------------------------------------------------------------------

/// `--scene overlays`: the iPhone with the grid, its safe area and a ruler across the island.
pub fn scene(s: &mut State) {
    crate::demo(s);
    let o = &mut s.overlays;
    (o.grid, o.safe_area, o.mode) = (true, true, Mode::Ruler);
    o.ruler = Some([(60.0, 300.0), (340.0, 420.0)]);
    o.marks_of = s.selected.clone();
}

/// `--scene overlays-android`: the Pixel with the magnifier over a pixel and two picked colors.
pub fn scene_android(s: &mut State) {
    crate::bodies::android_scene(s);
    let o = &mut s.overlays;
    (o.grid, o.unit, o.mode, o.zoom) = (true, Unit::Px, Mode::Loupe, 16);
    o.pointer = Some((120.0, 200.0));
    o.picks = vec![[20, 20, 20], [235, 235, 235]];
    o.marks_of = s.selected.clone();
}

/// `--scene overlays-loupe`: the iPhone with the magnifier at 8x under the pointer and one picked
/// color: the readout clears the island (#190) and the record button (#2147).
pub fn scene_loupe(s: &mut State) {
    crate::demo(s);
    let o = &mut s.overlays;
    (o.safe_area, o.mode, o.zoom) = (true, Mode::Loupe, 8);
    o.pointer = Some((200.0, 420.0));
    o.picks = vec![[0, 136, 255]];
    o.marks_of = s.selected.clone();
}

/// `--scene overlays-loupe-light`: [`scene_loupe`] in the light theme.
pub fn scene_loupe_light(s: &mut State) {
    scene_loupe(s);
    s.dark = false;
}

/// `--scene overlays-android-light`: [`scene_android`] in the light theme.
pub fn scene_android_light(s: &mut State) {
    scene_android(s);
    s.dark = false;
}

/// `--scene overlays-android-os`: the Pixel's safe area as its guest reported it (#190): the
/// `safe_area` answer of a phone at the scene's 360x800 with a 48 px status bar holding a 20 px
/// punch hole and a 24 px navigation bar, drawn instead of the model's.
pub fn scene_android_os(s: &mut State) {
    crate::bodies::android_scene(s);
    s.overlays.safe_area = true;
    if let Some(udid) = s.selected.clone() {
        s.debug.safe_area = Some((udid, scene_report(Rotation::Deg0)));
    }
}

fn scene_report(rotation: Rotation) -> sim_core::safe_area::SafeArea {
    use sim_core::overlay::Insets;
    sim_core::safe_area::SafeArea {
        source: sim_core::safe_area::Source::Os,
        size: rotation.turned((360, 800)),
        rotation,
        scale: Some(1.0),
        insets: Insets { top: 48.0, right: 0.0, bottom: 24.0, left: 0.0 },
        cutouts: vec![[150.0, 0.0, 60.0, 48.0]],
        cutout_path: Some(("M -10,14 A 10,10 0 1 1 10,14 Z".into(), Some([170.0, 14.0, 20.0, 20.0]))),
    }
}

/// `--scene ripple`: the iPhone a moment after a tap (#3443).
pub fn scene_ripple(s: &mut State) {
    crate::demo(s);
    s.ripple.touch(0.0, sim_core::gesture::Phase::Down, 200.0, 420.0);
    s.ripple.now = 0.1;
}

/// The dev overlays' headless scenes (#190).
pub static SCENES: &[crate::Scene] = &[
    ("overlays", scene),
    ("overlays-android", scene_android),
    ("overlays-android-light", scene_android_light),
    ("overlays-android-os", scene_android_os),
    ("overlays-loupe", scene_loupe),
    ("overlays-loupe-light", scene_loupe_light),
    ("ripple", scene_ripple),
];

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};
    use sim_core::platform::Platform;

    fn window(scene: fn(&mut State)) -> Runtime<State> {
        window_of(scene, (1240.0, 870.0))
    }

    fn window_of(scene: fn(&mut State), size: (f32, f32)) -> Runtime<State> {
        let mut s = crate::init();
        scene(&mut s);
        let mut rt = Runtime::new(s, crate::view::view, size, Env::new(true, 2.0));
        rt.poll = Some(crate::poll);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt
    }

    fn info(rt: &Runtime<State>, key: &str) -> Option<rune::ElementInfo> {
        rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key))
    }

    fn keys(rt: &Runtime<State>, prefix: &str) -> usize {
        rt.elements().into_iter().filter(|e| !e.exiting && e.key.as_deref().is_some_and(|k| k.starts_with(prefix))).count()
    }

    fn text_of(rt: &Runtime<State>, key: &str) -> Option<String> {
        info(rt, key).and_then(|e| e.text)
    }

    fn run(rt: &mut Runtime<State>, c: Command) {
        rt.state.actions.push(Action::Overlay(c));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
    }

    #[test]
    fn ripple_scene_draws_its_ring_and_it_ends_with_its_life() {
        let mut rt = window(scene_ripple);
        assert_eq!(keys(&rt, "overlay-ripple"), 1, "a ring is over the screen");
        // The poll's clock moves on past the ripple's life: the ring goes.
        rt.frame(5.0);
        rt.frame(5.0 + 1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(keys(&rt, "overlay-ripple"), 0);
    }

    #[test]
    fn ripple_none_under_reduce_motion_in_the_window() {
        let mut s = crate::init();
        scene_ripple(&mut s);
        let mut rt = Runtime::new(s, crate::view::view, (1240.0, 870.0), Env::new(true, 2.0));
        rt.set_system_reduced_motion(true);
        rt.poll = Some(crate::poll);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(keys(&rt, "overlay-ripple"), 0);
    }

    #[test]
    fn commands_toggle_and_step() {
        let mut s = crate::init();
        for c in [Command::Grid, Command::SafeArea, Command::GridUnit] {
            apply(&mut s, c);
        }
        assert!(s.overlays.grid && s.overlays.safe_area && s.overlays.unit == Unit::Px);
        apply(&mut s, Command::Ruler);
        assert_eq!(s.overlays.mode, Mode::Ruler);
        apply(&mut s, Command::Loupe);
        assert_eq!(s.overlays.mode, Mode::Loupe, "one drag mode at a time");
        apply(&mut s, Command::Loupe);
        assert_eq!(s.overlays.mode, Mode::Touch);
        let zooms: Vec<u32> = (0..4)
            .map(|_| {
                apply(&mut s, Command::Zoom);
                s.overlays.zoom
            })
            .collect();
        assert_eq!(zooms, [16, 4, 8, 16]);
        s.overlays.picks = vec![[1, 2, 3]];
        s.overlays.ruler = Some([(0.0, 0.0), (1.0, 1.0)]);
        apply(&mut s, Command::Clear);
        assert!(s.overlays.picks.is_empty() && s.overlays.ruler.is_none());
        assert_eq!(Overlays::default().summary(), "");
        assert!(!Overlays::default().any());
    }

    #[test]
    fn picks_come_in_pairs() {
        let mut p = Vec::new();
        for c in [[1, 1, 1], [2, 2, 2], [3, 3, 3]] {
            pick(&mut p, c);
        }
        assert_eq!(p, [[3, 3, 3]], "a third pick starts a new pair");
    }

    #[test]
    fn the_loupe_stays_in_view_and_centers_the_pixel() {
        assert_eq!(loupe_box((10.0, 10.0), (400.0, 800.0)), (28.0, 28.0));
        assert_eq!(loupe_box((390.0, 790.0), (400.0, 800.0)), (390.0 - 18.0 - LOUPE, 790.0 - 18.0 - LOUPE), "flipped at the edges");
        assert_eq!(loupe_box((50.0, 50.0), (100.0, 100.0)), (0.0, 0.0), "a view smaller than the loupe pins it");
        let [l, t, w, h] = loupe_content((100.0, 50.0), (400, 800), 8.0);
        assert_eq!((l, t, w, h), (64.0 - 800.0, 64.0 - 400.0, 3200.0, 6400.0));
        // Pixel (100, 50) of the magnified screen is at the loupe's center.
        assert_eq!((l + 100.0 * 8.0, t + 50.0 * 8.0), (LOUPE / 2.0, LOUPE / 2.0));
    }

    #[test]
    fn the_tools_are_in_their_section_on_both_platforms_and_the_palette_finds_them() {
        for platform in [Platform::Ios, Platform::Android] {
            let ctx = Context { platform: Some(platform), ..Context::default() };
            let all = crate::registry::Registry::standard().tools(&ctx);
            let ours: Vec<&Tool> = all.iter().filter(|t| t.section == SECTION).collect();
            assert_eq!(ours.len(), 7, "{platform:?}");
            assert!(ours.iter().all(|t| t.runnable() && t.listed && t.why_not.is_none()));
            assert!(ours.iter().any(|t| t.does == Does::Act(Action::Overlay(Command::Ruler))));
            let layout =
                crate::registry::Registry::standard().layout(&ctx, &crate::registry::Prefs::default(), crate::sidebar::PaneId::Tools);
            assert!(layout.iter().any(|slot| slot.spec.id == SECTION), "{platform:?}: the section is in the Tools pane");
        }
        assert!(tools(&Context::default()).is_empty(), "no device, no tools");
    }

    #[test]
    fn off_nothing_is_drawn_and_a_drag_touches_the_device() {
        let mut rt = window(crate::demo);
        assert!(info(&rt, READOUT).is_none());
        assert!(info(&rt, "tool-overlay-grid").is_some(), "the tools are listed");
        for layer in ["overlay-grid-x0", "overlay-safe-area", "overlay-cutout", "overlay-ruler", "overlay-loupe"] {
            assert!(info(&rt, layer).is_none(), "{layer}");
        }
        let screen = info(&rt, "device-screen").expect("the screen");
        let (x, y) = (screen.rect[0] + 40.0, screen.rect[1] + 40.0);
        rt.poll = None;
        rt.state.inputs.clear();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.inputs.iter().any(|i| matches!(i, crate::Input::Down(..))), "{:?}", rt.state.inputs);
        assert!(rt.state.overlays.snapshot.is_none(), "no pixels are read");
    }

    #[test]
    fn the_grid_and_safe_area_lie_over_the_screen() {
        let mut rt = window(crate::demo);
        run(&mut rt, Command::Grid);
        let screen = info(&rt, "device-screen").expect("the screen").rect;
        // The demo iPhone 17 is drawn at 402 x 874, a third of its panel: 8 pt is 8 px here.
        assert!((px_per_pt(&rt.state) - 1.0).abs() < 0.01, "{}", px_per_pt(&rt.state));
        let lines = keys(&rt, "overlay-grid-x");
        assert_eq!(lines, (402 - 1) / 8, "a line every 8 pt across 402 px");
        let first = info(&rt, "overlay-grid-x0").expect("a line").rect;
        let want = screen[0] + 8.0 * screen[2] / 402.0;
        assert!((first[0] - want).abs() < 0.75 && (first[3] - screen[3]).abs() < 1.0, "{first:?} in {screen:?}");
        assert!(info(&rt, "overlay-grid-x0").is_some_and(|e| e.inert), "touches pass through");
        assert_eq!(text_of(&rt, "overlay-summary").as_deref(), Some("Grid 8 pt"));
        // In pixels the step is the same here; the label says which.
        run(&mut rt, Command::GridUnit);
        assert_eq!(text_of(&rt, "overlay-summary").as_deref(), Some("Grid 8 px"));
        run(&mut rt, Command::SafeArea);
        let island = info(&rt, "overlay-cutout").expect("the Dynamic Island").rect;
        let safe = info(&rt, "overlay-safe-area").expect("the safe area").rect;
        let mid = island[0] + island[2] / 2.0;
        assert!((mid - (screen[0] + screen[2] / 2.0)).abs() < 1.0, "centered: {island:?} in {screen:?}");
        assert!(island[1] > screen[1] && island[1] < screen[1] + screen[3] * 0.05, "near the top: {island:?}");
        assert!(safe[1] >= island[1] + island[3] - 0.5, "the safe area starts below the island: {safe:?} {island:?}");
        assert!(safe[1] + safe[3] < screen[1] + screen[3], "and stops short of the corners");
        // Exactly where iOS 26.5 puts them on an iPhone 17 (sim_core::ios_display): the island
        // 125 x 36.67 pt from 14 pt down, the safe area from 62 pt down to 34 pt up.
        let pt = screen[3] / 874.0;
        let near = |got: f32, want_pt: f32| (got - want_pt * pt).abs() < 0.5;
        assert!(near(island[1] - screen[1], 14.0) && near(island[3], 36.667) && near(island[2], 125.0), "{island:?} in {screen:?}");
        assert!(near(safe[1] - screen[1], 62.0) && near(screen[1] + screen[3] - (safe[1] + safe[3]), 34.0), "{safe:?} in {screen:?}");
    }

    #[test]
    fn the_ruler_measures_instead_of_touching_and_snaps() {
        let mut rt = window(crate::demo);
        run(&mut rt, Command::Ruler);
        let screen = info(&rt, "device-screen").expect("the screen").rect;
        let k = screen[2] / 402.0;
        let at = |px: f32, py: f32| (screen[0] + px * k, screen[1] + py * k);
        rt.poll = None;
        rt.state.inputs.clear();
        let (ax, ay) = at(100.0, 100.0);
        let (bx, by) = at(220.0, 260.0);
        rt.pointer_move(ax, ay);
        rt.pointer_down(ax, ay);
        rt.pointer_move((ax + bx) / 2.0, (ay + by) / 2.0);
        rt.pointer_move(bx, by);
        rt.pointer_up(bx, by);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.inputs.is_empty(), "no touch reaches the device: {:?}", rt.state.inputs);
        let [a, b] = rt.state.overlays.ruler.expect("a reading");
        assert!((a.0 - 100.0).abs() < 1.0 && (b.1 - 260.0).abs() < 1.0, "{a:?} {b:?}: a gradient has no edge to snap to");
        rt.poll = Some(crate::poll);
        rt.frame(1.0 / 60.0);
        let reading = text_of(&rt, "overlay-measure").expect("the reading");
        assert!(reading.starts_with("200 px") && reading.contains("· -53°"), "{reading}");
        assert!(info(&rt, "overlay-ruler").is_some_and(|e| e.inert));
    }

    #[test]
    fn the_magnifier_follows_the_pointer_and_picks_colors_for_contrast() {
        let mut rt = window(crate::demo);
        run(&mut rt, Command::Loupe);
        // Unpolled from here, so a touch would stay queued where the test can see it.
        rt.poll = None;
        let screen = info(&rt, "device-screen").expect("the screen").rect;
        let k = screen[2] / 402.0;
        let at = |px: f32, py: f32| (screen[0] + (px + 0.5) * k, screen[1] + (py + 0.5) * k);
        let (x, y) = at(40.0, 87.0);
        rt.pointer_move(x, y);
        rt.frame(1.0 / 60.0);
        let loupe = info(&rt, "overlay-loupe").expect("the loupe").rect;
        assert!((loupe[2] - LOUPE).abs() < 0.5 && loupe[0] > x && loupe[1] > y, "beside the pointer: {loupe:?}");
        let cell = info(&rt, "overlay-loupe-pixel").expect("the pixel's outline").rect;
        assert!((cell[2] - 10.0).abs() < 0.5, "8 points a pixel and its border: {cell:?}");
        rt.state.inputs.clear();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.inputs.is_empty(), "a pick isn't a touch");
        // The demo's gradient: (x * 255 / 402, y * 255 / 874, 200).
        assert_eq!(rt.state.overlays.picks, [[25, 25, 200]]);
        let (x2, y2) = at(380.0, 860.0);
        rt.pointer_move(x2, y2);
        rt.pointer_down(x2, y2);
        rt.pointer_up(x2, y2);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.overlays.picks, [[25, 25, 200], [241, 250, 200]]);
        assert_eq!(text_of(&rt, "overlay-pick-0-text").as_deref(), Some("#1919c8  rgb(25, 25, 200)  hsl(240, 78%, 44%)"));
        let contrast = text_of(&rt, "overlay-contrast").expect("the contrast");
        assert!(contrast.starts_with("Contrast ") && contrast.ends_with("AA"), "{contrast}");
        // A swatch copies its hex.
        let swatch = info(&rt, "overlay-pick-0").expect("the swatch").rect;
        rt.pointer_down(swatch[0] + 4.0, swatch[1] + 4.0);
        rt.pointer_up(swatch[0] + 4.0, swatch[1] + 4.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.status.as_deref(), Some("Copied #1919c8"));
    }

    #[test]
    fn a_turned_android_screen_reads_pixels_as_they_show() {
        fn turned(s: &mut State) {
            crate::bodies::android_scene(s);
            (s.offline_size, s.offline_turn) = ((800, 360), Rotation::Deg90);
        }
        let mut rt = window(turned);
        run(&mut rt, Command::Loupe);
        let screen = info(&rt, "device-screen").expect("the screen").rect;
        let k = screen[2] / 800.0;
        let (x, y) = (screen[0] + 10.5 * k, screen[1] + 5.5 * k);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        // Shown pixel (10, 5) of the turned screen is panel pixel (5, 360 - 1 - 10).
        let (px, py) = Rotation::Deg90.screen_to_panel((10.0, 5.0), (360, 800));
        assert_eq!((px, py), (5, 789));
        assert_eq!(rt.state.overlays.picks, [[(px * 255 / 360) as u8, (py * 255 / 800) as u8, 200]]);
        run(&mut rt, Command::SafeArea);
        assert!(info(&rt, "overlay-safe-area").is_some(), "the Pixel's model, turned");
    }

    #[test]
    fn a_press_in_the_bezel_band_swipes_nothing_in_ruler_or_magnifier_mode() {
        use sim_core::gesture::ScreenEdge;
        for c in [Command::Ruler, Command::Loupe] {
            let mut rt = window(crate::bodies::ipad_scene);
            run(&mut rt, c);
            rt.poll = None;
            assert!(info(&rt, "device-bezel").is_some(), "the iPad has a bezel band");
            let [x, y, w, h] = info(&rt, "device-screen").expect("the screen").rect;
            rt.state.inputs.clear();
            rt.pointer_down(x + w * 0.25, y + h + crate::bezel::BAND * 0.5);
            rt.frame(1.0 / 60.0);
            rt.pointer_move(x + w * 0.25, y + h * 0.5);
            rt.frame(1.0 / 60.0);
            rt.pointer_up(x + w * 0.25, y + h * 0.5);
            rt.frame(1.0 / 60.0);
            assert!(rt.state.inputs.is_empty(), "{c:?}: {:?}", rt.state.inputs);
            assert_eq!(rt.state.bezel.edge, None::<ScreenEdge>);
            // Back to touch, the same drag comes in from the bottom edge.
            rt.poll = Some(crate::poll);
            run(&mut rt, c);
            rt.poll = None;
            rt.pointer_down(x + w * 0.25, y + h + crate::bezel::BAND * 0.5);
            rt.frame(1.0 / 60.0);
            rt.pointer_move(x + w * 0.25, y + h * 0.5);
            rt.frame(1.0 / 60.0);
            rt.pointer_up(x + w * 0.25, y + h * 0.5);
            rt.frame(1.0 / 60.0);
            assert!(rt.state.inputs.iter().any(|i| matches!(i, crate::Input::Edge(..))), "{c:?}: {:?}", rt.state.inputs);
        }
    }

    #[test]
    fn the_pen_doesnt_hover_over_the_device_in_ruler_or_magnifier_mode() {
        let hovers =
            |rt: &Runtime<State>| rt.state.inputs.iter().filter(|i| matches!(i, crate::Input::Hover(..) | crate::Input::Leave)).count();
        for c in [Command::Ruler, Command::Loupe] {
            let mut rt = window(crate::bodies::android_scene);
            run(&mut rt, c);
            rt.poll = None;
            rt.state.stylus.on = true;
            let [x, y, w, h] = info(&rt, "device-screen").expect("the screen").rect;
            rt.state.inputs.clear();
            rt.pointer_move(x + w * 0.5, y + h * 0.5);
            rt.frame(1.0 / 60.0);
            rt.pointer_move(x + w * 0.5 + 1.0, y + h * 0.5);
            rt.frame(1.0 / 60.0);
            rt.pointer_leave();
            rt.frame(1.0 / 60.0);
            assert_eq!(hovers(&rt), 0, "{c:?}: {:?}", rt.state.inputs);
            // In touch mode the pen hovers and leaves.
            rt.poll = Some(crate::poll);
            run(&mut rt, c);
            rt.poll = None;
            rt.state.inputs.clear();
            rt.pointer_move(x + w * 0.5, y + h * 0.5);
            rt.frame(1.0 / 60.0);
            rt.pointer_move(x + w * 0.5 + 1.0, y + h * 0.5);
            rt.frame(1.0 / 60.0);
            rt.pointer_leave();
            rt.frame(1.0 / 60.0);
            assert!(hovers(&rt) >= 2, "{c:?}: {:?}", rt.state.inputs);
        }
    }

    #[test]
    fn picks_and_snaps_read_a_downscaled_stream_at_its_own_size() {
        // emu streams the 360x800 screen at half size: 180x400.
        fn halved(s: &mut State) {
            crate::bodies::android_scene(s);
            crate::gradient(s, 180, 400);
            s.offline_size = (360, 800);
        }
        let mut rt = window(halved);
        run(&mut rt, Command::Loupe);
        rt.poll = None;
        let screen = info(&rt, "device-screen").expect("the screen").rect;
        let k = screen[2] / 360.0;
        let at = |px: f32, py: f32| (screen[0] + (px + 0.5) * k, screen[1] + (py + 0.5) * k);
        // Screen pixel (300, 700) is stream pixel (150, 350).
        let (x, y) = at(300.0, 700.0);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.overlays.picks, [[(150 * 255 / 180) as u8, (350 * 255 / 400) as u8, 200]]);
        // The ruler snaps on the stream and answers in screen pixels: a hard edge at stream
        // column 100 is screen column 200.
        rt.state.overlays.snapshot.as_ref().expect("the snapshot").pixels.set(
            180,
            400,
            (0..180 * 400).flat_map(|i| if i % 180 < 100 { [0, 0, 0, 255] } else { [255, 255, 255, 255] }).collect(),
        );
        let (w, h) = rt.state.screen_size();
        let p = read(&rt.state, (197.0, 400.0), |img, q, k| {
            let (sx, sy) = geo::snap(img, q);
            (sx / k.0, sy / k.1)
        });
        assert_eq!((w, h), (360, 800));
        assert_eq!(p, Some((200.0, 400.0)));
    }

    /// An iPhone Duo's inner screen is stored a quarter turn from upright (#880): the color pick,
    /// the ruler's snap and the loupe read the frame the view shows, upright, through the same turn
    /// the screen takes (`State::screen_rotation`, the live device's turn when it is live).
    #[test]
    fn overlays_on_a_duos_inner_screen_read_the_upright_frame() {
        let mut rt = window(crate::bodies::duo_scene);
        run(&mut rt, Command::Loupe);
        rt.poll = None;
        let (raw, turn) = (sim_core::duo::INNER_PX, crate::DUO_INNER_TURN);
        assert_eq!((rt.state.screen_size(), rt.state.screen_rotation()), (turn.turned(raw), turn));
        // The live loupe turns the native surface as the screen does.
        assert!(matches!(loupe_source(&rt.state, true), LoupeSource::Native(_, t) if t == turn));
        let screen = info(&rt, "device-screen").expect("the screen").rect;
        let (w, h) = rt.state.screen_size();
        let k = screen[2] / w as f32;
        assert!((screen[3] / h as f32 - k).abs() < 1e-3, "an upright landscape box");
        for (px, py) in [(100.0, 1800.0), (2700.0, 150.0), (1426.0, 1003.0)] {
            let (x, y) = (screen[0] + (px + 0.5) * k, screen[1] + (py + 0.5) * k);
            rt.pointer_move(x, y);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(1.0 / 60.0);
            // The stored pixel shown there: the scene's gradient runs across the stored frame.
            let (sx, sy) = turn.screen_to_panel((f64::from(px), f64::from(py)), raw);
            let want = [(sx * 255 / raw.0) as u8, (sy * 255 / raw.1) as u8, 200];
            let got = *rt.state.overlays.picks.last().expect("a pick");
            let near = |a: u8, b: u8| a.abs_diff(b) <= 3;
            assert!(near(got[0], want[0]) && near(got[1], want[1]) && got[2] == 200, "({px}, {py}): {got:?} vs {want:?}");
        }
        let snap = rt.state.overlays.snapshot.as_ref().expect("the snapshot");
        assert_eq!(snap.pixels.size(), (w, h), "the snapshot is upright, the screen's size");
        assert!(info(&rt, LOUPE_PIXELS).is_some(), "the loupe draws the turned picture");
    }

    #[test]
    fn the_snapshot_goes_with_clear_a_device_switch_and_hiding() {
        let press = |rt: &mut Runtime<State>| {
            let [x, y, w, h] = info(rt, "device-screen").expect("the screen").rect;
            rt.pointer_move(x + w * 0.5, y + h * 0.5);
            rt.pointer_down(x + w * 0.5, y + h * 0.5);
            rt.pointer_up(x + w * 0.5, y + h * 0.5);
            rt.frame(1.0 / 60.0);
        };
        let mut rt = window(crate::bodies::android_scene);
        run(&mut rt, Command::Loupe);
        press(&mut rt);
        assert!(rt.state.overlays.snapshot.is_some(), "a press reads the screen");
        run(&mut rt, Command::Clear);
        assert!(rt.state.overlays.snapshot.is_none(), "Clear drops it");
        press(&mut rt);
        assert!(rt.state.overlays.snapshot.is_some());
        // Another device selected: the old device's snapshot is never read, and goes.
        rt.state.selected = Some("pixel_tablet".into());
        assert!(snapshot_of(&rt.state).is_none() && read(&rt.state, (1.0, 1.0), |_, _, _| ()).is_none());
        rt.frame(1.0 / 60.0);
        assert!(rt.state.overlays.snapshot.is_none(), "a device switch drops it");
        rt.state.selected = Some("pixel_9".into());
        rt.frame(1.0 / 60.0);
        press(&mut rt);
        assert!(rt.state.overlays.snapshot.is_some());
        // Hidden by a pop-out of the device (the overlays are the main window's).
        rt.state.selected = None;
        rt.frame(1.0 / 60.0);
        assert!(rt.state.overlays.snapshot.is_none(), "hiding drops it");
    }

    /// #1862: a reading and picks taken on one device aren't drawn over the next one, relabeled
    /// with its density, and don't come back on returning.
    #[test]
    fn the_ruler_picks_and_loupe_go_with_a_device_switch() {
        let drag = |rt: &mut Runtime<State>, from: (f32, f32), to: (f32, f32)| {
            let [x, y, w, h] = info(rt, "device-screen").expect("the screen").rect;
            let at = |(u, v): (f32, f32)| (x + w * u, y + h * v);
            let ((ax, ay), (bx, by)) = (at(from), at(to));
            rt.pointer_move(ax, ay);
            rt.pointer_down(ax, ay);
            rt.pointer_move(bx, by);
            rt.pointer_up(bx, by);
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
        };
        let mut rt = window(crate::bodies::android_scene);
        run(&mut rt, Command::Ruler);
        drag(&mut rt, (0.2, 0.2), (0.7, 0.6));
        assert!(info(&rt, "overlay-ruler").is_some() && text_of(&rt, "overlay-measure").is_some(), "a reading on the Pixel");
        run(&mut rt, Command::Loupe);
        drag(&mut rt, (0.4, 0.4), (0.4, 0.4));
        drag(&mut rt, (0.6, 0.6), (0.6, 0.6));
        assert_eq!(rt.state.overlays.picks.len(), 2);
        assert!(info(&rt, "overlay-pick-0").is_some() && info(&rt, "overlay-loupe").is_some());
        // Another device, at another size and density, takes the stage; the loupe stays on.
        rt.state.selected = Some("pixel_tablet".into());
        use sim_core::device::DeviceState::{Booted, Shutdown};
        for d in &mut rt.state.devices {
            d.state = if d.udid == "pixel_tablet" { Booted } else { Shutdown };
        }
        crate::gradient(&mut rt.state, 1280, 800);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(shown(&rt.state), "the overlays still show, on the tablet");
        for key in [
            "overlay-ruler",
            "overlay-ruler-end0",
            "overlay-measure",
            "overlay-pick-0",
            "overlay-pick-1",
            "overlay-contrast",
            "overlay-loupe",
        ] {
            assert!(info(&rt, key).is_none(), "{key} carried over to the tablet");
        }
        let o = &rt.state.overlays;
        assert!(o.ruler.is_none() && o.picks.is_empty() && o.pointer.is_none(), "{:?} {:?} {:?}", o.ruler, o.picks, o.pointer);
        // Back on the Pixel: nothing comes back.
        rt.state.selected = Some("pixel_9".into());
        crate::gradient(&mut rt.state, 360, 800);
        rt.frame(1.0 / 60.0);
        assert!(info(&rt, "overlay-ruler").is_none() && info(&rt, "overlay-pick-0").is_none());
        // A measure on the tablet is its own.
        rt.state.selected = Some("pixel_tablet".into());
        crate::gradient(&mut rt.state, 1280, 800);
        rt.frame(1.0 / 60.0);
        run(&mut rt, Command::Ruler);
        drag(&mut rt, (0.1, 0.1), (0.9, 0.9));
        assert!(info(&rt, "overlay-ruler").is_some(), "the tablet measures");
    }

    #[test]
    fn the_loupe_scenes_draw_the_loupe_in_both_themes_and_the_readout_clears_the_island() {
        for (scene, dark) in
            [(scene_loupe as fn(&mut State), true), (scene_loupe_light, false), (scene_android, true), (scene_android_light, false)]
        {
            let rt = window(scene);
            assert_eq!(rt.state.dark, dark);
            assert!(rt.state.overlays.pointer.is_some() && follows_pointer(&rt.state));
            let loupe = info(&rt, "overlay-loupe").expect("the loupe is drawn under the pointer");
            assert!((loupe.rect[2] - LOUPE).abs() < 0.5 && info(&rt, "overlay-loupe-pixel").is_some());
            assert!(info(&rt, READOUT).is_some());
        }
        // The Dynamic Island: the readout never covers it (the GUI check found it did).
        for width in [900.0, 1240.0, 1600.0] {
            let rt = window_of(scene_loupe, (width, 870.0));
            let island = info(&rt, "overlay-cutout").expect("the Dynamic Island").rect;
            let readout = info(&rt, READOUT).expect("the readout").rect;
            let apart = readout[0] >= island[0] + island[2]
                || island[0] >= readout[0] + readout[2]
                || readout[1] >= island[1] + island[3]
                || island[1] >= readout[1] + readout[3];
            assert!(apart, "{width}: the readout {readout:?} covers the island {island:?}");
        }
    }

    #[test]
    fn the_readout_clears_the_record_button_and_the_button_still_takes_its_press() {
        let sizes = [crate::panes::MIN_WINDOW, (900.0, 700.0), (1240.0, 870.0), (1600.0, 1000.0), (2400.0, 1400.0)];
        for size in sizes {
            for scene in [scene_loupe as fn(&mut State), scene_android] {
                let rt = window_of(scene, size);
                let readout = info(&rt, READOUT).expect("the readout").rect;
                let button = info(&rt, crate::record::BUTTON_KEY).expect("the record button").rect;
                let apart = readout[0] >= button[0] + button[2]
                    || button[0] >= readout[0] + readout[2]
                    || readout[1] >= button[1] + button[3]
                    || button[1] >= readout[1] + readout[3];
                assert!(apart, "{size:?}: the readout {readout:?} covers the record button {button:?}");
                let (x, y) = (button[0] + button[2] / 2.0, button[1] + button[3] / 2.0);
                let picked = rt.element_at_with(x, y, rune::Pick::new().interactive(true)).expect("the button takes the press");
                assert_eq!(picked.key(), Some(crate::record::BUTTON_KEY), "{size:?}");
            }
        }
    }

    #[test]
    fn a_pointer_over_the_screen_sets_the_loupe_only_in_magnifier_mode() {
        let mut rt = window(crate::demo);
        let [x, y, w, h] = info(&rt, "device-screen").expect("the screen").rect;
        let at = (x + w * 0.5, y + h * 0.5);
        for c in [None, Some(Command::Ruler)] {
            if let Some(c) = c {
                run(&mut rt, c);
            }
            rt.pointer_move(at.0, at.1);
            rt.frame(1.0 / 60.0);
            assert!(!follows_pointer(&rt.state) && rt.state.overlays.pointer.is_none(), "{c:?}: no loupe, no redraw per move");
            assert!(info(&rt, "overlay-loupe").is_none());
        }
        run(&mut rt, Command::Ruler);
        run(&mut rt, Command::Loupe);
        rt.pointer_move(at.0, at.1);
        rt.frame(1.0 / 60.0);
        let (pw, ph) = rt.state.screen_size();
        let (px, py) = rt.state.overlays.pointer.expect("the pointer is set in magnifier mode");
        assert!((px - pw as f32 * 0.5).abs() < 1.5 && (py - ph as f32 * 0.5).abs() < 1.5, "screen pixels: {px},{py}");
        assert!(follows_pointer(&rt.state) && info(&rt, "overlay-loupe").is_some());
        rt.pointer_leave();
        rt.frame(1.0 / 60.0);
        assert!(rt.state.overlays.pointer.is_none() && info(&rt, "overlay-loupe").is_none(), "the pointer leaving takes the loupe");
    }

    #[test]
    fn the_ios_loupe_draws_the_native_surface_point_sampled_and_a_turned_one_its_own_picture() {
        // On iOS the loupe draws the live native surface, point-sampled (rune#2823), from the
        // first hover: no capture is taken to draw it.
        assert_eq!(LOUPE_FILTER, ImageFilter::Nearest);
        let mut rt = window(crate::demo);
        run(&mut rt, Command::Loupe);
        assert!(matches!(loupe_source(&rt.state, true), LoupeSource::Native(_, Rotation::Deg0)), "the native surface, before any press");
        let [x, y, w, h] = info(&rt, "device-screen").expect("the screen").rect;
        rt.pointer_move(x + w * 0.5, y + h * 0.5);
        rt.frame(1.0 / 60.0);
        assert!(info(&rt, "overlay-loupe-screen").is_some() && rt.state.overlays.snapshot.is_none(), "a hover reads no pixels");
        rt.pointer_down(x + w * 0.5, y + h * 0.5);
        rt.pointer_up(x + w * 0.5, y + h * 0.5);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.overlays.snapshot.is_some(), "a pick still reads the screen");
        assert!(
            matches!(loupe_source(&rt.state, true), LoupeSource::Native(_, Rotation::Deg0)),
            "and the loupe still draws the live surface"
        );
        // Off iOS the loupe draws the shown frame.
        assert!(matches!(loupe_source(&rt.state, false), LoupeSource::Pixels(p, Rotation::Deg0) if p.size() == (402, 874)));
        // A turned Android screen: the loupe's turned picture has its own key, beside the
        // screen's one `device-pixels`.
        fn turned(s: &mut State) {
            crate::bodies::android_scene(s);
            (s.offline_size, s.offline_turn) = ((800, 360), Rotation::Deg90);
        }
        let mut rt = window(turned);
        run(&mut rt, Command::Loupe);
        let [x, y, w, h] = info(&rt, "device-screen").expect("the screen").rect;
        rt.pointer_move(x + w * 0.5, y + h * 0.5);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(keys(&rt, "device-pixels"), 1, "the screen's picture only");
        assert!(info(&rt, LOUPE_PIXELS).is_some(), "the loupe's own turned picture");
    }

    fn in_3d(s: &mut State) {
        scene(s);
        s.scene.view3d = crate::scene::Toggle { on: true, supported: true, ..crate::scene::Toggle::default() };
    }

    fn click(rt: &mut Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        // The pressed fill eases in.
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
    }

    /// A command applied without the poll (which would also take the queued touches).
    fn apply_to(rt: &mut Runtime<State>, c: Command) {
        apply(&mut rt.state, c);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
    }

    fn pressed(rt: &Runtime<State>, key: &str) -> bool {
        info(rt, key).unwrap_or_else(|| panic!("{key}")).fill == rune::tok::accent(0, true)
    }

    #[test]
    fn an_active_overlay_reads_selected_and_a_second_press_turns_it_off() {
        // Tall enough that the whole Dev overlays section is in view to click.
        let mut rt = window_of(crate::demo, (1240.0, 1800.0));
        let all = ["grid", "grid-unit", "safe-area", "ruler", "loupe"];
        for id in all {
            assert!(!pressed(&rt, &format!("tool-overlay-{id}")), "{id} idle");
        }
        for (id, c) in [("grid", Command::Grid), ("safe-area", Command::SafeArea), ("ruler", Command::Ruler), ("loupe", Command::Loupe)] {
            click(&mut rt, &format!("tool-overlay-{id}"));
            assert!(rt.state.overlays.on(c), "{id} on");
            assert!(pressed(&rt, &format!("tool-overlay-{id}")), "{id} reads pressed right after its click");
        }
        // One drag mode at a time: the magnifier replaced the ruler.
        for (id, want) in [("grid", true), ("safe-area", true), ("ruler", false), ("loupe", true), ("grid-unit", false)] {
            assert_eq!(pressed(&rt, &format!("tool-overlay-{id}")), want, "{id}");
        }
        assert_eq!(text_of(&rt, "overlay-summary").as_deref(), Some("Grid 8 pt · Safe area · Magnifier 8x: click to pick"));
        click(&mut rt, "tool-overlay-grid-unit");
        assert!(pressed(&rt, "tool-overlay-grid-unit"), "pixels is the switched unit");
        for id in ["grid", "safe-area", "loupe", "grid-unit"] {
            click(&mut rt, &format!("tool-overlay-{id}"));
        }
        assert!(!rt.state.overlays.any());
        for id in all {
            assert!(!pressed(&rt, &format!("tool-overlay-{id}")), "{id} off again");
        }
        assert_eq!(keys(&rt, "overlay-grid-"), 0, "toggling off clears the drawing");
        assert!(info(&rt, READOUT).is_none());
    }

    #[test]
    fn a_tool_that_is_on_but_not_shown_reads_dimmed() {
        // The section's body over a state with the ruler on: where nothing is drawn (no screen
        // here, or the device popped out) the button is dimmed, with the reason in its tooltip.
        fn body_of(s: State) -> Runtime<State> {
            fn view(s: &State, _: &mut rune::Cx<State>) -> El {
                let ctx = Context { platform: Some(Platform::Ios), ..Context::default() };
                crate::tools::body(&tools(&ctx), s, rune::tok::theme(true))
            }
            let mut rt = Runtime::new(s, view, (600.0, 400.0), Env::new(true, 2.0));
            rt.frame(0.0);
            for _ in 0..30 {
                rt.frame(1.0 / 60.0);
            }
            rt
        }
        let accent = rune::tok::accent(0, true);
        let mut s = crate::init();
        s.overlays.mode = Mode::Ruler;
        assert!(!shown(&s), "no screen");
        let rt = body_of(s);
        let dimmed = info(&rt, "tool-overlay-ruler").expect("the ruler").fill;
        assert_ne!(dimmed, accent, "not the full pressed look");
        assert_ne!(Some(dimmed), info(&rt, "tool-overlay-grid").map(|e| e.fill), "and not idle either");
        let mut s = crate::init();
        crate::demo(&mut s);
        s.overlays.mode = Mode::Ruler;
        assert!(shown(&s));
        assert_eq!(info(&body_of(s), "tool-overlay-ruler").map(|e| e.fill), Some(accent), "shown: fully pressed");
    }

    #[test]
    fn the_3d_view_draws_the_same_overlays_on_its_screen_texture() {
        let flat = window(scene);
        let rt = window(in_3d);
        assert!(shown(&rt.state) && rt.state.scene.view3d.on);
        // The flat screen element is the scene's texture, and the layers are its children.
        let screen = info(&rt, "device-screen").expect("the screen").rect;
        let inside = |r: [f32; 4]| r[0] >= screen[0] - 1.0 && r[1] >= screen[1] - 1.0 && r[0] + r[2] <= screen[0] + screen[2] + 1.0;
        for key in ["overlay-grid-x0", "overlay-grid-y0", "overlay-safe-area", "overlay-cutout", "overlay-ruler"] {
            assert!(info(&rt, key).is_some_and(|e| inside(e.rect)), "{key} on the 3D screen");
        }
        assert_eq!(keys(&rt, "overlay-grid-"), keys(&flat, "overlay-grid-"), "the same lines as flat");
        assert!(info(&rt, READOUT).is_some(), "and the same readout");
        // Off clears it there too.
        let mut rt = rt;
        for c in [Command::Grid, Command::SafeArea, Command::Ruler, Command::Clear] {
            run(&mut rt, c);
        }
        assert_eq!(keys(&rt, "overlay-grid-"), 0);
        assert!(info(&rt, "overlay-safe-area").is_none() && info(&rt, "overlay-ruler").is_none());
    }

    #[test]
    fn the_3d_views_pointer_measures_and_picks_through_the_projection() {
        let mut rt = window(|s| {
            crate::demo(s);
            s.scene.view3d = crate::scene::Toggle { on: true, supported: true, ..crate::scene::Toggle::default() };
        });
        // The poll would take the queued touches: leave them to read.
        rt.poll = None;
        apply_to(&mut rt, Command::Ruler);
        let [x, y, w, h] = info(&rt, "device-screen").expect("the screen").rect;
        rt.state.inputs.clear();
        // Face on at 1:1 the drawn screen is where the flat one lies.
        rt.pointer_down(x + w * 0.25, y + h * 0.25);
        rt.frame(1.0 / 60.0);
        rt.pointer_move(x + w * 0.75, y + h * 0.5);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(x + w * 0.75, y + h * 0.5);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.inputs.is_empty(), "the device gets no touch: {:?}", rt.state.inputs);
        let [a, b] = rt.state.overlays.ruler.expect("a measurement");
        let (sw, sh) = rt.state.screen_size();
        let near = |p: (f32, f32), fx: f32, fy: f32| (p.0 - sw as f32 * fx).abs() < 30.0 && (p.1 - sh as f32 * fy).abs() < 30.0;
        assert!(near(a, 0.25, 0.25) && near(b, 0.75, 0.5), "{a:?} {b:?} on a {sw}x{sh} screen");
        // The magnifier: the loupe follows the pointer over the drawn screen and a click picks.
        apply_to(&mut rt, Command::Loupe);
        rt.pointer_move(x + w * 0.5, y + h * 0.5);
        rt.frame(1.0 / 60.0);
        let at = rt.state.overlays.pointer.expect("the loupe follows the pointer");
        assert!(near(at, 0.5, 0.5), "{at:?}");
        rt.frame(1.0 / 60.0);
        assert!(info(&rt, "overlay-loupe").is_some());
        rt.pointer_down(x + w * 0.5, y + h * 0.5);
        rt.pointer_up(x + w * 0.5, y + h * 0.5);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.overlays.picks.len(), 1, "a click picks a color");
        assert!(rt.state.inputs.is_empty());
        // Off, the device takes the touch again.
        apply_to(&mut rt, Command::Loupe);
        rt.pointer_down(x + w * 0.5, y + h * 0.5);
        rt.pointer_up(x + w * 0.5, y + h * 0.5);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.inputs.iter().any(|i| matches!(i, crate::Input::Down(..))), "{:?}", rt.state.inputs);
    }

    #[test]
    fn an_android_guests_reported_safe_area_replaces_the_model_for_its_turn() {
        // The model's first: the Pixel's own keep-out.
        let mut rt = window(crate::bodies::android_scene);
        run(&mut rt, Command::SafeArea);
        let model = info(&rt, "overlay-safe-area").expect("the model's safe area").rect;
        let rt = window(scene_android_os);
        let screen = info(&rt, "device-screen").expect("the screen").rect;
        let safe = info(&rt, "overlay-safe-area").expect("the reported safe area").rect;
        let hole = info(&rt, "overlay-cutout").expect("the reported hole").rect;
        let k = screen[3] / 800.0;
        let near = |got: f32, want: f32| (got - want * k).abs() < 0.75;
        assert!(near(safe[1] - screen[1], 48.0) && near(screen[1] + screen[3] - (safe[1] + safe[3]), 24.0), "{safe:?} in {screen:?}");
        assert!(safe != model, "not the model's: {safe:?}");
        // The hole is the path's bounds, not the wider bounding rect.
        assert!(near(hole[0] - screen[0], 170.0) && near(hole[1] - screen[1], 14.0) && near(hole[2], 20.0), "{hole:?} in {screen:?}");
        // A report for another turn (or device) isn't drawn: the model stands until the next one.
        let mut s = crate::init();
        scene_android_os(&mut s);
        let mut turned = s.debug.safe_area.clone().expect("a report");
        turned.1 = scene_report(Rotation::Deg90);
        s.debug.safe_area = Some(turned);
        assert!(os_safe_area(&s).is_none());
        s.debug.safe_area = Some(("another".into(), scene_report(Rotation::Deg0)));
        assert!(os_safe_area(&s).is_none());
        s.debug.safe_area = None;
        assert_eq!(keepout(&s).map(|k| k.safe()), {
            let mut m = crate::init();
            crate::bodies::android_scene(&mut m);
            keepout(&m).map(|k| k.safe())
        });
    }

    #[test]
    fn the_overlay_asks_an_android_guest_once_per_turn_and_again_later() {
        let mut s = crate::init();
        crate::bodies::android_scene(&mut s);
        assert_eq!(wants_os_safe_area(&s), None, "the safe area is off");
        s.overlays.safe_area = true;
        // A headless scene has no live screen, so nothing is asked of a guest there.
        assert_eq!(wants_os_safe_area(&s), None);
        let d = &mut s.debug;
        assert!(d.safe_area_due("A", Rotation::Deg0, 0.0), "never asked");
        d.asked_safe_area("A", Rotation::Deg0, 0.0, true);
        assert!(!d.safe_area_due("A", Rotation::Deg90, 1.0), "one at a time");
        d.asked_safe_area("A", Rotation::Deg0, 0.0, false);
        assert!(!d.safe_area_due("A", Rotation::Deg0, 5.0), "fresh");
        assert!(d.safe_area_due("A", Rotation::Deg90, 5.0), "a turn asks again");
        assert!(d.safe_area_due("B", Rotation::Deg0, 5.0), "so does another device");
        assert!(d.safe_area_due("A", Rotation::Deg0, crate::debug::SAFE_AREA_REFRESH), "and time");
    }

    #[test]
    fn the_scenes_draw_every_overlay() {
        let rt = window(scene);
        assert!(keys(&rt, "overlay-grid-") > 10);
        assert!(info(&rt, "overlay-cutout").is_some() && info(&rt, "overlay-ruler").is_some());
        assert!(text_of(&rt, "overlay-measure").is_some_and(|m| m.starts_with("304.6 px")));
        let rt = window(scene_android);
        assert!(info(&rt, "overlay-loupe").is_some());
        assert_eq!(text_of(&rt, "overlay-contrast").as_deref(), Some("Contrast 15.45:1 · AAA"));
        let rt = window(scene_android_os);
        assert!(info(&rt, "overlay-safe-area").is_some() && info(&rt, "overlay-cutout").is_some());
    }
}
