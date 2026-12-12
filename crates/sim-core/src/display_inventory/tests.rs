#![allow(clippy::unwrap_used)]

//! Over AutoMobile's captures (`testdata/display-inventory/`, commit `70ee1eb20e`) and its
//! `AndroidDisplayInventory` test cases that need no executor.

use super::*;

const FOLD_SF: &str = include_str!("../../testdata/display-inventory/android-display/fold-surfaceflinger.txt");
const FOLD_OPEN_INFO: &str = include_str!("../../testdata/display-inventory/android-display/fold-open-display-device-info.txt");
const FOLD_STATES: &str = include_str!("../../testdata/display-inventory/android-display/fold-states.txt");
const DUAL_INFO: &str = include_str!("../../testdata/display-inventory/android-display/dual-display-device-info.txt");
const PHONE_SF: &str = include_str!("../../testdata/display-inventory/android-display/phone-surfaceflinger.txt");
const PHONE_INFO: &str = include_str!("../../testdata/display-inventory/android-display/phone-display-device-info.txt");
const PHONE_STATES: &str = include_str!("../../testdata/display-inventory/android-display/phone-states.txt");
const NO_STATES: &str = "Supported states: []";

const INNER: u64 = 4619827259835644672;
const COVER: u64 = 4619827551948147201;

fn size(width: u32, height: u32) -> Size {
    Size { width, height }
}

fn panel(id: u64, logical: Option<u32>, w: u32, h: u32, role: Role) -> Panel {
    Panel { key: id.to_string(), physical_id: Some(id), logical_id: logical, size: size(w, h), role }
}

fn roles(i: &Inventory) -> Vec<Role> {
    i.panels.iter().map(|p| p.role).collect()
}

#[test]
fn finds_both_pixel_fold_panels_when_only_the_inner_one_has_a_logical_display() {
    let got = inventory("", "", FOLD_SF, FOLD_STATES).unwrap_err();
    assert_eq!(got.reason, "no matched physical display records");
    let i = inventory(FOLD_OPEN_INFO, "", FOLD_SF, FOLD_STATES).unwrap();
    assert_eq!(i.panels, vec![panel(INNER, None, 2076, 2152, Role::Inner), panel(COVER, None, 1080, 2364, Role::Cover),]);
    assert_eq!(i.postures, vec![Posture::Closed, Posture::HalfOpened, Posture::Opened, Posture::RearDisplay]);
    assert!(i.is_multi());
}

#[test]
fn the_logical_ids_follow_the_fold_in_the_pixel_10_pro_fold_captures() {
    let open = inventory(
        include_str!("../../testdata/display-inventory/android-display/fold-pixel10pf-api36/fold-open-displays.txt"),
        include_str!("../../testdata/display-inventory/android-fold-displays/fold-open-get-displays.txt"),
        include_str!("../../testdata/display-inventory/android-display/fold-pixel10pf-api36/fold-open-surfaceflinger.txt"),
        include_str!("../../testdata/display-inventory/android-display/fold-pixel10pf-api36/fold-print-states.txt"),
    )
    .unwrap();
    assert_eq!(open.panels[0], panel(INNER, Some(0), 2076, 2152, Role::Inner));
    assert_eq!(open.panels[1], panel(COVER, None, 1080, 2364, Role::Cover));

    let closed = inventory(
        include_str!("../../testdata/display-inventory/android-display/fold-pixel10pf-api36/fold-closed-displays.txt"),
        include_str!("../../testdata/display-inventory/android-fold-displays/fold-closed-get-displays.txt"),
        include_str!("../../testdata/display-inventory/android-display/fold-pixel10pf-api36/fold-closed-surfaceflinger.txt"),
        include_str!("../../testdata/display-inventory/android-display/fold-pixel10pf-api36/fold-print-states.txt"),
    )
    .unwrap();
    assert_eq!(closed.panels[0], panel(INNER, None, 2076, 2152, Role::Inner));
    assert_eq!(closed.panels[1], panel(COVER, Some(0), 1080, 2364, Role::Cover));
    assert_eq!(closed.states.len(), 4);
    assert_eq!(closed.states[3], DeviceState { id: 3, name: "REAR_DISPLAY_MODE".into(), flags: vec!["app_accessible".into()] });
}

#[test]
fn omits_a_single_display_phone() {
    let i = inventory(PHONE_INFO, "", PHONE_SF, PHONE_STATES).unwrap();
    assert!(!i.is_multi());
    assert_eq!(i.panels, vec![panel(INNER, None, 1080, 2400, Role::Unknown)]);
    assert_eq!(i.postures, vec![Posture::Unknown]);
    assert!(i.states.is_empty());
}

#[test]
fn empty_output_is_unreadable() {
    let e = inventory("", "", "", "").unwrap_err();
    assert_eq!(e.reason, "no matched physical display records");
    assert!(e.to_string().contains("unreadable"));
}

#[test]
fn keeps_the_two_enabled_display_rig_working() {
    let i = inventory(DUAL_INFO, "", FOLD_SF, NO_STATES).unwrap();
    assert_eq!(i.panels, vec![panel(INNER, None, 2256, 2504, Role::Inner), panel(COVER, None, 1080, 2520, Role::Cover),]);
}

#[test]
fn maps_vendor_state_names_and_retains_unknown_states() {
    let text = "Supported states: [\nDeviceState{identifier=0, name='TENT'}\nDeviceState{identifier=1, name='MYSTERY'}\n]";
    assert_eq!(parse_postures(text), vec![Posture::Tent, Posture::Unknown]);
}

#[test]
fn parses_state_identifiers_names_and_flags() {
    let text = "Supported states: [\nDeviceState{identifier=0, name='CLOSED', app_accessible=true}\nDeviceState{identifier=7, name='HALF_OPENED', app_accessible=true, cancel_when_requester_not_on_top=false}\n]";
    let states = parse_device_states(text);
    assert_eq!(
        states,
        vec![
            DeviceState { id: 0, name: "CLOSED".into(), flags: vec!["app_accessible".into()] },
            DeviceState { id: 7, name: "HALF_OPENED".into(), flags: vec!["app_accessible".into()] },
        ]
    );
    assert_eq!(states[1].posture(), Posture::HalfOpened);
    assert_eq!(Posture::HalfOpened.name(), "half_opened");
}

#[test]
fn a_record_that_is_not_a_state_is_skipped() {
    assert!(parse_device_states("DeviceState{identifier=x, name='A'}\nDeviceState{identifier=1}").is_empty());
}

#[test]
fn reads_the_committed_base_and_override_states() {
    let report =
        parse_state_report(include_str!("../../testdata/display-inventory/android-display/foldpf-2-rear-display-override-state.txt"));
    assert_eq!(report.committed.as_ref().map(|s| s.id), Some(3));
    assert_eq!(report.override_state.as_ref().map(|s| s.name.as_str()), Some("REAR_DISPLAY_MODE"));
    assert_eq!(report.base.as_ref().map(|s| s.name.as_str()), Some("OPENED"));

    let plain = parse_state_report(include_str!("../../testdata/display-inventory/android-display/foldpf-1-default-state.txt"));
    assert_eq!(plain.committed.as_ref().map(|s| s.id), Some(2));
    assert_eq!((plain.base, plain.override_state), (None, None));
}

#[test]
fn reads_the_committed_identifier_through_the_override_sequence() {
    // The Pixel 10 Pro Fold API 36 sequence (#8468): `state` and `print-state` agree at each step.
    let steps = [
        (
            include_str!("../../testdata/display-inventory/android-display/foldpf-1-default-state.txt"),
            include_str!("../../testdata/display-inventory/android-display/foldpf-1-default-print-state.txt"),
            2,
        ),
        (
            include_str!("../../testdata/display-inventory/android-display/foldpf-2-rear-display-override-state.txt"),
            include_str!("../../testdata/display-inventory/android-display/foldpf-2-rear-display-override-print-state.txt"),
            3,
        ),
        (
            include_str!("../../testdata/display-inventory/android-display/foldpf-3-unfold-while-override-state.txt"),
            include_str!("../../testdata/display-inventory/android-display/foldpf-3-unfold-while-override-print-state.txt"),
            3,
        ),
        (
            include_str!("../../testdata/display-inventory/android-display/foldpf-4-fold-while-override-state.txt"),
            include_str!("../../testdata/display-inventory/android-display/foldpf-4-fold-while-override-print-state.txt"),
            0,
        ),
        (
            include_str!("../../testdata/display-inventory/android-display/foldpf-5-after-reset-state.txt"),
            include_str!("../../testdata/display-inventory/android-display/foldpf-5-after-reset-print-state.txt"),
            0,
        ),
        (
            include_str!("../../testdata/display-inventory/android-display/foldpf-6-fold-from-closed-base-while-override-state.txt"),
            include_str!("../../testdata/display-inventory/android-display/foldpf-6-fold-from-closed-base-while-override-print-state.txt"),
            3,
        ),
        (
            include_str!("../../testdata/display-inventory/android-display/foldpf-7-unfold-from-closed-base-while-override-state.txt"),
            include_str!(
                "../../testdata/display-inventory/android-display/foldpf-7-unfold-from-closed-base-while-override-print-state.txt"
            ),
            3,
        ),
        (
            include_str!("../../testdata/display-inventory/android-display/foldpf-8-after-reset-opened-base-state.txt"),
            include_str!("../../testdata/display-inventory/android-display/foldpf-8-after-reset-opened-base-print-state.txt"),
            2,
        ),
    ];
    for (n, (state, print_state, want)) in steps.into_iter().enumerate() {
        assert_eq!(parse_committed_state_id(state), Some(want), "state, step {}", n + 1);
        assert_eq!(parse_committed_state_id(print_state), Some(want), "print-state, step {}", n + 1);
    }
}

#[test]
fn a_dying_device_state_service_reads_as_no_state() {
    for text in [
        include_str!("../../testdata/display-inventory/android-display/api37-fold-rear-display-broken-pipe.txt"),
        include_str!("../../testdata/display-inventory/android-display/api37-fold-restarting-device-state.txt"),
        "",
    ] {
        assert_eq!(parse_committed_state_id(text), None);
        assert_eq!(parse_state_report(text), StateReport::default());
    }
}

#[test]
fn ignores_logical_and_virtual_displays_without_physical_ids() {
    let info = format!(
        "{PHONE_INFO}\n    DisplayDeviceInfo{{\"External\", uniqueId=\"virtual:1234\", 1920 x 1080, touch EXTERNAL, type VIRTUAL}}"
    );
    assert!(!inventory(&info, "", PHONE_SF, PHONE_STATES).unwrap().is_multi());
}

#[test]
fn labels_a_physical_external_display_without_treating_it_as_a_cover() {
    let sf = format!("{PHONE_SF}Display 4619827259835644679 (HWC display 1): port=1 pnpId=DEL displayName=\"External\"\n");
    let info = format!(
        "{PHONE_INFO}    DisplayDeviceInfo{{\"External\", uniqueId=\"local:4619827259835644679\", 1920 x 1080, touch EXTERNAL, type EXTERNAL}}\n"
    );
    let i = inventory(&info, "", &sf, NO_STATES).unwrap();
    assert_eq!(
        i.panels,
        vec![panel(INNER, None, 1080, 2400, Role::Unknown), panel(4619827259835644679, None, 1920, 1080, Role::External),]
    );
}

#[test]
fn parses_api_36_colon_separators_and_punctuation_inside_display_names() {
    let sf = "Display 4619827259835644672 (HWC display 0): port=0 pnpId=GOO displayName=\"Inner\"\nDisplay 4619827551948147201 (HWC display 1): port=1 pnpId=GOO displayName=\"Cover\"\n";
    let info = [
        r#"DisplayDeviceInfo{"Inner, Fold: OLED": uniqueId="local:4619827259835644672", 2076 x 2152, density 420, touch INTERNAL, type INTERNAL, FLAG_DEFAULT_DISPLAY}"#,
        r#"DisplayDeviceInfo{"Cover, Outer: OLED", uniqueId="local:4619827551948147201", 1080 x 2364, density 420, touch INTERNAL, type INTERNAL, FLAG_DEFAULT_DISPLAY}"#,
    ]
    .join("\n");
    let i = inventory(&info, "", sf, NO_STATES).unwrap();
    assert_eq!(i.panels, vec![panel(INNER, None, 2076, 2152, Role::Inner), panel(COVER, None, 1080, 2364, Role::Cover),]);
}

const OVERLAY: &str = "    DisplayDeviceInfo{\"Overlay #1\": uniqueId=\"overlay:1\", 1080 x 1920, modeId 2, density 320, 320.0 x 320.0 dpi, touch NONE, rotation 0, type OVERLAY, state ON, FLAG_PRESENTATION}\n";

fn overlay_panel() -> Panel {
    Panel { key: "overlay:1".into(), physical_id: None, logical_id: None, size: size(1080, 1920), role: Role::Overlay }
}

#[test]
fn adds_an_overlay_display_to_a_phone_inventory_under_the_overlay_role() {
    let info = format!("{PHONE_INFO}{OVERLAY}");
    let i = inventory(&info, "", PHONE_SF, PHONE_STATES).unwrap();
    assert!(i.is_multi());
    assert_eq!(i.panels, vec![panel(INNER, None, 1080, 2400, Role::Unknown), overlay_panel()]);
}

#[test]
fn lists_overlays_after_physical_panels_without_changing_fold_roles() {
    let info = format!("{OVERLAY}{DUAL_INFO}");
    let i = inventory(&info, "", FOLD_SF, NO_STATES).unwrap();
    assert_eq!(i.panels, vec![panel(INNER, None, 2256, 2504, Role::Inner), panel(COVER, None, 1080, 2520, Role::Cover), overlay_panel(),]);
}

#[test]
fn an_overlay_without_a_readable_physical_panel_cannot_establish_an_inventory() {
    let info = format!("{OVERLAY}{OVERLAY}");
    assert!(inventory(&info, "", "", NO_STATES).is_err());
}

#[test]
fn ignores_an_overlay_uniqueid_whose_record_is_not_typed_overlay() {
    let info = format!("{PHONE_INFO}{}", OVERLAY.replace("type OVERLAY", "type VIRTUAL"));
    assert!(!inventory(&info, "", PHONE_SF, PHONE_STATES).unwrap().is_multi());
}

fn virtual_record(unique_id: &str) -> String {
    format!(
        "    DisplayDeviceInfo{{\"Presentation\": uniqueId=\"{unique_id}\", 1280 x 720, modeId 1, density 213, touch NONE, rotation 0, type VIRTUAL, owner com.example.app (uid 10123), state ON, FLAG_PRESENTATION}}\n"
    )
}

const APP_VIRTUAL: &str = "virtual:com.example.app,10123,Presentation,0";

#[test]
fn adds_an_app_created_virtual_display_under_the_virtual_role_after_overlays() {
    let info = format!("{PHONE_INFO}{}{OVERLAY}", virtual_record(APP_VIRTUAL));
    let i = inventory(&info, "", PHONE_SF, PHONE_STATES).unwrap();
    assert_eq!(i.panels.len(), 3);
    assert_eq!(i.panels[1], overlay_panel());
    assert_eq!(
        i.panels[2],
        Panel {
            key: "virtual:com.example.app:Presentation".into(),
            physical_id: None,
            logical_id: None,
            size: size(1280, 720),
            role: Role::Virtual,
        }
    );
}

#[test]
fn leaves_own_virtual_displays_out_so_recording_does_not_change_the_inventory() {
    for unique_id in [
        "virtual:com.android.shell,2000,automobile-mirror,0",
        "virtual:dev.jasonpearson.automobile.ctrlproxy,10200,mirror,0",
        "virtual:dev.jasonpearson.automobile,10200,mirror,0",
    ] {
        let info = format!("{PHONE_INFO}{}", virtual_record(unique_id));
        assert!(!inventory(&info, "", PHONE_SF, "").unwrap().is_multi(), "{unique_id}");
    }
    // A package that only starts with the same letters is somebody else's.
    let info = format!("{PHONE_INFO}{}", virtual_record("virtual:dev.jasonpearson.automobilex,1,m,0"));
    assert!(inventory(&info, "", PHONE_SF, "").unwrap().is_multi());
}

#[test]
fn keeps_a_virtual_key_stable_across_uid_and_index_changes() {
    let key = |unique_id: &str| {
        let info = format!("{PHONE_INFO}{}", virtual_record(unique_id));
        inventory(&info, "", PHONE_SF, "").unwrap().panels.pop().unwrap().key
    };
    assert_eq!(key("virtual:com.example.app,10123,Presentation,0"), key("virtual:com.example.app,10456,Presentation,3"));
}

#[test]
fn leaves_out_a_virtual_key_two_live_displays_share() {
    let info = format!("{PHONE_INFO}{}{}", virtual_record(APP_VIRTUAL), virtual_record("virtual:com.example.app,10123,Presentation,1"));
    assert!(!inventory(&info, "", PHONE_SF, "").unwrap().is_multi());
}

#[test]
fn a_virtual_display_without_a_readable_physical_panel_cannot_establish_an_inventory() {
    let info = format!("{}{OVERLAY}", virtual_record(APP_VIRTUAL));
    assert!(inventory(&info, "", "", "").is_err());
}

// Automotive (`AndroidDisplayInventory.automotive.test.ts`, #16741, #17970).

const CENTER: u64 = INNER;
const CLUSTER: u64 = COVER;
const CAR_INFO: &str = concat!(
    "  mDisplayDevices=[\n",
    "    DisplayDeviceInfo{\"Built-in Screen\": uniqueId=\"local:4619827259835644672\", 1024 x 768, density 160, touch INTERNAL, type INTERNAL, FLAG_DEFAULT_DISPLAY}\n",
    "    DisplayDeviceInfo{\"Built-in Screen\": uniqueId=\"local:4619827551948147201\", 528 x 792, density 160, touch INTERNAL, type INTERNAL}\n",
    "    DisplayDeviceInfo{\"ClusterOsDouble-VD\": uniqueId=\"virtual:com.android.car.cluster.osdouble:ClusterDisplay\", 528 x 692, density 160, touch NONE, type VIRTUAL}\n",
    "  ]",
);
const CAR: Options = Options { automotive: true };
const NO_STATES_LIST: &str = "Supported states: [\n]\n";

#[test]
fn an_automotive_display_set_yields_a_cluster_panel_and_no_postures() {
    let i = inventory_with(CAR_INFO, "", FOLD_SF, NO_STATES_LIST, CAR).unwrap();
    assert_eq!(
        i.panels,
        vec![
            panel(CENTER, None, 1024, 768, Role::Unknown),
            panel(CLUSTER, None, 528, 792, Role::Cluster),
            Panel {
                key: "virtual:com.android.car.cluster.osdouble:ClusterDisplay".into(),
                physical_id: None,
                logical_id: None,
                size: size(528, 692),
                role: Role::Virtual,
            },
        ]
    );
    assert!(i.postures.is_empty());
}

#[test]
fn the_same_displays_on_a_handheld_build_keep_the_fold_classification() {
    let i = inventory(CAR_INFO, "", FOLD_SF, NO_STATES_LIST).unwrap();
    assert_eq!(roles(&i), vec![Role::Inner, Role::Cover, Role::Virtual]);
    assert_eq!(i.postures, vec![Posture::Unknown]);
}

#[test]
fn equal_size_built_in_panels_on_a_car_keep_the_first_as_the_center_display() {
    let same = CAR_INFO.replace("528 x 792", "1024 x 768");
    let i = inventory_with(&same, "", FOLD_SF, NO_STATES_LIST, CAR).unwrap();
    assert_eq!(roles(&i), vec![Role::Unknown, Role::Cluster, Role::Virtual]);
}

#[test]
fn the_captured_aaos_center_display_takes_the_non_foldable_role_not_inner() {
    let dump = include_str!("../../testdata/display-inventory/android-display/aaos-multidisplay/dumpsys-display.txt");
    let get = include_str!("../../testdata/display-inventory/android-display/aaos-multidisplay/get-displays-default-only.txt");
    let i = inventory_with(dump, get, FOLD_SF, NO_STATES_LIST, CAR).unwrap();
    assert_eq!(i.panels[0], panel(CENTER, Some(0), 1024, 768, Role::Unknown));
    assert_eq!(i.panels[1], panel(CLUSTER, None, 400, 600, Role::Cluster));
    assert!(!roles(&i).contains(&Role::Inner));
    assert!(i.postures.is_empty());
    // The emulator's own multidisplay (#17606) is an app-created virtual display too.
    assert!(i.panels.iter().any(|p| p.key == "virtual:com.android.emulator.multidisplay:1234562"));
}

#[test]
fn a_foldable_keeps_its_inner_and_cover_roles() {
    let i = inventory(FOLD_OPEN_INFO, "", FOLD_SF, FOLD_STATES).unwrap();
    assert_eq!(roles(&i), vec![Role::Inner, Role::Cover]);
    assert!(i.postures.contains(&Posture::Opened));
}
