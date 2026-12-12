//! The window: a device picker on the left (grouped by platform), the live screen and the controls
//! its form factor has in the middle (the canvas holds the device alone), and the right sidebar
//! ([`crate::sidebar`], #662): an animated tab bar over one pane at a time (Tools, Logs, Network,
//! Storage, Processes, Preferences, Database, Certificates, Memory).

use rune::tok::{self, Theme, radius, type_};
use rune::{Color, Cx, Drag, El, HelpLook, Icon, KeyEvent, Phase, PointerEvent, SurfaceFit, Tx, col, el, row, text};
use sim_core::device::{DeviceInfo, DeviceState};
use sim_core::form_factor::Shape;
use sim_core::rotation::Rotation;

use crate::host_look::{self, HostLook};
use crate::layouts::Layout;
use crate::registry::{ViewCx, ViewSlot, views};
use crate::sidebar::PaneId;
use crate::{Action, Input, State, icons};

/// Seconds the pointer rests on an element before its tooltip shows.
pub const TOOLTIP_DELAY: f64 = 0.32;

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    // Windows' text size (#2020): the window scales with it, before anything reads its width.
    cx.zoom(host_look::text_zoom(host_look::look_of(s).is_windows(), cx.system_text_scale(), s.settings_ui.text_scale));
    // The window's width, before anything lays out for it: this pass collapses the panes a narrow
    // window has no room for, with no `on_layout` round trip (#1364, anomalyco/rune#3092).
    crate::panes::size_to(s, cx.window_size().0);
    // Tooltips are drawn by Rune in the window (captures include them), after the ~320 ms a
    // pointer rests on an element (rune#1037), not by the host's own.
    let host = HostLook::of(s, cx);
    host_look::begin_frame(host);
    // The frame's facts (#2017): the host a scene emulates, and what the caption buttons take.
    crate::window_frame::begin_frame(s.settings_ui.frame, cx.chrome_insets());
    cx.help_look(HelpLook::system(host.dark).delay(TOOLTIP_DELAY));
    let t = host.theme();
    // The mark's clock: none under the system's reduced motion, so every mark rests.
    let clock = (!cx.system_reduced_motion()).then_some(s.mark.t);
    // The sidebar is there whether or not a screen is (#560): a selection, a boot or a pop-out
    // never shows or hides it. Its tab bar lays out for the width it was last given (the first
    // frame's too, as the toolbar's room is).
    let tabs_w = cx.layout_with("sidebar-tabs", |r| r[2].floor());
    let panel = on_layer(&host, t, crate::sidebar::panel(s, t, tabs_w));
    // The toolbar's room is what the layout gave it, read back in the same commit (the first
    // frame too: a headless snap has only one): not worked out from the window's width.
    let room = cx.layout_with("controls", |r| r[2].floor());
    let tools = Toolbar::of(s, room);
    // The columns, each to the window's top edge with its own top area (#607): what the traffic
    // lights take of the leading edge is where the list's toggle starts, open or docked.
    let leading = crate::window_frame::leading(cx.titlebar_inset());
    // The record bar centers on the stage's width as the last layout gave it.
    let stage_w = cx.layout_with("stage-area", |r| r[2].floor());
    let (reduced, stage) = (cx.is_reduced_motion(), on_layer(&host, t, stage(s, &tools, t, clock, leading, stage_w)));
    // The 3D view's environment holds its motion still under reduced motion (#1383).
    crate::scene::environment::note_reduced_motion(s, reduced);
    s.ripple.note_reduced_motion(reduced);
    // A page of the left pane's bottom group takes the stage's place (#1348, #1349).
    let stage = match crate::placement::open_page(s).filter(|_| !s.presenting) {
        Some(pane) => on_layer(&host, t, crate::placement::page(s, pane, leading, t)),
        None => stage,
    };
    let list = |s: &State| {
        let list = sidebar(s, t, clock, leading);
        if host.windows() { list.fill(host.list_fill(t)) } else { list }
    };
    // The prototype layouts (#281) replace the arrangement; the default is the panes as ever.
    // Presenting takes every layout's arrangement away: the stage alone (#842).
    let root = match if s.presenting { Layout::Panes } else { s.layout } {
        Layout::Panes => crate::panes::layout(s, t, leading, reduced, list(s), stage, panel),
        Layout::Placed => crate::panes::layout(s, t, leading, reduced, list(s), stage, panel),
        Layout::Rail => {
            let root = crate::panes::layout(s, t, leading, reduced, list(s), stage, panel);
            if crate::panes::rail_shown(s) { root.child(crate::layouts::rail(s, t)) } else { root }
        }
        Layout::Grid => crate::layouts::grid(s, t, clock, leading, cx),
        Layout::Tabs => crate::tabs::window(s, t, clock, leading, reduced, stage, panel, cx),
    };
    // The window's own fill is the material's to show under Mica (or the base, or the contrast
    // theme's ground).
    let root = if host.windows() { root.fill(host.window_fill()) } else { root };
    // A scene emulating Windows' frame on another host draws the caption buttons Rune draws there.
    // An inactive window dims its caption glyphs on Windows, as Windows dims its own (#2017).
    let inactive = crate::window_frame::inactive_ink(crate::window_frame::host(), s.focused, host.dark, host.contrast);
    if let Some(ink) = inactive {
        cx.caption_color(ink);
    }
    let root = root.children(crate::window_frame::stand_in_caption(inactive.unwrap_or(t.text)));
    // Windows' app icon at the band's left (#2017).
    let root = root.children(crate::window_frame::app_icon());
    let root = match tools.menu(s, t) {
        Some(menu) => root.child(menu),
        None => root,
    };
    // Windows' menu bar's open menu (#2018).
    let root = root.children(crate::menubar::dropdown(s, t));
    let cx_views = ViewCx { t, live: s.player.shown().is_none(), stage_w };
    let root = root.children(views(ViewSlot::WindowMenu, s, &cx_views));
    // The sidebar tab bar's … menu.
    let root = root.children(crate::sidebar::tab_menu::<State>(
        &crate::placement::offered(s),
        crate::sidebar::selected(s),
        tabs_w,
        s.sidebar.menu && crate::panes::shown(s, crate::panes::Side::Inspector),
        t,
    ));
    // Menus, sheets, the palette and Settings over everything ([`crate::registry::VIEWS`]).
    root.children(views(ViewSlot::WindowOverlay, s, &cx_views))
}

/// The Windows look's content layer under the stage and the inspector; the macOS look leaves a
/// column as it is.
fn on_layer(host: &HostLook, t: Theme, column: El) -> El {
    match host.content_fill(t) {
        Some(layer) => column.fill(layer),
        None => column,
    }
}

/// A toolbar button: an icon (labeled for accessibility), with visible text only for the primary
/// action, which also gets the accent fill.
fn button(key: &str, glyph: &'static Icon, label: &str, action: Action, primary: bool, t: Theme) -> El {
    let b = crate::debug::icon_button(key, glyph, label, primary || key == "refresh-button", t, move |s: &mut State| {
        s.actions.push(action.clone())
    });
    if primary { b.fill(host_look::accent()) } else { b }
}

/// The 3D view's toggle (#591): a cube.
pub static CUBE: Icon = Icon {
    name: "simee-cube",
    view: 24.0,
    body: r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linejoin="round"><path d="M12 3 20 7.5v9L12 21l-8-4.5v-9L12 3Z"/><path d="M4 7.5 12 12l8-4.5M12 12v9"/></g>"#,
};

/// The toolbar's overflow menu: three dots.
pub static MORE: Icon = Icon {
    name: "simee-more",
    view: 24.0,
    body: r#"<g fill="currentColor"><circle cx="5.5" cy="12" r="1.7"/><circle cx="12" cy="12" r="1.7"/><circle cx="18.5" cy="12" r="1.7"/></g>"#,
};

/// What the 3D view's toggle says: "3D view (⌘3)", Ctrl+3 on Windows.
pub fn view3d_label() -> String {
    format!("3D view ({})", crate::shortcut_label::VIEW3D.label())
}

/// A toggle for a toolbar or a column's top area: pressed (the accent fill, and `checked` for
/// assistive technology) while `on`. With a reason it can't be used (`why`), it's dimmed, takes
/// no press, and its tooltip is the reason; otherwise its tooltip is its label.
pub fn toggle_button(key: &str, glyph: &'static Icon, label: &str, on: bool, why: Option<&str>, t: Theme) -> El {
    let b = row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .help(why.unwrap_or(label).to_owned())
        .checked(on)
        .h(28.0)
        .px(7.0)
        .center_y()
        .radius(radius::SM)
        .fill(if on { host_look::accent() } else { t.control_off });
    match why {
        Some(_) => b.disabled(true).child(rune::icon(glyph, 15.0).color(t.text_secondary.alpha(0.5))),
        None => {
            // On the Windows look the accent's own ink (black on the dark theme's light blue).
            let ink = if on && host_look::current().windows() { host_look::on_accent() } else { t.text };
            b.child(rune::icon(glyph, 15.0).color(ink))
        }
    }
}

/// The 3D view's toggle for the device on the stage: pressed while the view shows, and dimmed with
/// the reason where it can't (no compositor, a device with no body). A press is ⌘3's
/// [`Action::ToggleView3d`], so the status line and the view agree whichever was used.
pub fn view3d_button(s: &State, t: Theme) -> El {
    let why = if !s.scene.view3d.supported {
        Some(crate::scene::UNAVAILABLE)
    } else if crate::scene::body_for(s).is_none() {
        Some(crate::scene::NO_BODY.as_str())
    } else {
        None
    };
    let b = toggle_button("view3d-button", &CUBE, &view3d_label(), crate::scene::active(s).is_some(), why, t);
    if why.is_some() { b } else { b.on_press(|s: &mut State| s.actions.push(Action::ToggleView3d)) }
}

/// One of the stage toolbar's device buttons: on the toolbar while there's room, else in its
/// overflow menu ([`Toolbar`]).
#[derive(Clone)]
struct Tool {
    key: String,
    glyph: &'static Icon,
    label: String,
    action: Action,
    /// Why it can't be pressed now: dimmed, with this as its tooltip.
    why: Option<String>,
}

/// A device button and the gap before it, in points: the icon (15) and its padding (7 each side),
/// and the toolbar's gap (8).
const TOOL_W: f32 = 15.0 + 14.0 + 8.0;

/// The device title keeps at least this much of the toolbar before buttons go to the overflow
/// menu.
const TITLE_MIN: f32 = 140.0;

/// The stage toolbar's device buttons (#588, #591): the device's own, its log, and the 3D view's
/// face on and flip, as many as fit after the title, the rest in an overflow menu (…) at the
/// end. The 3D toggle never goes there: it stays beside the device's buttons. The panes'
/// toggles docked on the stage's edge are outside the toolbar's room (the `controls` row's width),
/// so nothing here can push them off.
struct Toolbar {
    /// Whether the 3D toggle shows (a running device on the stage).
    view3d: bool,
    shown: Vec<Tool>,
    more: Vec<Tool>,
}

impl Toolbar {
    /// `room` is the width the layout gave the toolbar row (`None` before its first layout).
    fn of(s: &State, room: Option<f32>) -> Toolbar {
        let mut tools = Vec::new();
        let popped = s.selected.as_deref().is_some_and(|u| s.popouts.is_open(u));
        let device = s.selected_info().filter(|_| s.showing_screen() && !popped);
        if let Some(d) = device {
            for c in crate::controls::for_device(d) {
                tools.push(Tool { key: c.key.into(), glyph: c.icon, label: c.label.into(), action: c.action, why: None });
            }
            // Android XR glasses and their phone (#1451): beside the device's own, before Shut Down
            // and the screenshot, as CarPlay sits on an iPhone.
            if let Some(v) = crate::link_control::view(d, &s.devices, &s.links) {
                let b = crate::link_control::button(&d.udid, &v);
                let at = tools.iter().position(|t| t.key == "screenshot-button").unwrap_or(tools.len());
                let action = b.action.unwrap_or(Action::Link(crate::link_control::Op::Picker(String::new())));
                tools.insert(
                    at,
                    Tool { key: crate::link_control::KEY.into(), glyph: crate::link_control::icon(&v), label: b.label, action, why: b.why },
                );
            }
            // Share (#266): a stream of the device over WebRTC, on both platforms; before the
            // screenshot, dimmed while its call is out.
            {
                let (label, why) = crate::share::toolbar(s, &d.udid);
                let at = tools.iter().position(|t| t.key == "screenshot-button").unwrap_or(tools.len());
                let action = Action::Share(crate::share::Op::Toggle);
                tools.insert(at, Tool { key: crate::share::BUTTON_KEY.into(), glyph: &icons::EXPORT, label, action, why });
            }
            if d.state == DeviceState::Booted {
                // The sidebar's Logs pane, and back (#662). Popping out is the title menu's Open
                // In (#608), and ⌘⇧O.
                let logs = crate::sidebar::PaneId::Logs;
                tools.push(Tool {
                    key: "logs-button".into(),
                    glyph: logs.icon(),
                    label: logs.help(),
                    action: Action::TogglePane(logs),
                    why: None,
                });
            }
        } else if let Some(d) = s.selected_info() {
            // Share stays on the toolbar of a device that isn't showing a screen, dimmed with the
            // reason, so a press is never dropped without a word (#1731).
            let (label, why) = crate::share::toolbar(s, &d.udid);
            tools.push(Tool {
                key: crate::share::BUTTON_KEY.into(),
                glyph: &icons::EXPORT,
                label,
                action: Action::Share(crate::share::Op::Toggle),
                why,
            });
        }
        // The 3D view's own: face on (⌘0) and flip (⌘F); orbit, pan and zoom are on the pointer.
        if crate::scene::active(s).is_some() {
            use crate::scene::Command;
            tools.push(Tool {
                key: "face-on-button".into(),
                glyph: &icons::FACE_ON,
                label: format!("Face on ({})", crate::shortcut_label::FACE_ON.label()),
                action: Action::View3d(Command::FaceOn),
                why: None,
            });
            tools.push(Tool {
                key: "flip-button".into(),
                glyph: &icons::FLIP,
                label: format!("Flip ({})", crate::shortcut_label::FLIP.label()),
                action: Action::View3d(Command::Flip),
                why: None,
            });
        }
        // A recording on the stage (#1054): the live device's controls stay where they were,
        // dimmed with the reason, and the 3D view waits for the live screen.
        if s.player.showing() {
            tools.iter_mut().for_each(|t| t.why = Some(crate::player::LIVE_OFF.into()));
        }
        let view3d = device.is_some() && !s.player.showing();
        // What's left of the toolbar's row for buttons: the title's minimum, the Boot button or the
        // job, and the 3D toggle first.
        let room = room.map(|w| w - TITLE_MIN - lead_width(s) - if view3d { TOOL_W } else { 0.0 });
        let fit = room.map_or(tools.len(), |r| (r / TOOL_W).floor().max(0.0) as usize);
        let more = if fit < tools.len() { tools.split_off(fit.saturating_sub(1)) } else { Vec::new() };
        Toolbar { view3d, shown: tools, more }
    }

    /// The toolbar's buttons after the title and the Boot button or job.
    fn buttons(&self, s: &State, t: Theme) -> Vec<El> {
        let mut out: Vec<El> = self
            .shown
            .iter()
            .map(|c| match &c.why {
                Some(why) => toggle_button(&c.key, c.glyph, &c.label, false, Some(why), t),
                None => button(&c.key, c.glyph, &c.label, c.action.clone(), false, t),
            })
            .collect();
        if self.view3d {
            // Beside the device's buttons, before the 3D view's own.
            let at = self.shown.iter().position(|c| matches!(c.action, Action::View3d(_))).unwrap_or(out.len());
            out.insert(at, view3d_button(s, t));
        }
        if !self.more.is_empty() {
            let open = s.panes.toolbar_menu;
            let names: Vec<&str> = self.more.iter().map(|c| c.label.as_str()).collect();
            let label = format!("More: {}", names.join(", "));
            out.push(toggle_button("toolbar-more", &MORE, &label, open, None, t).on_press(|s: &mut State| {
                s.panes.toolbar_menu = !s.panes.toolbar_menu;
            }));
        }
        out
    }

    /// The overflow menu, while it's open: under its button, over the window. A pick, a press
    /// outside it or Escape closes it.
    fn menu(&self, s: &State, t: Theme) -> Option<El> {
        if !s.panes.toolbar_menu || self.more.is_empty() {
            return None;
        }
        let mut menu = col()
            .key("toolbar-menu")
            .role("menu")
            .label("More")
            .anchored("toolbar-more", rune::Side::Bottom, rune::Align::End, 4.0)
            .modal(true, |s: &mut State| s.panes.toolbar_menu = false)
            .min_w(180.0)
            .padding(4.0)
            .gap(2.0)
            .radius(radius::MD)
            .fill(t.card)
            .border(1.0, t.card_border)
            .shadow(6.0, 18.0, Color::BLACK.alpha(0.45));
        for c in &self.more {
            let action = c.action.clone();
            menu = menu.child(
                row()
                    .key(format!("{}-more", c.key))
                    .role("menuitem")
                    .label(c.label.clone())
                    .h(28.0)
                    .px(8.0)
                    .gap(8.0)
                    .center_y()
                    .radius(radius::SM)
                    .hover(t.hover)
                    .on_press(move |s: &mut State| {
                        s.panes.toolbar_menu = false;
                        s.actions.push(action.clone());
                    })
                    .child(rune::icon(c.glyph, 15.0).color(t.text))
                    .child(text(c.label.clone()).font(type_::LABEL).color(t.text)),
            );
        }
        Some(menu)
    }
}

/// Closes the overflow menu's flag once nothing overflows (a wider window, a hidden panel, a device
/// that stopped), so it doesn't reopen on its own when the toolbar next overflows. Returns whether
/// it changed anything.
pub fn close_stale_menu(s: &mut State) -> bool {
    if !s.panes.toolbar_menu || !Toolbar::of(s, (s.panes.toolbar_w > 0.0).then_some(s.panes.toolbar_w)).more.is_empty() {
        return false;
    }
    s.panes.toolbar_menu = false;
    true
}

/// What the Boot button or the selected device's job takes of the toolbar, with its gap.
fn lead_width(s: &State) -> f32 {
    let booted = s.selected_info().is_some_and(|d| d.state == DeviceState::Booted);
    match s.selected.as_deref().and_then(|u| s.jobs.label(u)) {
        // The mark and the label's characters, about 7 points each.
        Some(busy) => 20.0 + 8.0 + 7.0 * busy.chars().count() as f32 + 8.0,
        None if s.selected.is_some() && !booted => 80.0,
        None => 0.0,
    }
}

/// The left pane, simee's navigation column (#602), from the top: its top area (the toggle beside
/// the traffic lights, and Refresh), the window's work, the search field, the list (Booted, then
/// Not running), the New device button, and simee-wide toggles pinned at the bottom
/// ([`sidebar_bottom`]). The list scrolls between the search field and the button, so the button
/// and the toggles stay in sight however long it grows.
fn sidebar(s: &State, t: Theme, clock: Option<f32>, leading: f32) -> El {
    // Refresh at the top area's end: an icon, so the toggle and it fit the narrowest list. The
    // layout's switch before it (#1352).
    let bar = crate::panes::sidebar_bar(leading).child(crate::tabs::layout_switch(s, t)).child(crate::debug::icon_button(
        "refresh-button",
        &icons::REFRESH,
        "Refresh",
        false,
        t,
        |s: &mut State| s.actions.push(Action::Refresh),
    ));
    // Work for the whole window, and how many other devices have a job: on a line of its own
    // under the top area, so "1 device booting" isn't cut short beside Refresh (#580).
    let window_work = s.window_busy.map(str::to_owned).or_else(|| crate::jobs::others_summary(&s.jobs, s.selected.as_deref()));
    let work = window_work.map(|work| {
        row()
            .key("window-busy-row")
            .w_full()
            .gap(6.0)
            .center_y()
            .child(crate::mark::mark(sim_body::mark::Motion::Working, clock, 14.0).key("window-busy-mark"))
            .child(text(work).key("window-busy").font(type_::MONO_CAPTION).color(t.text_secondary).truncate().min_w(0.0))
    });
    let search = rune::text_input(&s.list.search, type_::BODY)
        .key(crate::list::SEARCH_KEY)
        .label("Search devices")
        .single_line()
        .placeholder(format!("Search devices ({})", crate::shortcut_label::SEARCH.label()), t.text_secondary)
        .color(t.text)
        .grow(1.0)
        .min_w(0.0)
        .h(crate::list::SEARCH_HEIGHT)
        .px(8.0)
        .align_y(rune::Align::Center)
        .radius(radius::SM)
        .fill(t.control_off)
        .on_edit(|s: &mut State| &mut s.list.search)
        .on_input_change(|s: &mut State, _: &mut Tx| crate::list::query_changed(s))
        .on_input_key(crate::list::search_key);
    let content = col()
        .key("sidebar-content")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(12.0)
        .pt(2.0)
        .gap(8.0)
        .children(work)
        .child(row().w_full().gap(6.0).center_y().child(search).child(crate::list::sort_button(s, t)))
        .children(crate::resources::host_summary(s, t))
        .child(crate::list::view(s, t, clock));
    let new_device = nav_item(
        NavItem { key: "new-device-button", glyph: &icons::PLUS, label: "New device", hint: None, help: "Create an iOS or Android device" },
        s.new_device.showing(),
        s,
        t,
    )
    .on_press(crate::new_device::open);
    col()
        .key("sidebar")
        .h_full()
        .fill(crate::panes::pane_fill(t))
        .child(bar)
        .child(content)
        .child(col().w_full().px(8.0).pt(6.0).child(new_device))
        .child(sidebar_bottom(s, t))
}

/// One line of the navigation column: an icon, a label, and a shortcut at its end.
struct NavItem<'a> {
    key: &'a str,
    glyph: &'static Icon,
    label: &'a str,
    hint: Option<String>,
    help: &'a str,
}

/// A navigation line: pressed (the selection's tint, and `checked`) while `on`.
fn nav_item(item: NavItem, on: bool, s: &State, t: Theme) -> El {
    let hint = item.hint.map(|h| text(h).font(type_::MONO_CAPTION).color(t.text_secondary));
    let mut b = row()
        .key(item.key.to_owned())
        .role("button")
        .label(item.label.to_owned())
        .help(item.help.to_owned())
        .checked(on)
        .w_full()
        .h(30.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(radius::SM)
        .hover(t.hover)
        .child(rune::icon(item.glyph, 15.0).color(t.text))
        .child(text(item.label.to_owned()).font(type_::BODY).color(t.text).grow(1.0).min_w(0.0).truncate())
        .children(hint);
    if on {
        b = b.fill(selection(t, s.dark).fill);
    }
    b
}

/// What the Resources toggle's tooltip says.
pub fn resources_help() -> String {
    format!("Show or hide host and device resources in the device list ({})", crate::panes::ViewItem::Resources.shortcut())
}

/// What the left pane's Settings entry says (#1370).
pub fn settings_help() -> String {
    format!(
        "Settings for this host and every device: screenshots, layout, Android ports, the tooling policy, the API ({})",
        crate::shortcut_label::SETTINGS.label()
    )
}

/// The left pane's simee-wide toggles, pinned at its bottom (#602): what isn't about one device.
/// - **Resources** (performance): resource mode's toggle. It turns the list above it into
///   resource mode and back (#701, [`crate::resources::toggle`]), and is pressed while the mode
///   is on. ⌘⌥R does the same.
/// - **Settings**: opens the Settings window ([`crate::settings_window`], #1370), or brings it
///   forward; pressed while it is open. ⌘, does the same.
/// - **API**: whether this window serves simee's API (the socket scripts and `simee` reach the
///   window's devices through), with the socket in its tooltip, or, when it couldn't serve, a red
///   dot and why in its tooltip (#725). It is a status, not a switch: the window starts the
///   server and has no way to stop it.
///
/// Its entries are [`crate::registry::VIEWS`]' [`ViewSlot::SidebarBottom`] rows.
pub fn sidebar_bottom(s: &State, t: Theme) -> El {
    let cx = ViewCx { t, live: s.player.shown().is_none(), stage_w: None };
    col().key("sidebar-bottom").w_full().px(8.0).pt(4.0).pb(10.0).gap(2.0).children(views(ViewSlot::SidebarBottom, s, &cx))
}

/// The bottom group's Resources toggle ([`sidebar_bottom`]).
pub fn resources_entry(s: &State, t: Theme) -> El {
    nav_item(
        NavItem {
            key: "resources-toggle",
            glyph: &icons::GAUGE,
            label: "Resources",
            hint: Some(crate::panes::ViewItem::Resources.shortcut()),
            help: &resources_help(),
        },
        crate::panes::ViewItem::Resources.on(s),
        s,
        t,
    )
    .on_press(|s: &mut State, tx: &mut Tx| crate::panes::sliding(s, tx, |s| crate::resources::toggle(s, crate::panes::Cause::Button)))
}

/// The bottom group's API status ([`sidebar_bottom`]).
pub fn api_status(s: &State, t: Theme) -> El {
    let (dot, word, help) = match (&s.socket, &s.socket_error) {
        (Some(sock), _) => (tok::accent(4, true), "on", format!("This window serves the simee API on {sock}")),
        // It tried and couldn't (#725): red, and the reason with what to do about it.
        (None, Some(why)) => (tok::accent(2, true), "off", format!("This window isn't serving the simee API: {why}")),
        (None, None) => (t.text_secondary.alpha(0.5), "off", "This window isn't serving the simee API".to_owned()),
    };
    row()
        .key("api-status")
        .role("status")
        .label(format!("API {word}"))
        .help(help)
        .w_full()
        .h(30.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .child(rune::icon(&icons::TERMINAL, 15.0).color(t.text))
        .child(text("API").font(type_::BODY).color(t.text).grow(1.0))
        .child(el().key("api-status-dot").size(7.0, 7.0).radius(3.5).fill(dot))
        .child(text(word).key("api-status-word").font(type_::MONO_CAPTION).color(t.text_secondary))
}

/// The bottom group's Settings entry ([`sidebar_bottom`]): configuration set once, for the host
/// and every device (#1370), in the Settings window.
pub fn settings_entry(s: &State, t: Theme) -> El {
    nav_item(
        NavItem {
            key: "settings-toggle",
            glyph: &icons::GEAR,
            label: "Settings",
            hint: Some(crate::shortcut_label::SETTINGS.label()),
            help: &settings_help(),
        },
        s.settings_ui.is_open(),
        s,
        t,
    )
    .on_press(crate::settings_window::open)
}

/// The entries of the pages of what isn't about one device (#1348, #1349, #1372): Tooling (the
/// host's SDKs), Recordings and Camera sources, in every layout with a left pane
/// ([`crate::placement::pages_in`]). A press opens or closes the page in the stage's place.
pub fn page_entries(s: &State, t: Theme) -> Vec<El> {
    entries_for(s, &crate::placement::pages_in(s), t)
}

/// The bottom group's entries for `pages`, each opening its page in the stage's place. Past
/// [`crate::placement::GROUP_MAX`] entries in the group they fold under one "Host pages"
/// disclosure (#1372), which is pressed while one of its pages is open.
pub fn entries_for(s: &State, pages: &[PaneId], t: Theme) -> Vec<El> {
    let entry = |pane: PaneId| {
        let open = s.layouts.page == Some(pane);
        let key = format!("{}-toggle", pane.id());
        nav_item(
            NavItem { key: &key, glyph: pane.icon(), label: pane.name(), hint: None, help: crate::placement::page_help(pane) },
            open,
            s,
            t,
        )
        .on_press(move |s: &mut State| crate::placement::toggle_page(s, pane))
    };
    if !crate::placement::folds(pages.len()) {
        return pages.iter().map(|p| entry(*p)).collect();
    }
    let unfolded = s.layouts.pages_open;
    let names = pages.iter().map(|p| p.name()).collect::<Vec<_>>().join(", ");
    let help = format!("{} the host's pages: {names}", if unfolded { "Hide" } else { "Show" });
    let open_inside = s.layouts.page.is_some_and(|p| pages.contains(&p));
    let disclosure = nav_item(
        NavItem {
            key: "pages-disclosure",
            glyph: if unfolded { &icons::CHEVRON_DOWN } else { &icons::CHEVRON_RIGHT },
            label: "Host pages",
            hint: None,
            help: &help,
        },
        open_inside && !unfolded,
        s,
        t,
    )
    .expanded(unfolded)
    .on_press(|s: &mut State| s.layouts.pages_open = !s.layouts.pages_open);
    let mut out = vec![disclosure];
    if unfolded {
        out.extend(pages.iter().map(|p| entry(*p).pl(20.0)));
    }
    out
}

/// One device's row: its state mark (booting while a boot from here runs), name and platform. A
/// click or Return selects it and boots it when it is shut down; ⌥ selects only ([`crate::list::activate`]).
/// Its keys name the device ([`row_key`]), never its place: focus follows the device when a
/// rescan or a boot reorders the list, so Return presses the row the user focused. A right-click
/// opens the device's actions menu, the title's own ([`crate::device_menu`]).
pub fn device_row(s: &State, i: usize, highlighted: bool, t: Theme, clock: Option<f32>) -> El {
    let d = &s.devices[i];
    let selected = s.selected.as_deref() == Some(d.udid.as_str());
    // An AVD this host can't boot is dimmed and says so (#2615).
    let blocker = s.scan.blockers.get(&d.udid);
    let highlight = selection(t, s.dark);
    // The row's mark agrees with the stage: a job on the device turns it.
    let job = s.jobs.label(&d.udid);
    let motion = job.map_or_else(|| crate::mark::for_device(d.state), crate::mark::for_busy);
    let moving = job.is_some() || crate::mark::moves(d.state);
    let state_mark = crate::mark::toned(motion, clock.filter(|_| moving), Some(crate::mark::tone(d.platform)), 16.0)
        .key(row_key("device-mark", &d.udid));
    let (udid, menu_udid, key_udid, drag_udid) = (d.udid.clone(), d.udid.clone(), d.udid.clone(), d.udid.clone());
    let popped = s.popouts.is_open(&d.udid).then(|| crate::popout::row_mark(&d.udid, t));
    let mut badge = platform_badge(d, t).key(row_key("device-platform", &d.udid));
    if selected {
        // The secondary color is too faint on the tint.
        badge = badge.color(t.text);
    }
    // The bar's slot is there on every row, so names line up whichever is selected.
    let bar =
        el().key(row_key("device-bar", &d.udid)).w(3.0).h(16.0).radius(1.5).fill(if selected { highlight.bar } else { Color::TRANSPARENT });
    // The row's name, or the rename field its menu opened (#608).
    let name = match s.device_menu.renaming(&d.udid, crate::device_menu::Place::Row) {
        Some(r) => crate::device_menu::rename_field(r, &s.device_menu.name, type_::BODY, s.dark, t).grow(1.0).min_w(0.0),
        None => text(crate::list::display_name(d))
            .font(type_::BODY)
            .color(if blocker.is_some() { t.text_secondary } else { t.text })
            .grow(1.0)
            .truncate(),
    };
    let line = row().w_full().h(30.0).center_y().child(bar).child(
        row()
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .pl(5.0)
            .pr(8.0)
            .gap(8.0)
            .center_y()
            .child(state_mark)
            .child(name)
            .children(popped)
            .child(badge)
            .children(crate::resources::row_actions(s, d, t))
            .children(crate::list::device_eye(s, d, t)),
    );
    // Resource mode's sparklines go on a line of their own under the name ([`crate::list::row_extras`]).
    let mut item = col()
        .key(row_key("device-row", &d.udid))
        .role("button")
        .label(match blocker {
            Some(_) => format!("{}, {}, can't boot on this host", crate::list::display_name(d), d.label()),
            None => format!("{}, {}", crate::list::display_name(d), d.label()),
        })
        .focusable(true)
        .press_on_return()
        .hover_group()
        .on_key(move |s: &mut State, k: &KeyEvent, tx: &mut Tx| crate::list::row_key(s, &key_udid, k, tx))
        .focus_selected(selected)
        .w_full()
        .radius(radius::SM)
        .on_press(move |s: &mut State, tx: &mut Tx| crate::list::activate(s, &udid, tx.mods().alt))
        .on_secondary_press(move |s: &mut State, press, tx: &mut Tx| crate::device_menu::row_menu(s, &menu_udid, press, tx))
        // Dragged onto the stage, into a pane or toward its edge ([`crate::split_view`], #1458).
        .on_drag(move |s: &mut State, d: &mut Drag, tx: &mut Tx| {
            crate::split_view::drag(s, crate::split_view::Source::Device(drag_udid.clone()), d);
            tx.request_poll();
        })
        .child(line)
        .children(crate::list::row_extras(s, d, t).map(|e| e.pb(4.0)));
    if let Some(why) = blocker {
        item = item.help(format!("Can't boot on this host: {why}"));
    }
    if selected {
        item = item.fill(highlight.fill);
    } else if highlighted {
        item = item.fill(t.hover);
    }
    item
}

/// The key of a device row's `part` (`device-row`, `device-mark`, `device-bar`,
/// `device-platform`, `device-popped`) for `udid`: `device-row:pixel_9`. The colon can't be in a
/// fixed key (`device-screen`) nor in a part, so no AVD name makes a key that's another's: an AVD
/// named `screen` is `device-row:screen`, and `x-mark`'s row isn't `x`'s mark (#571).
pub fn row_key(part: &str, udid: &str) -> String {
    format!("{part}:{udid}")
}

/// How the selected device's row is drawn.
pub struct Selection {
    /// The row: the sidebar tinted toward the accent, under the primary text color.
    pub fill: Color,
    /// A bar at the row's leading edge in the accent, which stands out from the sidebar on its
    /// own (the tint alone would be too faint at 3:1 without washing out the text).
    pub bar: Color,
}

/// The selected row's colors for theme `t` (`dark` or light). The text on the tint and the bar
/// against the sidebar meet WCAG's 4.5:1 and 3:1 in both (a test checks).
pub fn selection(t: Theme, dark: bool) -> Selection {
    let accent = if host_look::current().windows() { host_look::accent() } else { tok::accent(0, dark) };
    Selection { fill: t.card.mix(accent, if dark { 0.24 } else { 0.14 }), bar: accent }
}

/// The device's sub-platform (`iPadOS`, `watchOS`, `Wear OS`), else its platform.
pub fn platform_badge(d: &DeviceInfo, t: Theme) -> El {
    text(platform_name(d)).font(type_::MONO_CAPTION).color(t.text_secondary)
}

/// A device's platform as its badge says it: the sub-platform (`iPadOS`) when it has one.
pub fn platform_name(d: &DeviceInfo) -> &'static str {
    d.sub_platform.map_or_else(|| d.platform.label(), |s| s.label())
}

pub use sim_core::runtime_label::runtime_label;

/// The stage (#607): from the window's top edge, its toolbar floating in its top area (with a
/// closed pane's toggle docked at either end, [`crate::panes::stage_bar`]), and the device centered
/// in the space below it, so the toolbar never covers it.
fn stage(s: &State, tools: &Toolbar, t: Theme, clock: Option<f32>, leading: f32, stage_w: Option<f32>) -> El {
    let mut controls = row().key("controls").gap(8.0).center_y().on_layout(|s: &mut State, r: [f32; 4]| s.panes.toolbar_w = r[2].floor());
    // The device's name and the chevron of its actions menu, or the rename field (#608).
    controls = controls.child(crate::device_menu::title(s, t));
    controls = controls.children(crate::device_header::view(s, t));
    let booted = s.selected_info().is_some_and(|d| d.state == DeviceState::Booted);
    let popped = s.selected.as_deref().filter(|u| s.popouts.is_open(u));
    // The selected device's own job only (#558): another device's boot isn't this one's.
    let job = s.selected.as_deref().and_then(|u| s.jobs.label(u));
    if let Some(busy) = job {
        controls = controls
            .child(crate::mark::mark(crate::mark::for_busy(busy), clock, 20.0).key("busy-mark"))
            .child(text(busy).key("busy").font(type_::BODY).color(t.text_secondary));
    } else if let Some(udid) = s.selected.as_ref().filter(|_| !booted) {
        controls = controls.child(button("boot-button", &icons::PLAY, "Boot", Action::Boot(udid.clone()), true, t));
    }
    controls = controls.children(tools.buttons(s, t));
    // An opened recording plays where the device's screen was (#1054).
    let playback = s.player.shown();
    let body = match (popped, playback) {
        (Some(udid), _) => crate::popout::placeholder(udid, t),
        (None, Some(p)) => crate::player::canvas(p, &s.prefs.current.tool_layout.hidden_lanes(), s.dark, t),
        (None, None) if s.showing_screen() => screen(s),
        (None, None) => placeholder(s, t, clock),
    };
    let cx = ViewCx { t, live: playback.is_none(), stage_w };
    // Split into panes (#1457), the stage as it was is the focused pane's.
    let body = crate::split_view::stage_body(s, body, t);
    // The canvas is the device's alone (#662): no data view ever shares it. `stage-area` is the
    // device's box, and the anchor a framerate HUD pins over it.
    // Presenting (#842): the canvas alone. No gutters, no toolbar, no status line.
    let below = col().key("stage-body").w_full().grow(1.0).min_h(0.0).gap(12.0);
    let below = if s.presenting { below } else { below.px(16.0).pt(4.0).pb(16.0) };
    let below = below.child(
        col()
            .key("stage-area")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            // Where a device dragged from the list lands with one pane (#1458).
            .on_layout(|s: &mut State, r: [f32; 4]| s.split.stage_rect = Some(r))
            .child(body)
            // The drop highlight, HUDs, the record bar and pickers ([`crate::registry::VIEWS`]).
            .children(views(ViewSlot::StageOverlay, s, &cx)),
    );
    if s.presenting {
        // Where the title band is drawn the traffic lights sit over the top-left: a band above the
        // device keeps them off it, and moves the window.
        let band = crate::window_frame::draws_band(crate::window_frame::host())
            .then(|| crate::panes::drag_band(el().key("present-band").w_full().h(crate::panes::PRESENT_BAND)));
        return col().w_full().grow(1.0).min_w(0.0).children(band).child(below);
    }
    let below = below.children(views(ViewSlot::StageNote, s, &cx));
    col().w_full().grow(1.0).min_w(0.0).child(crate::panes::stage_bar(s, leading, controls)).child(below)
}

/// A pane the window is too narrow for: why it's gone, and that it comes back. Wrapped, not cut
/// short: at the minimum width it takes two lines (#725).
pub fn narrow_note(s: &State, t: Theme) -> Option<El> {
    crate::panes::narrow_note(s).map(|note| text(note).key("narrow-note").font(type_::LABEL).color(t.text).wrap())
}

/// The note a scripted window (`--scripted`) shows under the stage.
pub fn scripted_note(s: &State, t: Theme) -> Option<El> {
    s.scripted.then(|| text(crate::SCRIPTED_NOTE).key("scripted-note").font(type_::LABEL).color(t.text).wrap())
}

/// The window's last status message, under the stage.
pub fn status_line(s: &State, t: Theme) -> Option<El> {
    s.status.as_ref().map(|msg| text(msg.clone()).key("status").font(type_::MONO_CAPTION).color(t.text_secondary).truncate())
}

/// What the empty stage says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Empty {
    /// Nothing runs the device: boot it.
    Boot,
    /// A boot from here is waiting for the guest.
    Booting,
    /// The stock emulator runs it, on this console port: it has no display socket for simee to read.
    Stock { port: u16 },
}

impl Empty {
    /// The empty state for a device: its boot job, and the emulator advertising it.
    pub fn of(booting: bool, running: Option<&sim_android::RunningInstance>) -> Empty {
        match running {
            _ if booting => Empty::Booting,
            Some(r) if !r.simee => Empty::Stock { port: r.console_port },
            _ => Empty::Boot,
        }
    }

    fn message(&self) -> String {
        match self {
            Empty::Boot => "Boot a device to see its screen".into(),
            Empty::Booting => "Waiting for the device to finish booting…".into(),
            Empty::Stock { port } => format!(
                "Running in the stock emulator (port {port}). simee shows the screens of devices it runs itself; its console and adb tools still work."
            ),
        }
    }
}

fn placeholder(s: &State, t: Theme, clock: Option<f32>) -> El {
    let selected = s.selected.as_deref();
    let booting = selected.is_some_and(|u| s.jobs.booting(u));
    let device = s.scan.android.as_ref().filter(|d| Some(d.info.udid.as_str()) == selected);
    let empty = Empty::of(booting, device.and_then(|d| d.running.as_ref()));
    let motion = if booting { sim_body::mark::Motion::Boot } else { sim_body::mark::Motion::Idle };
    let mut body = col()
        .key("placeholder")
        .w_full()
        .grow(1.0)
        .center()
        .gap(18.0)
        .child(crate::mark::mark(motion, clock.filter(|_| booting), 96.0).key("placeholder-mark"))
        .child(text(empty.message()).key("placeholder-text").font(type_::BODY).color(t.text_secondary).wrap().max_w(460.0));
    let blocker = device.and_then(|d| d.boot_blocker());
    if let (Empty::Stock { .. }, Some(why)) = (&empty, &blocker) {
        // Stopping the stock emulator would leave the device down: say why simee can't take over.
        body = body.child(
            text(format!("Restart with simee is unavailable here: {why}."))
                .key("restart-unavailable")
                .font(type_::LABEL)
                .color(t.text_secondary)
                .wrap()
                .max_w(460.0),
        );
    } else if let (Empty::Stock { .. }, Some(udid)) = (&empty, selected) {
        let tool = crate::tools::restart_with_simee(udid, &device.map_or_else(String::new, |d| d.info.name.clone()));
        body = body.child(
            row()
                .key("restart-with-simee")
                .role("button")
                .label("Restart with simee")
                .help("Stops the stock emulator and boots this device with simee, asking first")
                .h(28.0)
                .px(12.0)
                .center_y()
                .radius(radius::SM)
                .fill(t.control_off)
                .hover(t.hover)
                .child(text("Restart with simee").font(type_::LABEL).color(t.text))
                .on_press(move |s: &mut State| crate::palette::confirm(s, &tool)),
        );
    }
    body
}

/// An Android device's log (the console's critical lines, then logcat), the last `last` lines or
/// all of them, keyed `<prefix>-<line>`; with none, why. The Tools pane's tail: the Logs pane is
/// [`crate::logs::pane`].
pub fn android_log(lines: &[String], prefix: &str, last: Option<usize>, t: Theme) -> El {
    let mut log = col().key(prefix.to_owned()).w_full().gap(1.0);
    let from = last.map_or(0, |n| lines.len().saturating_sub(n));
    for (i, line) in lines.iter().enumerate().skip(from) {
        log = log.child(text(line.clone()).key(format!("{prefix}-{i}")).font(crate::logs::FONT).color(t.text).truncate());
    }
    if lines.is_empty() {
        log = log.child(text(EMPTY_LOG).key(format!("{prefix}-empty")).font(type_::BODY).color(t.text_secondary).wrap());
    }
    log
}

/// Keys on the focused screen (or the 3D slot over it): the keystroke or shortcut goes to the
/// device; what maps to nothing is left to the window.
pub(crate) fn device_key(s: &mut State, k: &KeyEvent, tx: &mut Tx) -> bool {
    // The panes' own keys (⌘⌥ and an arrow) before the device's arrows.
    if crate::split_view::on_key(s, k, tx) {
        return true;
    }
    // On Windows the keys the window binds that `keys::map` would also type: Alt and a digit
    // (the sidebar's panes), Ctrl and Tab (the tabs), F11 (#2015). AltGr is Ctrl+Alt: not these.
    if windows_window_key(k) && (crate::panes::on_key(s, k, tx) || crate::sidebar::on_key(s, k, tx)) {
        return true;
    }
    // A Vision Pro in Look around walks and turns with the keys (`vision_nav`).
    if crate::vision_nav::key(s, k) {
        tx.request_poll();
        return true;
    }
    // ⌘V on an Android device types the host's clipboard into its focused field (#1959).
    if s.screen.is_some() && crate::keys::is_paste(k) {
        tx.read_clipboard(|s: &mut State, content: &rune::ClipboardContent, tx: &mut Tx| {
            crate::android_paste(s, content.text());
            tx.request_poll();
        });
        return true;
    }
    let action = if s.screen.is_some() { crate::keys::map_android(k) } else { crate::keys::map(k) };
    let handled = action != crate::keys::KeyAction::Ignore;
    if handled {
        s.inputs.push(Input::Key(action));
    }
    handled
}

/// Whether `k` is one of Windows' own window shortcuts that the device would otherwise be sent:
/// Alt alone with a digit, Ctrl (with or without Shift) with Tab, F1 or F11. False off Windows, so
/// macOS's Option+letter and every other host's keys still reach the device.
pub(crate) fn windows_window_key(k: &KeyEvent) -> bool {
    use rune::Key;
    if crate::shortcut_label::host() != crate::host_terms::Host::Windows {
        return false;
    }
    let m = k.mods;
    match &k.key {
        Key::Text(t) => m.alt && !m.ctrl && !m.cmd && !m.logo && !m.shift && t.len() == 1 && t.chars().all(|c| c.is_ascii_digit()),
        Key::Tab => (m.ctrl || m.cmd) && !m.alt && !m.logo,
        Key::Function(1 | 11) => !m.alt && !m.ctrl && !m.cmd && !m.logo,
        _ => false,
    }
}

/// The stage's padding round the screen, points: the band a drag from the bezel starts in.
fn stage_inset(s: &State) -> f32 {
    if s.selected_info().and_then(crate::controls::bezel).is_some() { crate::bezel::BAND } else { 0.0 }
}

/// What the 3D slot is told of the layout, `[inset, aspect, bleed x, bleed y]` (`scene::slot`):
/// from it the compositor, and the pointer's rays, find where the flat screen lies in the slot.
pub fn slot_data(s: &State) -> [f32; 4] {
    let ((w, h), _) = s.screen_view();
    let [across, up] = crate::scene::bleed(s);
    [stage_inset(s), w as f32 / h.max(1) as f32, across, up]
}

/// The live screen. Pointer positions are local to the element, which has exactly the device's
/// aspect ratio, so they map to device pixels by scaling alone.
pub fn screen(s: &State) -> El {
    // The size and the turn from one snapshot, so this redraw can't box one screen and turn
    // another (#957).
    let ((w, h), turn) = s.screen_view();
    let ratio = w as f32 / h.max(1) as f32;
    // Under the 3D view the flat screen is only the scene's texture: square, so its corners hold
    // no stage color for the body's rounded screen to show.
    let scene = crate::scene::active(s).is_some();
    let car = s.car_view();
    let corners = if scene || car.is_some() { 0.0 } else { screen_radius(s.shape, 10_000.0) };
    let device = el().key("device-screen").aspect_fit(ratio).radius(corners);
    if let Some(sc) = &s.screen {
        sc.mark_shown();
    }
    let device = match (&s.live, &s.screen) {
        // The Android Auto head unit in the phone's place (#1960).
        _ if car.is_some() => device.pixels_fit(&car.expect("checked").0, SurfaceFit::Fill),
        // A live iOS device's frames lie as its panel is stored: turned upright as it draws, by its
        // orientation (#800) after an iPhone Duo's inner screen's stored quarter turn (#880).
        (Some(_), _) => live_surface(device, &s.native, turn, ratio, corners, "device-pixels"),
        (None, Some(sc)) => android_screen(device, sc, turn, ratio, corners),
        (None, None) if turn != Rotation::Deg0 => turned(device, &s.pixels, turn, ratio, corners),
        (None, None) => device.pixels(&s.pixels),
    };
    let device = device
        .focusable(true)
        .on_drag(|s: &mut State, d: &mut Drag, tx: &mut Tx| {
            // The ruler and the magnifier take the drag instead of the device (#190).
            if crate::overlays::on_drag(s, d) {
                return;
            }
            // Option-drag: two fingers, a pinch or with Shift a pan (#1176).
            if crate::two_fingers::on_drag(s, d, tx.mods()) {
                return;
            }
            let (w, h) = s.screen_size();
            let to_device = |x: f32, y: f32| (x / d.w.max(1.0) * w as f32, y / d.h.max(1.0) * h as f32);
            let (x, y) = to_device(d.x, d.y);
            s.inputs.push(match d.phase {
                Phase::Down => Input::Down(x, y),
                Phase::Move => Input::Move(x, y),
                Phase::Up if d.cancelled() => Input::Up(x, y),
                Phase::Up => Input::Up(x, y),
            });
        })
        // With the stylus on (Android tablets), the pointer over the screen is the pen hovering.
        .on_layout(|s: &mut State, r: [f32; 4]| {
            s.screen_points = (r[2], r[3]);
            s.bezel.screen = r;
        })
        .on_pointer_move_local(|s: &mut State, p: PointerEvent, tx: &mut Tx| {
            crate::overlays::on_pointer(s, &p);
            // Option held: the two touch points follow the pointer (#1176).
            if !p.pressing && crate::two_fingers::on_pointer(s, &p, tx.mods()) {
                tx.request_poll();
            }
            // In ruler or magnifier mode the pen doesn't hover over the device (#190).
            if crate::overlays::takes_pointer(s) {
                return;
            }
            // A headset's head turns with ⌘ held and the mouse moving (`vision_nav`).
            if !p.pressing {
                let (w, h) = s.screen_size();
                let at = (p.x / p.w.max(1.0) * w as f32, p.y / p.h.max(1.0) * h as f32);
                if crate::vision_nav::command_move(s, at, tx.mods().cmd) {
                    tx.request_poll();
                    return;
                }
            }
            // A Vision Pro's gaze follows the pointer (`vision_nav`).
            if (s.stylus.on || crate::vision_nav::wants_hover(s)) && !p.pressing {
                let (w, h) = s.screen_size();
                s.inputs.push(Input::Hover(p.x / p.w.max(1.0) * w as f32, p.y / p.h.max(1.0) * h as f32));
            }
        })
        .on_hover_change(|s: &mut State, inside: bool, _: &mut Tx| {
            if inside {
                crate::vision_nav::entered(s);
            } else {
                crate::overlays::on_leave(s);
                crate::two_fingers::on_leave(s);
                crate::vision_nav::left(s);
            }
            if s.stylus.on && !inside && !crate::overlays::takes_pointer(s) {
                s.inputs.push(Input::Leave);
            }
        })
        .on_key(device_key)
        .on_key_up(|s: &mut State, k: &KeyEvent, _: &mut Tx| crate::vision_nav::key_up(s, k))
        .on_wheel(|s: &mut State, e: rune::WheelEvent, tx: &mut Tx| {
            // A headset in Navigate moves along its view; a phone or a tablet scrolls (#1243).
            let on = crate::vision_nav::wheel(s, e.dy) || crate::wheel_scroll::on_wheel(s, &e, std::time::Instant::now());
            if on {
                tx.request_poll();
            }
            on
        });
    // An Android XR headset's mode and key help (`vision_nav`).
    let device = crate::vision_nav::layer(device, s);
    // The dev overlays (#190): inert layers over the screen, nothing when they're off.
    let device = crate::overlays::layer(device, s);
    // Option held over a phone or a tablet: the two touch points (#1176).
    let device = crate::two_fingers::layer(device, s);
    // An image or a movie dropped on the screen links the selected target (`camera_tool`).
    let device = crate::camera_tool::on_device(device, &s.debug.camera, s.dark);
    let stage = col().w_full().grow(1.0).min_h(0.0).center();
    let bezel = s.selected_info().and_then(crate::controls::bezel).is_some();
    let inset = stage_inset(s);
    // A drag from just outside the screen comes in from its edge (`crate::bezel`).
    let stage = match bezel {
        true => stage.key("device-bezel").on_layout(|s: &mut State, r: [f32; 4]| s.bezel.stage = r).on_drag(
            |s: &mut State, d: &mut Drag, _: &mut Tx| {
                // In ruler or magnifier mode a press in the band measures nothing and swipes
                // nothing in from the edge (#190).
                if !crate::overlays::takes_pointer(s) {
                    crate::bezel::on_drag(s, d);
                }
            },
        ),
        false => stage,
    };
    if !scene {
        return stage.padding(inset).child(head_unit_frame(s, device, ratio, corners));
    }
    // Under the 3D view the margin is the band or the body's bleed past the screen, whichever is
    // wider (`scene::screen_rect`): face on at 1:1 the whole body fits, at any window size. The
    // bleed is a share of the screen, so it is laid out as spacers that take that share of the
    // stage (`scene::margin`), the band their least. A portrait phone's bezel is inside the band
    // in a fitted window, so its screen keeps the flat view's size; a landscape phone, a tablet
    // or a foldable shows its screen a little smaller while 3D is on, never resampled.
    let bleed = crate::scene::bleed(s);
    let reach = crate::scene::reach(s);
    let [ml, mr, my] = crate::scene::shares(reach);
    let across = |key, share| el().key(key).w_frac(share).min_w(inset);
    let down = |key| el().key(key).h_frac(my).min_h(inset);
    let room = row().key("device-room").w_full().grow(1.0).min_h(0.0).center();
    let stage = stage
        .child(down("margin-top"))
        .child(match crate::scene::paired(s) {
            // A pair's right margin is a share of what the left leaves, so a left held to the
            // padding doesn't leave it wider than the head unit needs (`scene::margins`).
            true => {
                let inner = row().key("device-pair").h_full().grow(1.0).min_w(0.0);
                // The screen is centered in what the margin leaves, as it is with no head unit.
                let device = row().key("device-box").h_full().grow(1.0).min_w(0.0).center().child(device);
                let right = across("margin-right", crate::scene::inner_right(reach[1]));
                room.child(across("margin-left", ml)).child(inner.child(device).child(right_margin(s, right)))
            }
            false => room.child(across("margin-left", ml)).child(device).child(across("margin-right", mr)),
        })
        .child(down("margin-bottom"));
    // The slot takes the pointer, so it takes focus too (a click on the 3D view must not
    // blur the screen) and the screen's keys.
    stage.child(crate::scene::slot(inset, ratio, bleed, &s.scene.view3d.view).focusable(true).on_key(device_key))
}

/// A car head unit's flat screen set in the same even bezel of black glass its 3D body has
/// (`Body::head_unit_bezel`): the frame takes the screen's box grown by the bezel on every side,
/// and the screen keeps its own aspect inside it, so pointer positions are still the screen's.
/// Any other device's screen is returned as it is.
fn head_unit_frame(s: &State, device: El, ratio: f32, corners: f32) -> El {
    let Some([bx, by]) = crate::scene::body_for(s).and_then(|b| b.head_unit_bezel()) else { return device };
    let (fx, fy) = (1.0 + 2.0 * bx, 1.0 + 2.0 * by);
    // Concentric outlines: the frame's corner is the screen's and the bezel's.
    el().key("device-frame")
        .aspect_fit(ratio * fx / fy)
        .radius(corners + HEAD_UNIT_BEZEL_RADIUS)
        .fill(HEAD_UNIT_GLASS)
        .center()
        .child(el().key("device-frame-inner").w_frac(1.0 / fx).h_frac(1.0 / fy).center().child(device))
}

/// The head unit's glass, as 3D finishes it (gloss black), and the bezel's share of the
/// frame's corner radius, points.
const HEAD_UNIT_GLASS: Color = Color::BLACK;
const HEAD_UNIT_BEZEL_RADIUS: f32 = 6.0;

/// The stage's right margin, which in a pair holds the second device's flat screen (#506): the
/// scene samples it for the head unit's screen ([`crate::scene::companion_rect`] is where it
/// lies), and the scene's slot hides it like the first.
fn right_margin(s: &State, margin: El) -> El {
    match (s.selected.as_deref().and_then(|d| crate::scene::companion_for(s, d)), crate::scene::active(s)) {
        (Some(c), Some(_)) => {
            let ratio = c.size.0 as f32 / c.size.1.max(1) as f32;
            margin.h_full().center().child(el().key("companion-screen").aspect_fit(ratio).pixels_fit(&c.pixels, SurfaceFit::Fill))
        }
        _ => margin,
    }
}

/// `pixels` as a turned device's panel lies, drawn turned clockwise by `turn` to fill `device`,
/// whose box has the upright screen's shape (`ratio`, width over height): Rune turns it as it
/// draws (on the GPU), so no frame is turned on the CPU. The picture is sized as fractions of
/// the box (sideways, its width is the box's height and its height the box's width), centered,
/// so it fills the box from the first frame and follows it as the window resizes. It takes no
/// input: `device` keeps its upright box, so pointer positions in it are the upright screen's.
pub fn turned(device: El, pixels: &rune::Pixels, turn: Rotation, ratio: f32, corners: f32) -> El {
    turned_as(device, pixels, turn, ratio, corners, "device-pixels", rune::ImageFilter::Linear)
}

/// [`turned`], with the picture's `key` and how it samples the pixels (`filter`): the
/// magnifier's loupe draws the screen again, point-sampled, under its own key.
pub fn turned_as(device: El, pixels: &rune::Pixels, turn: Rotation, ratio: f32, corners: f32, key: &str, filter: rune::ImageFilter) -> El {
    turned_with(device, turn, ratio, corners, key, filter, |e| e.pixels_fit(pixels, SurfaceFit::Fill))
}

/// A live iOS device's framebuffer, presented zero-copy (`crate::surface`), in `device`'s box:
/// turned `turn` (the window's whole turn: an iPhone Duo's stored one, then the device's
/// orientation counted once, [`crate::live_turn_of`]), as an iPhone rotated from anywhere shows (#800). The
/// turned picture is keyed `key`. A native surface turns with `El::rotate`, as Rune documents
/// (anomalyco/rune#2829), so the framebuffer needs no turning of its own.
pub fn live_surface(device: El, native: &rune::NativeSurface, turn: Rotation, ratio: f32, corners: f32, key: &str) -> El {
    match turn {
        Rotation::Deg0 => device.native_surface(native, SurfaceFit::Fill),
        _ => turned_with(device, turn, ratio, corners, key, rune::ImageFilter::Linear, |e| e.native_surface(native, SurfaceFit::Fill)),
    }
}

/// A live Android screen in `device`'s box, turned `turn` as the panel lies: its pixels, and when
/// the newest frame came as the emulator's IOSurface ([`crate::android::Screen::on_surface`]) that
/// surface over them, zero-copy. The surface frame carries its own turn (pushed oriented,
/// `android::orient`), so Rune turns it while sampling and its element stays the upright
/// box: no turned layer, and hit-testing is the box's. The pixels stay under the surface even then: their source is what
/// wakes the window showing this screen when a surface lands (the surface's waker notifies it), in
/// whichever window the screen moved to.
pub fn android_screen(device: El, sc: &crate::android::Screen, turn: Rotation, ratio: f32, corners: f32) -> El {
    let under = match turn {
        Rotation::Deg0 => device.pixels_fit(&sc.pixels, SurfaceFit::Fill),
        _ => turned(device, &sc.pixels, turn, ratio, corners),
    };
    if !sc.on_surface() {
        return under;
    }
    let over = el().key(ANDROID_SURFACE).pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).radius(corners);
    under.child(over.native_surface(&sc.native, SurfaceFit::Fill))
}

/// The key of the element an Android screen's surface frame draws in ([`android_screen`]).
pub const ANDROID_SURFACE: &str = "android-surface";

/// [`turned_as`] with the picture's source set by `source` (pixels, or a live native surface).
pub fn turned_with(
    device: El,
    turn: Rotation,
    ratio: f32,
    corners: f32,
    key: &str,
    filter: rune::ImageFilter,
    source: impl FnOnce(El) -> El,
) -> El {
    let (w, h) = if turn.is_sideways() { (1.0 / ratio.max(f32::EPSILON), ratio) } else { (1.0, 1.0) };
    let picture = source(el().key(key.to_owned()).image_filter(filter).w_frac(w).h_frac(h).radius(corners))
        .rotate((turn.degrees() as f32).to_radians())
        // The device turned: the picture shows the new way at once, as stock's window does,
        // and follows the box as the window resizes rather than springing after it.
        .instant_changes()
        .enter_in_instant();
    device.center().child(picture)
}

/// Corner radius, in points, for a screen of `width` points with this outline: a round watch is
/// a circle; phones and watches with corners get the device-like curve.
pub fn screen_radius(shape: Shape, width: f32) -> f32 {
    match shape {
        Shape::Round => width / 2.0,
        Shape::Rounded => 36.0_f32.min(width / 8.0),
        Shape::Rectangle => 4.0,
    }
}

/// What the Android log says when there's none: logcat (info and up) streams in from the running
/// device, and emu keeps the kernel console quiet.
pub const EMPTY_LOG: &str = "No log yet. Logcat (info and up) streams here from the running device. \
                         The kernel console only has critical messages: for the full kernel log, \
                         start emu with -show-kernel or EMU_CONSOLE=full.";

/// Log lines Android's Tools pane keeps under its tools: the whole log is the Logs pane.
pub const LOG_TAIL: usize = 4;

/// The Tools pane on Android (`android-tools-pane`, #562, #279): `head`, the device's summary, the
/// last lines of its guest log (whose whole is the Logs pane), and the tools simee has for it
/// ([`crate::tools::pane`]: sections from the API's method table, each selecting its pane or
/// running where it can).
pub fn android_tools(s: &State, head: El, t: Theme) -> El {
    let logs = crate::sidebar::PaneId::Logs;
    let log_bar = row().w_full().gap(8.0).center_y().child(text("LOG").font(type_::SECTION).color(t.text_secondary).grow(1.0)).child(
        toggle_button("log-open", logs.icon(), &logs.help(), false, None, t).on_press(move |s: &mut State, tx: &mut Tx| {
            crate::panes::sliding(s, tx, |s| crate::sidebar::select(s, logs, crate::panes::Cause::Button))
        }),
    );
    col()
        .key("android-tools-pane")
        .w_full()
        .gap(10.0)
        .child(head)
        .child(crate::debug::facts(s, "android", t))
        .child(col().w_full().gap(6.0).child(log_bar).child(android_log(&s.debug.log_view.logs, "log", Some(LOG_TAIL), t)))
        .child(crate::tools::pane(s, t))
}

// ----- scenes -----------------------------------------------------------------------------------

/// The headless `toolbar-crowded` scene (#588, #591): a running Android phone with the 3D view on,
/// so the toolbar has the device's buttons, pop out, the 3D toggle, face on and flip. At the
/// minimum window width (`--size 1000x560`) the ones that don't fit are in the overflow menu.
pub fn crowded_toolbar_scene(s: &mut State) {
    crate::bodies::android_scene(s);
    s.scene.view3d.supported = true;
    s.scene.view3d.on = true;
}

/// The headless `toolbar-empty` scene: no device selected; the panes' toggles are there.
pub fn empty_toolbar_scene(s: &mut State) {
    crate::demo(s);
    s.selected = None;
}

/// #2026: every scene's accessibility tree, audited (its own file; a module here so main.rs stays as is).
#[cfg(test)]
#[path = "a11y_audit.rs"]
mod a11y_audit;

/// Test support (#1541): what a full-window sheet looks like in pixels, painted from the frame's
/// instances by Rune's CPU painter. The instance order alone (`panes`'
/// `a_modal_scrim_dims_the_toggles`) doesn't say what reaches the screen; this does.
#[cfg(test)]
pub(crate) mod sheet_pixels {
    use rune::Runtime;
    use rune::render::cpu_boot::{Scene, Target, paint};
    use rune::render::{KIND_LAYER, KIND_LAYER_END};

    /// Paints `rt`'s instances in `range` over the window's clear color into a `size` target. The
    /// rest are blanked, not dropped: a layer's records (its opening and closing) stay paired.
    fn painted<S>(rt: &Runtime<S>, range: std::ops::Range<usize>, size: (u32, u32)) -> Vec<u8> {
        let mut instances = rt.instances.clone();
        for (k, i) in instances.iter_mut().enumerate() {
            if !range.contains(&k) && i.params[1] != KIND_LAYER && i.params[1] != KIND_LAYER_END {
                (i.rect, i.fill, i.border) = ([0.0; 4], [0.0; 4], [0.0; 4]);
            }
        }
        let mut px = vec![0u8; size.0 as usize * size.1 as usize * 4];
        let scene = Scene::new(&instances, &rt.text.atlas, &rt.images, size, rt.clear_color());
        paint(&scene, &mut Target::new(&mut px, size.0, size.1), 1).unwrap_or_else(|why| panic!("the CPU painter can't: {why:?}"));
        px
    }

    fn rect<S>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.rect).unwrap_or_else(|| panic!("{key} is on screen"))
    }

    /// Checks the sheet `card` on its scrim in `rt` (a `window` points wide and tall, `scale`
    /// device pixels a point): every pixel of each of `panes` outside the card and its shadow is
    /// what was beneath the scrim, dimmed; every pixel inside the card is the sheet's own, whatever
    /// was beneath. Returns how many of the card's pixels lie over each pane.
    pub(crate) fn check<S>(rt: &Runtime<S>, what: &str, card: &str, panes: &[&str], window: (f32, f32), scale: f32) -> Vec<usize> {
        let size = ((window.0 * scale) as u32, (window.1 * scale) as u32);
        let full = |r: [f32; 4]| r[0] <= 0.5 && r[1] <= 0.5 && r[2] >= size.0 as f32 - 1.0 && r[3] >= size.1 as f32 - 1.0;
        let scrim = rt
            .instances
            .iter()
            .rposition(|i| full(i.rect) && i.fill[3] > 0.0 && i.fill[3] < 1.0)
            .unwrap_or_else(|| panic!("{what}: a translucent scrim over the whole window"));
        // A black scrim: what is beneath shows through by what the scrim doesn't cover.
        let through = 1.0 - rt.instances[scrim].fill[3];
        let n = rt.instances.len();
        let (shown, beneath, sheet) = (painted(rt, 0..n, size), painted(rt, 0..scrim, size), painted(rt, scrim..n, size));
        let to_px = |r: [f32; 4]| r.map(|v| v * scale);
        let [cx, cy, cw, ch] = to_px(rect(rt, card));
        let areas: Vec<[f32; 4]> = panes.iter().map(|p| to_px(rect(rt, p))).collect();
        // The card's border and rounded corners blend with what is beneath; its shadow
        // (24-point blur, 8 down) darkens the pane next to it.
        let (inset, shadow) = (12.0 * scale, 40.0 * scale);
        let inside = |x: f32, y: f32| x >= cx + inset && x < cx + cw - inset && y >= cy + inset && y < cy + ch - inset;
        let near = |x: f32, y: f32| x >= cx - shadow && x < cx + cw + shadow && y >= cy - shadow && y < cy + ch + shadow;
        let (mut dimmed, mut covered, mut over) = (vec![0; panes.len()], 0, vec![0; panes.len()]);
        let step = 3;
        for y in (0..size.1).step_by(step) {
            for x in (0..size.0).step_by(step) {
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                let i = (y as usize * size.0 as usize + x as usize) * 4;
                let pane = areas.iter().position(|&[px, py, pw, ph]| fx >= px && fx < px + pw && fy >= py && fy < py + ph);
                if inside(fx, fy) {
                    // The card is opaque: nothing drawn before its scrim (the pane included) shows.
                    let (got, own) = (&shown[i..i + 3], &sheet[i..i + 3]);
                    assert!(
                        got.iter().zip(own).all(|(a, b)| a.abs_diff(*b) <= 1),
                        "{what}: at ({x}, {y}) the window shows {got:?} where its sheet {card} draws {own:?}"
                    );
                    covered += 1;
                    if let Some(p) = pane {
                        over[p] += 1;
                    }
                } else if let Some(p) = pane.filter(|_| !near(fx, fy)) {
                    let (got, under) = (&shown[i..i + 3], &beneath[i..i + 3]);
                    let want = under.iter().map(|&c| (f32::from(c) * through).round() as u8);
                    assert!(
                        got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 2),
                        "{what}: at ({x}, {y}) {} shows {got:?} under the scrim, not {under:?} dimmed",
                        panes[p]
                    );
                    dimmed[p] += 1;
                }
            }
        }
        assert!(covered > 0, "{what}: {card} has an inside");
        for (pane, n) in panes.iter().zip(&dimmed) {
            assert!(*n > 0, "{what}: some of {pane} is outside {card}");
        }
        over
    }
}

/// The toolbar crowded and empty.
pub static SCENES: &[crate::Scene] = &[("toolbar-crowded", crowded_toolbar_scene), ("toolbar-empty", empty_toolbar_scene)];

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Key, KeyEvent, Runtime};

    /// #1541: every full-window sheet covers the inspector where they overlap and dims it, and
    /// the device list, elsewhere: the sheet is drawn after the panes, and its scrim over them.
    #[test]
    fn sheets_cover_and_dim_the_panes() {
        type Scene = fn(&mut State);
        let window = (1240.0, 870.0);
        // (scene, the sheet's card, whether the app's poll runs, whether the card reaches over the inspector)
        let scenes: [(&str, Scene, &str, bool, bool); 7] = [
            ("new-device", crate::new_device::scene, "new-device-sheet", true, true),
            ("tool-confirm", crate::palette::confirm_scene, "tool-confirm-sheet", true, false),
            ("palette", crate::palette::scene, "palette", true, true),
            ("confirm-delete", crate::device_menu::confirm_scene, "confirm-sheet", true, false),
            ("settings-light", crate::settings_window::light_scene, "settings-frame", true, true),
            ("settings-confirm", crate::settings_window::confirm_scene, "settings-frame", true, true),
            ("admission", crate::admission::scene, "admission-sheet", false, true),
        ];
        for (what, scene, card, polled, reaches) in scenes {
            let mut s = crate::init();
            scene(&mut s);
            let mut rt = Runtime::new(s, crate::admission::view, window, Env::new(true, 1.0));
            if polled {
                rt.poll = Some(crate::poll);
            }
            settle(&mut rt);
            let over = sheet_pixels::check(&rt, what, card, &["pane-host", "sidebar"], window, 1.0);
            assert!(over[0] > 0 || !reaches, "{what}: {card} reaches over the inspector, which it is drawn over");
        }
    }

    /// The window with the demo's device on the stage and its screen focused, `layout` as given.
    fn focused_screen(layout: crate::layouts::Layout) -> Runtime<State> {
        let mut s = crate::init();
        s.layout = layout;
        crate::demo(&mut s);
        let mut rt = Runtime::new(s, crate::admission::view, (1240.0, 870.0), Env::new(true, 2.0));
        // No poll: it would drain `inputs`, which these tests read.
        rt.on_key = Some(crate::on_key);
        settle(&mut rt);
        rt.update(|_, tx| tx.focus("device-screen", false));
        settle(&mut rt);
        rt
    }

    fn press_key(rt: &mut Runtime<State>, key: Key, mods: rune::Mods) {
        rt.state.inputs.clear();
        rt.key(KeyEvent { key, mods });
        settle(rt);
    }

    /// #2015: on Windows, with the device screen focused, Alt+2 picks the sidebar's second pane
    /// and Ctrl+Tab, Ctrl+Shift+Tab step the tabs, and the device is sent nothing.
    #[test]
    fn on_windows_alt_digit_and_ctrl_tab_reach_the_window_not_the_device() {
        use rune::Mods;
        let _windows = crate::shortcut_label::as_host(crate::host_terms::Host::Windows);
        let mut rt = focused_screen(crate::layouts::Layout::Tabs);
        let second = crate::sidebar::PaneId::ALL.into_iter().find(|p| p.digit() == Some('2')).unwrap();
        assert_ne!(crate::sidebar::selected(&rt.state), second);
        press_key(&mut rt, Key::Text("2".into()), Mods { alt: true, ..Mods::default() });
        assert_eq!(crate::sidebar::selected(&rt.state), second, "Alt+2 switches the pane");
        assert!(rt.state.inputs.is_empty(), "nothing typed on the device: {:?}", rt.state.inputs);

        let ids: Vec<String> = crate::tabs::tabs(&rt.state).into_iter().map(|t| t.id).collect();
        assert!(ids.len() > 1, "the demo has tabs");
        crate::tabs::open(&mut rt.state, &ids[0]);
        press_key(&mut rt, Key::Tab, Mods { cmd: true, ..Mods::default() });
        assert_eq!(rt.state.prefs.current.open_tab.as_deref(), Some(ids[1].as_str()), "Ctrl+Tab steps on");
        assert!(rt.state.inputs.is_empty(), "no Tab sent: {:?}", rt.state.inputs);
        press_key(&mut rt, Key::Tab, Mods { cmd: true, shift: true, ..Mods::default() });
        assert_eq!(rt.state.prefs.current.open_tab.as_deref(), Some(ids[0].as_str()), "Ctrl+Shift+Tab steps back");
        assert!(rt.state.inputs.is_empty(), "no Tab sent: {:?}", rt.state.inputs);
    }

    /// AltGr is Ctrl+Alt on Windows: its text is the device's.
    #[test]
    fn on_windows_altgr_text_still_types_on_the_device() {
        use rune::Mods;
        let _windows = crate::shortcut_label::as_host(crate::host_terms::Host::Windows);
        let mut rt = focused_screen(crate::layouts::Layout::Rail);
        press_key(&mut rt, Key::Text("@".into()), Mods { cmd: true, ctrl: true, alt: true, ..Mods::default() });
        assert!(!rt.state.inputs.is_empty(), "AltGr+Q's @ reaches the device");
    }

    /// macOS: Option+E's text is the device's, and Option and a digit is not a pane shortcut.
    #[test]
    fn on_macos_option_text_still_types_on_the_device() {
        use rune::Mods;
        let _mac = crate::shortcut_label::as_host(crate::host_terms::Host::Macos);
        let mut rt = focused_screen(crate::layouts::Layout::Rail);
        press_key(&mut rt, Key::Text("e".into()), Mods { alt: true, ..Mods::default() });
        assert!(!rt.state.inputs.is_empty(), "⌥e reaches the device");
    }

    fn runtime(scene: fn(&mut State), size: (f32, f32)) -> Runtime<State> {
        let mut s = crate::init();
        scene(&mut s);
        let mut rt = Runtime::new(s, view, size, Env::new(true, 2.0));
        rt.poll = Some(crate::poll);
        rt.on_key = Some(crate::on_key);
        settle(&mut rt);
        rt
    }

    /// A second of frames: at the minimum width the sidebar's default (#662) is squeezed after
    /// the first frame, and the stage takes that long to come to rest.
    fn settle(rt: &mut Runtime<State>) {
        for _ in 0..60 {
            rt.frame(1.0 / 60.0);
        }
    }

    /// A live iOS device's screen as the window draws it, from what its capture thread shares.
    struct Turning {
        shared: std::sync::Arc<crate::device::Shared>,
        native: rune::NativeSurface,
    }

    fn turning_view(t: &Turning, _: &mut rune::Cx<Turning>) -> El {
        let (w, h) = t.shared.size().unwrap_or((1, 1));
        let ratio = w as f32 / h.max(1) as f32;
        let device = el().key("device-screen").aspect_fit(ratio);
        let device = live_surface(device, &t.native, t.shared.rotation(), ratio, 0.0, "device-surface");
        col().w_full().h_full().center().child(device)
    }

    /// #800: an iPhone turned from outside the window (the CLI, the API, MCP) turns the window's
    /// screen: the capture thread reads the device's orientation into what it shares, the screen's
    /// box takes the turned shape and the framebuffer, still the panel's, is drawn turned into it.
    #[test]
    fn a_live_iphone_turned_from_outside_is_drawn_turned() {
        use sim_core::hid::Orientation;

        let shared = std::sync::Arc::new(crate::device::Shared::default());
        shared.set_panel_size((1206, 2622));
        let native = rune::NativeSurface::new();
        let frame = rune::native_surface::ByteFrame {
            width: 2,
            height: 4,
            format: rune::native_surface::Format::Bgra,
            color: Default::default(),
            planes: [vec![7; 32], Vec::new()],
        };
        native.push_bytes(frame, 1).expect("a frame");
        let mut rt = Runtime::new(Turning { shared: shared.clone(), native }, turning_view, (1200.0, 1200.0), Env::new(true, 2.0));
        rt.frame(0.0);
        let ([.., w, h], _) = rt.presented("device-screen").expect("the screen");
        assert!(h > w * 2.0, "portrait: {w}x{h}");
        assert!(rt.find("device-surface").is_none(), "upright, the box shows the surface itself");
        // The capture thread's read of a rotation made elsewhere.
        assert!(rt.update_if(|t, _| t.shared.follow(Some(Orientation::LandscapeRight.rotation()), false)));
        // The box springs to its new shape.
        for _ in 0..60 {
            rt.frame(1.0 / 60.0);
        }
        let ([x, y, w, h], _) = rt.presented("device-screen").expect("the screen");
        assert!(w > h * 2.0, "landscape: {w}x{h}");
        let ([sx, sy, sw, sh], _) = rt.presented("device-surface").expect("the turned framebuffer");
        // Its upright bounding box is the screen's own.
        assert!((sx - x).abs() < 1.0 && (sy - y).abs() < 1.0 && (sw - w).abs() < 1.0 && (sh - h).abs() < 1.0, "{:?}", [sx, sy, sw, sh]);
    }

    fn info(rt: &Runtime<State>, key: &str) -> Option<rune::ElementInfo> {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
    }

    /// #725: at the window's minimum (420 pt) both panes are collapsed and the note saying why
    /// wraps onto as many lines as it needs, whole and inside the window.
    /// #2615: an AVD this host can't boot is named so in its row, and the others' rows aren't.
    #[test]
    fn an_unbootable_avd_row_says_so() {
        let mut rt = runtime(crate::demo, (1240.0, 870.0));
        settle(&mut rt);
        let udid = rt.state.devices.iter().find(|d| d.platform == sim_core::platform::Platform::Android).expect("an AVD").udid.clone();
        let other = rt.state.devices.iter().find(|d| d.udid != udid).expect("another").udid.clone();
        rt.update(|s, _| {
            s.scan.blockers.insert(udid.clone(), "x86_64 images run in simee only on an x86_64 Linux host".into());
        });
        settle(&mut rt);
        let row = info(&rt, &row_key("device-row", &udid)).expect("the row");
        assert!(row.label.as_deref().is_some_and(|l| l.ends_with("can't boot on this host")), "{:?}", row.label);
        let row = info(&rt, &row_key("device-row", &other)).expect("another row");
        assert!(row.label.as_deref().is_some_and(|l| !l.contains("can't boot")), "{:?}", row.label);
    }

    #[test]
    fn the_narrow_note_wraps_at_the_minimum_width() {
        let mut rt = runtime(crate::demo, (1240.0, 870.0));
        rt.set_viewport((420.0, 700.0), 2.0);
        settle(&mut rt);
        let note = info(&rt, "narrow-note").expect("the note");
        assert_eq!(note.text.as_deref(), crate::panes::narrow_note(&rt.state));
        assert!(!note.text_cut, "whole: {:?}", note.rect);
        assert!(note.rect[0] >= 0.0 && note.rect[0] + note.rect[2] <= 420.5, "inside the window: {:?}", note.rect);
    }

    /// #251: a window run from a `--window-script` says so on its stage; a normal one doesn't.
    #[test]
    fn a_scripted_window_is_labeled() {
        let mut rt = runtime(crate::demo, (1240.0, 870.0));
        settle(&mut rt);
        assert!(info(&rt, "scripted-note").is_none(), "an ordinary window has no note");
        rt.update(|s, _| s.scripted = true);
        settle(&mut rt);
        let note = info(&rt, "scripted-note").expect("the note");
        assert_eq!(note.text.as_deref(), Some(crate::SCRIPTED_NOTE));
        assert!(!note.text_cut, "whole: {:?}", note.rect);
    }

    /// #251: only `--window-script` marks a run scripted, in either spelling.
    #[test]
    fn window_script_flags_mark_a_scripted_run() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(crate::is_scripted(v(&["simee", "--window-script", "a.json"])));
        assert!(crate::is_scripted(v(&["simee", "--window-script=a.json"])));
        assert!(!crate::is_scripted(v(&["simee", "--script", "a.json"])));
        assert!(!crate::is_scripted(v(&["simee"])));
    }

    /// #725: a socket the window can't serve the API on says why, with sim-api's reason: in the
    /// API row (its word, a red dot and its tooltip) and on the status line.
    #[test]
    fn an_api_socket_that_cant_be_served_says_why() {
        let long = std::path::PathBuf::from(format!("/tmp/{}/simee.sock", "d".repeat(120)));
        let mut rt = runtime(crate::demo, (1240.0, 870.0));
        let at = long.clone();
        rt.update(move |s, _| crate::serve_api(s, at));
        settle(&mut rt);
        assert_eq!(rt.state.socket, None);
        let why = rt.state.socket_error.clone().expect("the reason is kept");
        // Unix refuses the path's length; Windows refuses a path where a pipe name goes.
        let expected = if cfg!(windows) {
            why.contains("is not a pipe name")
        } else {
            why.contains("bytes, longer than the") && why.contains("SIMEE_SOCKET")
        };
        assert!(expected, "sim-api's reason: {why}");
        let api = info(&rt, "api-status").expect("the API row");
        assert_eq!(api.help, Some(format!("This window isn't serving the simee API: {why}")));
        assert_eq!(info(&rt, "api-status-word").and_then(|w| w.text).as_deref(), Some("off"));
        assert_eq!(info(&rt, "api-status-dot").map(|d| d.fill), Some(tok::accent(2, true)), "the app's red");
        assert_eq!(rt.state.status, Some(format!("API socket {}: {why}", long.display())));
    }

    fn press(rt: &mut Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} is on screen"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(rt);
    }

    /// The stage toolbar's buttons, left to right.
    fn toolbar(rt: &Runtime<State>) -> Vec<rune::ElementInfo> {
        let all = rt.elements();
        let Some(controls) = all.iter().position(|e| e.key.as_deref() == Some("controls")) else { return Vec::new() };
        let mut out: Vec<rune::ElementInfo> = all.iter().filter(|e| e.parent == Some(controls) && e.role == "button").cloned().collect();
        out.sort_by(|a, b| a.rect[0].total_cmp(&b.rect[0]));
        out
    }

    /// #588, #591: at the minimum window width, with both panes shown, a crowded toolbar keeps
    /// the 3D toggle and puts what doesn't fit in its overflow menu; nothing runs past the stage
    /// or under the title. A pick there does what the button does and closes the menu.
    #[test]
    fn a_crowded_toolbar_at_minimum_width_overflows_into_a_menu() {
        let mut rt = runtime(crowded_toolbar_scene, (1000.0, 560.0));
        let stage_right = 1000.0 - crate::panes::shown_width(&rt.state, crate::panes::Side::Inspector) - 16.0;
        let buttons = toolbar(&rt);
        let keys: Vec<&str> = buttons.iter().filter_map(|e| e.key.as_deref()).collect();
        assert!(keys.contains(&"view3d-button"), "the 3D toggle stays: {keys:?}");
        assert_eq!(keys.last(), Some(&"toolbar-more"), "the overflow menu ends it: {keys:?}");
        for b in &buttons {
            assert!(b.rect[0] + b.rect[2] <= stage_right + 0.5, "{:?} runs past the stage: {:?}", b.key, b.rect);
        }
        // The title and its menu's chevron (#608) keep their room before the buttons.
        let title = info(&rt, "title-area").expect("title");
        assert!(title.rect[0] + title.rect[2] <= buttons[0].rect[0], "the title ends before the buttons");
        assert!(title.rect[2] >= TITLE_MIN - 8.0 - 0.5, "the title keeps its room: {:?}", title.rect);
        let chevron = info(&rt, crate::device_menu::CHEVRON_KEY).expect("the chevron");
        assert!(chevron.rect[0] + chevron.rect[2] <= buttons[0].rect[0], "the chevron is before the buttons: {:?}", chevron.rect);
        // The menu lists the rest, and a pick does what the button would.
        press(&mut rt, "toolbar-more");
        let items: Vec<String> = rt.elements().into_iter().filter(|e| e.role == "menuitem").filter_map(|e| e.key).collect();
        assert!(items.iter().any(|k| k == "flip-button-more"), "{items:?}");
        assert!(items.iter().all(|k| !keys.contains(&k.trim_end_matches("-more"))), "nothing is in both: {items:?}");
        rt.poll = None;
        press(&mut rt, "flip-button-more");
        assert!(rt.find("toolbar-menu").is_none(), "a pick closes the menu");
        assert_eq!(rt.state.actions, [Action::View3d(crate::scene::Command::Flip)]);
        // Escape closes it too.
        rt.state.actions.clear();
        press(&mut rt, "toolbar-more");
        assert!(rt.find("toolbar-menu").is_some());
        rt.key(KeyEvent::from(Key::Escape));
        settle(&mut rt);
        assert!(rt.find("toolbar-menu").is_none() && !rt.state.panes.toolbar_menu);
    }

    /// #600: at the window's own minimum (the stage alone, both panes collapsed) the toolbar still
    /// keeps the 3D toggle and its overflow menu, and nothing runs past the window.
    #[test]
    fn the_toolbar_fits_the_window_at_its_minimum() {
        let size = crate::panes::MIN_WINDOW;
        let rt = runtime(crowded_toolbar_scene, size);
        let buttons = toolbar(&rt);
        let keys: Vec<&str> = buttons.iter().filter_map(|e| e.key.as_deref()).collect();
        assert!(keys.contains(&"view3d-button") && keys.last() == Some(&"toolbar-more"), "{keys:?}");
        for b in &buttons {
            assert!(b.rect[0] >= 0.0 && b.rect[0] + b.rect[2] <= size.0 + 0.5, "{:?} leaves the window: {:?}", b.key, b.rect);
        }
    }

    /// #633: a headless snap draws one frame, so the toolbar's room can't wait for a later
    /// frame's window width: on the first frame at the minimum width the buttons already end in
    /// the overflow menu, none cut by the panel's edge. The window's width is never told to the
    /// state first, as in a snap.
    #[test]
    fn the_first_frame_already_overflows_at_minimum_width() {
        let mut s = crate::init();
        crowded_toolbar_scene(&mut s);
        let mut rt = Runtime::new(s, view, (1000.0, 560.0), Env::new(true, 2.0));
        rt.frame(1.0 / 60.0);
        let keys: Vec<String> = toolbar(&rt).into_iter().filter_map(|e| e.key).collect();
        assert_eq!(keys.last().map(String::as_str), Some("toolbar-more"), "{keys:?}");
        let controls = info(&rt, "controls").expect("the toolbar row");
        for b in toolbar(&rt) {
            assert!(b.rect[0] + b.rect[2] <= controls.rect[0] + controls.rect[2] + 0.5, "{:?} is cut: {:?}", b.key, b.rect);
        }
    }

    /// #633: a narrower stage than the minimum window (the panes' widths aren't the point) folds
    /// more buttons, and a wider one fewer: the room is what the layout gave the toolbar row.
    #[test]
    fn the_overflow_follows_the_toolbar_rows_own_width() {
        let count = |w: f32| {
            let mut s = crate::init();
            crowded_toolbar_scene(&mut s);
            let mut rt = Runtime::new(s, view, (w, 560.0), Env::new(true, 2.0));
            rt.frame(1.0 / 60.0);
            toolbar(&rt).len()
        };
        assert!(count(1000.0) <= count(1100.0) && count(1100.0) <= count(1340.0));
        assert!(count(1000.0) < count(1340.0), "folds at 1000, not at 1340");
    }

    /// The menu opens only when asked: if nothing overflows while it is open (no device here), the
    /// flag clears, and the menu doesn't reappear when the toolbar overflows again.
    #[test]
    fn the_overflow_menu_does_not_reopen_unasked() {
        let mut rt = runtime(crowded_toolbar_scene, (1000.0, 560.0));
        press(&mut rt, "toolbar-more");
        assert!(rt.state.panes.toolbar_menu && rt.find("toolbar-menu").is_some());
        let selected = rt.state.selected.clone();
        rt.update(|s, _| s.selected = None);
        settle(&mut rt);
        assert!(!rt.state.panes.toolbar_menu, "cleared with nothing to overflow");
        rt.update(|s, _| s.selected = selected);
        settle(&mut rt);
        assert!(rt.find("toolbar-more").is_some(), "overflowing again");
        assert!(rt.find("toolbar-menu").is_none(), "but not open");
    }

    /// At the default size the same toolbar fits whole: no overflow menu.
    #[test]
    fn the_crowded_toolbar_fits_at_the_default_size() {
        let rt = runtime(crowded_toolbar_scene, (1340.0, 870.0));
        let keys: Vec<String> = toolbar(&rt).into_iter().filter_map(|e| e.key).collect();
        assert!(!keys.iter().any(|k| k == "toolbar-more"), "{keys:?}");
        for k in ["view3d-button", "face-on-button", "flip-button", "rotate-button", "screenshot-button"] {
            assert!(keys.iter().any(|x| x == k), "{k}: {keys:?}");
        }
        // #608: popping out is the title menu's Open In (and ⌘⇧O), not a toolbar button.
        assert!(!keys.iter().any(|k| k == "popout-button"), "{keys:?}");
    }

    /// With no device the toolbar has no device buttons and no 3D toggle; the title says to
    /// select one.
    #[test]
    fn with_no_device_the_toolbar_has_only_its_title() {
        let rt = runtime(empty_toolbar_scene, (1000.0, 560.0));
        assert!(toolbar(&rt).is_empty(), "{:?}", toolbar(&rt).iter().map(|e| e.key.clone()).collect::<Vec<_>>());
        assert_eq!(info(&rt, "device-title").and_then(|e| e.text).as_deref(), Some("Select a device"));
        assert!(rt.find("sidebar-toggle").is_some() && rt.find("inspector-toggle").is_some());
    }

    /// #591: the cube toggles the 3D view the way ⌘3 does (the same status line and state),
    /// pressed while it's on, with "3D view (⌘3)" as its tooltip.
    #[test]
    fn the_3d_button_toggles_the_view_like_cmd_3() {
        let mut rt = runtime(crate::bodies::android_scene, (1340.0, 870.0));
        rt.update(|s, _| s.scene.view3d.supported = true);
        settle(&mut rt);
        let b = info(&rt, "view3d-button").expect("the 3D toggle");
        assert_eq!(b.help, Some(view3d_label()));
        assert_ne!(b.fill, tok::accent(0, true), "off: not pressed");
        press(&mut rt, "view3d-button");
        assert!(rt.state.scene.view3d.on && rt.find("scene-3d").is_some());
        assert_eq!(rt.state.status.as_deref(), Some(crate::scene::ON), "as ⌘3 says");
        assert_eq!(info(&rt, "view3d-button").map(|e| e.fill), Some(tok::accent(0, true)), "pressed while on");
        assert!(rt.find("face-on-button").is_some() && rt.find("flip-button").is_some());
        rt.key(KeyEvent { key: Key::Command('3'), mods: rune::Mods { cmd: true, ..rune::Mods::default() } });
        settle(&mut rt);
        assert!(!rt.state.scene.view3d.on, "⌘3 turns off what the button turned on");
        assert_ne!(info(&rt, "view3d-button").map(|e| e.fill), Some(tok::accent(0, true)));
    }

    /// #625: under the 3D view the stage's margin is the band or the body's bleed, whichever is
    /// wider. The flat screen the view lays out is the one the compositor computes from the
    /// slot's payload (`scene::screen_rect`), so face on samples it 1:1; with 3D off the screen
    /// is where it always was; a portrait phone's screen keeps its size in 3D (its bezel is
    /// inside the band), and a landscape one's is smaller by its bleed.
    #[test]
    fn the_3d_stage_lays_out_the_screen_the_compositor_draws_over() {
        let scenes = [
            ("demo", crate::demo as fn(&mut State)),
            ("android", crate::bodies::android_scene),
            ("tablet", crate::bodies::tablet_scene),
            ("foldable", crate::bodies::foldable_scene),
            ("turned", crate::bodies::turned_scene),
        ];
        for (name, scene) in scenes {
            for size in [(1240.0, 870.0), (2000.0, 760.0), (1000.0, 560.0)] {
                let mut rt = runtime(scene, size);
                let flat = rt.presented("device-screen").expect("the flat screen").0;
                rt.update(|s, _| s.scene.view3d = crate::scene::Toggle { on: true, supported: true, ..Default::default() });
                settle(&mut rt);
                let what = format!("{name} at {size:?}");
                let (slot, _) = rt.presented("scene-3d").unwrap_or_else(|| panic!("{what}: the 3D slot"));
                let (screen, _) = rt.presented("device-screen").unwrap_or_else(|| panic!("{what}: the flat screen"));
                let (w, h) = rt.state.screen_size();
                let bleed = crate::scene::bleed(&rt.state);
                assert!(bleed[0] > 0.0 && bleed[1] > 0.0, "{what}: the body bleeds past its screen");
                let want = crate::scene::screen_rect(slot, 1.0, [crate::bezel::BAND, w as f32 / h as f32, bleed[0], bleed[1]]);
                let near = screen.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.01);
                assert!(near, "{what}: laid out {screen:?}, the compositor's {want:?}");
                if name == "demo" && size == (1240.0, 870.0) {
                    assert_eq!(screen, flat, "{what}: a portrait phone's bezel fits the band, so 3D keeps its size");
                }
                if name == "turned" && size == (2000.0, 760.0) {
                    assert!(screen[3] < flat[3] - 4.0, "{what}: the landscape phone makes room for its bezel");
                }
                rt.update(|s, _| s.scene.view3d.on = false);
                settle(&mut rt);
                assert_eq!(rt.presented("device-screen").map(|p| p.0), Some(flat), "{what}: 3D off, the flat view's own size");
            }
        }
    }

    /// A head unit's flat screen sits in the 3D body's even bezel (#1441): the frame is the
    /// screen's box grown by the same share of its size on each side, the screen keeps its own
    /// shape, and no other device gets a frame.
    #[test]
    fn a_head_unit_screen_is_framed_in_the_same_even_bezel_as_3d() {
        for scene in [crate::bodies::auto_scene as fn(&mut State), crate::bodies::carplay_scene] {
            let rt = runtime(scene, (1240.0, 870.0));
            let (frame, _) = rt.presented("device-frame").expect("the head unit's frame");
            let (screen, _) = rt.presented("device-screen").expect("the screen");
            let (left, top) = (screen[0] - frame[0], screen[1] - frame[1]);
            let (right, bottom) = (frame[0] + frame[2] - screen[0] - screen[2], frame[1] + frame[3] - screen[1] - screen[3]);
            assert!(left > 1.0 && (left - right).abs() < 0.6 && (top - bottom).abs() < 0.6, "even: {frame:?} {screen:?}");
            let body = crate::scene::body_for(&rt.state).expect("a body");
            let [bx, by] = body.head_unit_bezel().expect("a head unit");
            assert!((left / screen[2] - bx).abs() < 0.003 && (top / screen[3] - by).abs() < 0.003, "{left} {top} of {screen:?}");
        }
        let phone = runtime(crate::bodies::android_scene, (1240.0, 870.0));
        assert!(phone.presented("device-frame").is_none(), "a phone has no frame");
    }

    /// #506: the iPhone and the CarPlay head unit in one scene. The stage lays out the phone's
    /// flat screen and the head unit's (in the right margin), side by side and apart, exactly
    /// where the compositor samples them (`scene::screen_rect`, `scene::companion_rect`); the
    /// margin is made for both bodies; with 3D off, or no head unit, there is no second screen.
    #[test]
    fn the_carplay_pair_lays_out_both_flat_screens_the_compositor_samples() {
        for size in [(1240.0, 870.0), (2000.0, 760.0), (1000.0, 560.0)] {
            let what = format!("at {size:?}");
            let mut rt = runtime(crate::scene::carplay_pair_scene, size);
            assert!(rt.find("companion-screen").is_none(), "{what}: flat, the window shows the iPhone alone");
            rt.update(|s, _| s.scene.view3d = crate::scene::Toggle { on: true, supported: true, ..Default::default() });
            settle(&mut rt);
            let (slot, _) = rt.presented("scene-3d").unwrap_or_else(|| panic!("{what}: the 3D slot"));
            let (phone, _) = rt.presented("device-screen").unwrap_or_else(|| panic!("{what}: the phone's screen"));
            let (head, _) = rt.presented("companion-screen").unwrap_or_else(|| panic!("{what}: the head unit's screen"));
            let [left, right, up] = crate::scene::reach(&rt.state);
            let data = [crate::bezel::BAND, 402.0 / 874.0, left, up];
            let near = |a: [f32; 4], b: [f32; 4]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.01);
            let want = crate::scene::screen_rect_sides(slot, 1.0, data, right);
            assert!(near(phone, want), "{what}: the phone's screen is laid out {phone:?}, the compositor's {want:?}");
            let want = crate::scene::companion_rect(slot, 1.0, data, right, 800.0 / 480.0);
            assert!(near(head, want), "{what}: the head unit's screen is laid out {head:?}, the compositor's {want:?}");
            // Side by side: the head unit's screen right of the phone's, inside the slot, and in
            // the same 800:480 shape as the display.
            assert!(head[0] >= phone[0] + phone[2], "{what}: {phone:?} then {head:?}");
            assert!(head[0] + head[2] <= slot[0] + slot[2] + 0.01 && head[1] >= slot[1] && head[1] + head[3] <= slot[1] + slot[3] + 0.01);
            assert!((head[2] / head[3] / (800.0 / 480.0) - 1.0).abs() < 0.01, "{what}: {head:?}");
            // The margin holds both bodies: wider than a phone alone needs.
            let alone = {
                rt.update(|s, _| s.scene.companion = None);
                crate::scene::bleed(&rt.state)
            };
            assert!(right > 4.0 * alone[0], "{what}: {right} against {alone:?}");
            assert!(crate::scene::shares([left, right, up])[0] < 0.1, "{what}: the left margin holds only the phone's own bezel");
            settle(&mut rt);
            assert!(rt.find("companion-screen").is_none(), "{what}: no head unit, no second screen");
        }
        let mut rt = runtime(crate::scene::carplay_pair_scene, (1240.0, 870.0));
        rt.update(|s, _| s.scene.view3d = crate::scene::Toggle { on: false, supported: true, ..Default::default() });
        settle(&mut rt);
        assert!(rt.find("companion-screen").is_none(), "with 3D off there is no second screen");
    }

    /// #591: with no body for the device, or no compositor, the cube is there but dimmed, says
    /// why in its tooltip, and a press does nothing.
    #[test]
    fn the_3d_button_is_disabled_with_the_reason_when_there_is_no_body() {
        fn bodiless(s: &mut State) {
            crate::demo(s);
            // A device type no body matches, and no form factor to fall back on.
            let selected = s.selected.clone();
            s.devices.iter_mut().filter(|d| selected.as_deref() == Some(d.udid.as_str())).for_each(|d| {
                d.device_type_id = "com.example.NoSuchDevice".into();
                d.form_factor = None;
            });
            s.scene.view3d.supported = true;
        }
        let mut rt = runtime(bodiless, (1240.0, 870.0));
        assert!(crate::scene::body_for(&rt.state).is_none(), "the scene's device has no body");
        let b = info(&rt, "view3d-button").expect("shown, so the view stays discoverable");
        assert_eq!(b.help.as_deref(), Some(crate::scene::NO_BODY.as_str()));
        assert_eq!(b.label, Some(view3d_label()));
        rt.poll = None;
        press(&mut rt, "view3d-button");
        assert!(rt.state.actions.is_empty() && !rt.state.scene.view3d.on, "a press does nothing");
        // No compositor (live Rust editing): the same, with that reason.
        let mut rt = runtime(crate::bodies::android_scene, (1240.0, 870.0));
        rt.update(|s, _| s.scene.view3d.supported = false);
        settle(&mut rt);
        assert_eq!(info(&rt, "view3d-button").and_then(|e| e.help).as_deref(), Some(crate::scene::UNAVAILABLE));
    }

    /// #562: an Android device's panel lists its tools from the method table, grouped; a tool
    /// with a view opens it beside the device, one that acts queues its action, one the device
    /// can't use is dimmed with the reason; the log's last lines stay under them.
    #[test]
    fn the_android_panel_lists_the_devices_tools() {
        let mut rt = runtime(crate::bodies::android_scene, (1240.0, 870.0));
        let ctx = crate::registry::Context::of_state(&rt.state).expect("the Pixel");
        let sections =
            crate::registry::Registry::standard().layout(&ctx, &crate::registry::Prefs::default(), crate::sidebar::PaneId::Tools);
        for slot in &sections {
            let label = format!("tools-{}", slot.spec.id);
            assert!(info(&rt, &label).is_some(), "{label}");
            for tool in &slot.tools {
                assert!(info(&rt, &tool.key).is_some(), "{}", tool.id);
            }
        }
        // Inside the panel, never past its edge.
        let panel = info(&rt, "pane-host").expect("panel").target;
        let chip = info(&rt, "tool-status_bar").expect("status_bar").target;
        assert!(chip[0] >= panel[0] && chip[0] + chip[2] <= panel[0] + panel[2] + 0.5, "{chip:?} in {panel:?}");
        // A phone has no hinge: fold isn't offered at all (#1350).
        assert!(info(&rt, "tool-fold").is_none());
        rt.poll = None;
        press(&mut rt, "tool-memory_warning");
        assert_eq!(rt.state.actions, [Action::Debug(crate::debug::api("memory warning", "memory_warning", serde_json::json!({})))]);
        rt.state.actions.clear();
        // The log's tail, and its button selects the Logs pane with the whole log.
        for key in ["log-0", "log-3"] {
            assert!(info(&rt, key).is_some(), "{key}");
        }
        press(&mut rt, "log-open");
        assert_eq!(crate::sidebar::on_screen(&rt.state), Some(crate::sidebar::PaneId::Logs));
        assert!(info(&rt, "pane-log-0").is_some(), "the whole log in the Logs pane");
        // #662: the data's chips select the sidebar's panes, never a view in the canvas.
        rt.update(|s, _| s.prefs.current.pane = Some(crate::sidebar::PaneId::Tools));
        settle(&mut rt);
        rt.state.actions.clear();
        press(&mut rt, "tool-processes");
        assert_eq!(rt.state.actions, [Action::Pane(crate::sidebar::PaneId::Processes)]);
        rt.poll = Some(crate::poll);
        settle(&mut rt);
        assert_eq!(rt.state.debug.pane, Some(crate::sidebar::PaneId::Processes), "its data loads");
        assert!(info(&rt, "panel-processes").is_some(), "in the sidebar");
        for (chip, shows) in
            [("tool-connections", "net-lte"), ("tool-containers", "panel-storage"), ("tool-prefs_read", "panel-preferences")]
        {
            press(&mut rt, "sidebar-tab-tools");
            press(&mut rt, chip);
            assert!(info(&rt, shows).is_some(), "{chip} shows {shows}");
        }
    }

    /// A right-click on a Network preset pins it, as on any tool; a press runs it.
    #[test]
    fn a_network_preset_pins_on_a_right_click() {
        let mut rt = runtime(crate::demo, (1240.0, 870.0));
        rt.update(|s, _| s.prefs.current.pane = Some(crate::sidebar::PaneId::Network));
        settle(&mut rt);
        assert!(!rt.state.prefs.current.tool_layout.is_favorite("network_shape:lte"));
        // With no poll the actions stay queued: a left press leaves its preset there (the control
        // that shows this check can fail), a right-click leaves nothing.
        rt.poll = None;
        rt.state.actions.clear();
        crate::registry::testing::press(&mut rt, "net-lte");
        assert!(!rt.state.actions.is_empty(), "a left press queues the preset");
        assert!(!rt.state.prefs.current.tool_layout.is_favorite("network_shape:lte"), "and does not pin");
        rt.state.actions.clear();
        crate::registry::testing::right_click(&mut rt, "net-lte");
        assert!(rt.state.actions.is_empty(), "a right-click queues no run");
        assert!(rt.state.prefs.current.tool_layout.is_favorite("network_shape:lte"), "pinned");
        crate::registry::testing::right_click(&mut rt, "net-lte");
        assert!(!rt.state.prefs.current.tool_layout.is_favorite("network_shape:lte"), "unpinned");
    }

    /// HTTPS inspection (#182) sits at the top of the Network pane, beside the shaping presets: its
    /// toggle, and the offer to clean up what a simee that exited left on.
    #[test]
    fn https_inspection_is_at_the_top_of_the_network_pane() {
        let mut rt = runtime(crate::demo, (1240.0, 870.0));
        rt.update(|s, _| s.prefs.current.pane = Some(crate::sidebar::PaneId::Network));
        settle(&mut rt);
        assert!(info(&rt, "net-lte").is_some(), "shaping");
        assert!(info(&rt, "net-inspect").is_some_and(|i| i.label.as_deref() == Some("Inspect HTTPS")), "and HTTPS inspection beside it");
        // What a simee that exited left on is offered for cleanup, which turns inspection off.
        rt.update(|s, _| {
            s.debug.net_state = serde_json::json!({"inspecting": false, "stale": {"pid": 4242, "trusted": true, "proxy_port": 50123}});
        });
        settle(&mut rt);
        assert!(info(&rt, "net-inspect").is_some_and(|i| i.label.as_deref() == Some("Clean up HTTPS inspection")));
        assert!(
            info(&rt, "net-inspect-summary").and_then(|i| i.text).is_some_and(|l| l.contains("left on by a simee that exited")),
            "the leftover is named, not shown as off"
        );
        // Without the poll, which would carry the action out.
        rt.poll = None;
        rt.state.actions.clear();
        crate::registry::testing::press(&mut rt, "net-inspect");
        assert!(
            matches!(rt.state.actions.as_slice(), [Action::Debug(crate::debug::DebugAction::Api { method: "network_inspect", params, .. })] if params["on"] == false),
            "{:?}",
            rt.state.actions
        );
    }

    /// #580: the count of other devices' boots has a line of its own under the title and
    /// Refresh, so "1 device booting" is whole at the default sidebar width, and at the minimum.
    #[test]
    fn the_booting_count_is_not_cut_short() {
        for width in [crate::panes::Side::Sidebar.range().default, crate::panes::Side::Sidebar.range().min] {
            let mut rt = runtime(crate::demo, (1240.0, 870.0));
            let (tx, rx) = std::sync::mpsc::channel::<()>();
            let work: crate::jobs::Work = Box::new(move || {
                let _ = rx.recv();
                Ok(())
            });
            rt.update(move |s, _| {
                s.prefs.current.sidebar.width = width;
                s.jobs.start("B2", crate::jobs::BOOTING, work, None).expect("a job");
            });
            settle(&mut rt);
            let count = info(&rt, "window-busy").expect("the count");
            assert_eq!(count.text.as_deref(), Some("1 device booting"));
            assert!(!count.text_cut, "whole at {width}: {:?}", count.rect);
            let refresh = info(&rt, "refresh-button").expect("refresh");
            assert!(count.rect[1] >= refresh.rect[1] + refresh.rect[3] - 0.5, "under the title and Refresh");
            drop(tx);
        }
    }

    fn advertised(simee: bool) -> sim_android::RunningInstance {
        sim_android::RunningInstance { pid: 1, avd_name: "lane".into(), console_port: 5610, adb_port: 5611, avd_dir: None, simee }
    }

    /// #1136: the empty state follows who runs the device: the stock emulator is named with its
    /// port, simee's own and an unadvertised device say boot, and a boot from here wins.
    #[test]
    fn the_empty_state_follows_who_runs_the_device() {
        assert_eq!(Empty::of(false, None), Empty::Boot);
        assert_eq!(Empty::of(false, Some(&advertised(true))), Empty::Boot);
        assert_eq!(Empty::of(false, Some(&advertised(false))), Empty::Stock { port: 5610 });
        assert_eq!(Empty::of(true, None), Empty::Booting);
        assert_eq!(Empty::of(true, Some(&advertised(false))), Empty::Booting);
    }

    /// #1136: a booted AVD the stock emulator runs says so instead of inviting a boot, and
    /// Restart with simee asks before it stops anything.
    #[test]
    fn a_stock_device_says_so_and_restart_asks_first() {
        let mut rt = runtime(crate::empty, (1240.0, 870.0));
        rt.poll = None;
        rt.update(|s, _| {
            let info = crate::android_info("lane", sim_core::form_factor::FormFactor::Phone, "android-36;google_apis", DeviceState::Booted);
            s.devices.push(info.clone());
            s.selected = Some("lane".into());
            s.scan.android = Some(sim_android::Device { info, avd: None, load_error: None, running: Some(advertised(false)) });
        });
        settle(&mut rt);
        assert!(info(&rt, "restart-unavailable").is_none(), "an unreadable image doesn't block");
        let text = info(&rt, "placeholder-text").and_then(|e| e.text).expect("the message");
        assert!(text.contains("stock emulator") && text.contains("5610") && !text.contains("Boot a device"), "{text}");
        crate::registry::testing::press(&mut rt, "restart-with-simee");
        assert!(info(&rt, "tool-confirm-sheet").is_some() && rt.state.actions.is_empty(), "asked, not run");
        crate::registry::testing::press(&mut rt, "tool-confirm-cancel");
        assert!(rt.state.actions.is_empty(), "Cancel stops nothing");
        crate::registry::testing::press(&mut rt, "restart-with-simee");
        crate::registry::testing::press(&mut rt, "tool-confirm-yes");
        assert_eq!(rt.state.actions, [Action::RestartWithSimee("lane".into())]);
    }

    /// #1141: where simee's emu can't boot the image, Restart with simee is replaced by why, so
    /// it never stops the stock emulator and leaves the device down.
    #[test]
    fn restart_is_unavailable_where_emu_cannot_boot_the_image() {
        let dir = std::env::temp_dir().join(format!("simee-restart-blocker-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("source.properties"), "AndroidVersion.ApiLevel=26\n").expect("props");
        let mut rt = runtime(crate::empty, (1240.0, 870.0));
        rt.poll = None;
        rt.update(|s, _| {
            let info = crate::android_info("lane", sim_core::form_factor::FormFactor::Phone, "android-26;default", DeviceState::Booted);
            s.devices.push(info.clone());
            s.selected = Some("lane".into());
            let avd =
                sim_android::Avd { name: "lane".into(), dir: dir.clone(), config: Default::default(), sysdir: dir.clone(), sdk_root: None };
            s.scan.android = Some(sim_android::Device { info, avd: Some(avd), load_error: None, running: Some(advertised(false)) });
        });
        settle(&mut rt);
        let why = info(&rt, "restart-unavailable").and_then(|e| e.text).expect("says why");
        assert!(why.contains("API 26"), "{why}");
        assert!(info(&rt, "restart-with-simee").is_none(), "no button to press");
        std::fs::remove_dir_all(&dir).ok();
    }
}
