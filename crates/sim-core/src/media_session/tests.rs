use super::*;

// Byte-for-byte `adb shell dumpsys media_session` captures, with the player the AutoMobile
// repository's tv-fixture app; testdata/media_session/README.md has the capture table.
const PLAYING_API34: &str = include_str!("../../testdata/media_session/dumpsys-media-session-playing-phone-api34.txt");
const IDLE_API34: &str = include_str!("../../testdata/media_session/dumpsys-media-session-idle-phone-api34.txt");
const PAUSED_API34: &str = include_str!("../../testdata/media_session/dumpsys-media-session-paused-phone-api34.txt");
const PLAYING_API30: &str = include_str!("../../testdata/media_session/dumpsys-media-session-playing-phone-api30.txt");
const IDLE_API30: &str = include_str!("../../testdata/media_session/dumpsys-media-session-idle-phone-api30.txt");
const PAUSED_API33: &str = include_str!("../../testdata/media_session/dumpsys-media-session-paused-phone-api33.txt");
const PLAYING_TV: &str = include_str!("../../testdata/media_session/dumpsys-media-session-playing-tv-api36.txt");
const PLAYING_CAR: &str = include_str!("../../testdata/media_session/dumpsys-media-session-playing-automotive-api34.txt");
const IDLE_API35: &str = include_str!("../../testdata/media_session/dumpsys-media-session-idle-phone-api35.txt");
const IDLE_API37: &str = include_str!("../../testdata/media_session/dumpsys-media-session-idle-phone-api37.txt");
const IDLE_WATCH: &str = include_str!("../../testdata/media_session/dumpsys-media-session-idle-watch-api37.txt");
const PAUSED_TV: &str = include_str!("../../testdata/media_session/dumpsys-media-session-paused-tv-api36.txt");
const PAUSED_API35: &str = include_str!("../../testdata/media_session/dumpsys-media-session-paused-phone-api35.txt");
const PAUSED_API30: &str = include_str!("../../testdata/media_session/dumpsys-media-session-paused-phone-api30.txt");
const PAUSED_CAR: &str = include_str!("../../testdata/media_session/dumpsys-media-session-paused-automotive-api34.txt");
const IDLE_TV: &str = include_str!("../../testdata/media_session/dumpsys-media-session-idle-tv-api36.txt");
const IDLE_CAR: &str = include_str!("../../testdata/media_session/dumpsys-media-session-idle-automotive-api34.txt");
const IDLE_API33: &str = include_str!("../../testdata/media_session/dumpsys-media-session-idle-phone-api33.txt");

const PACKAGE: &str = "dev.jasonpearson.automobile.tvfixture";
const TAG: &str = "AutoMobileTvFixture";
const PLAYER_ACTIONS: [&str; 8] = ["stop", "pause", "play", "rewind", "skip_to_previous", "skip_to_next", "fast_forward", "play_pause"];

fn player() -> Identity {
    Identity { package: PACKAGE.into(), tag: TAG.into(), user_id: 0 }
}

fn metadata() -> Metadata {
    Metadata {
        title: Some("Opening Titles".into()),
        description: Some("Opening Titles, null, null".into()),
        size: Some(3),
        ..Metadata::default()
    }
}

fn player_in(dump: &Dump) -> &Session {
    dump.find(&player()).expect("the player's session")
}

#[test]
fn api34_names_the_state_and_lists_the_player_among_system_sessions() {
    let dump = parse(PLAYING_API34);
    assert_eq!(dump.media_button_session, None);
    let packages: Vec<&str> = dump.sessions.iter().map(|s| s.identity.package.as_str()).collect();
    assert_eq!(
        packages,
        [
            "com.android.server.telecom",
            PACKAGE,
            "com.google.android.bluetooth",
            "com.google.android.bluetooth",
            "com.google.android.bluetooth",
            "com.google.android.bluetooth",
        ]
    );
    assert_eq!(
        dump.sessions[1],
        Session {
            identity: player(),
            active: true,
            state: PlaybackState::Playing,
            state_code: Some(3),
            position_ms: Some(0),
            position_updated_at_ms: Some(2_058_612),
            speed: Some(0.0),
            actions: PLAYER_ACTIONS.to_vec(),
            metadata: Some(metadata()),
            is_media_button_session: false,
        }
    );
}

#[test]
fn api34_bluetooth_session_in_error_has_the_state_and_no_actions() {
    let dump = parse(IDLE_API34);
    let session = &dump.sessions[1];
    assert_eq!(session.identity.package, "com.google.android.bluetooth");
    assert_eq!(session.identity.tag, "BluetoothMediaBrowserService");
    assert!(!session.active);
    assert_eq!(session.state, PlaybackState::Error);
    assert_eq!(session.state_code, Some(7));
    assert_eq!(session.position_updated_at_ms, Some(58_253));
    assert!(session.actions.is_empty());
}

#[test]
fn api34_pause_key_dump_reads_paused_at_speed_zero() {
    let dump = parse(PAUSED_API34);
    let session = player_in(&dump);
    assert_eq!(session.state, PlaybackState::Paused);
    assert_eq!(session.state_code, Some(2));
    assert_eq!(session.position_updated_at_ms, Some(2_060_728));
    assert_eq!(session.speed, Some(0.0));
    assert_eq!(session.metadata, Some(metadata()));
}

#[test]
fn idle_dump_has_only_inactive_system_sessions() {
    let dump = parse(IDLE_API34);
    assert_eq!(dump.media_button_session, None);
    assert!(dump.find(&player()).is_none());
    assert!(dump.sessions.iter().all(|s| !s.active));
}

#[test]
fn api30_bare_numeric_codes() {
    let dump = parse(PLAYING_API30);
    assert_eq!(dump.media_button_session, None);
    assert_eq!(
        *player_in(&dump),
        Session {
            identity: player(),
            active: true,
            state: PlaybackState::Playing,
            state_code: Some(3),
            position_ms: Some(0),
            position_updated_at_ms: Some(144_051),
            speed: Some(0.0),
            actions: PLAYER_ACTIONS.to_vec(),
            metadata: Some(metadata()),
            is_media_button_session: false,
        }
    );
}

#[test]
fn api30_youtube_sessions_report_numeric_state_zero_as_none() {
    let dump = parse(IDLE_API30);
    let youtube: Vec<_> = dump
        .sessions
        .iter()
        .filter(|s| {
            let p = &s.identity.package;
            p.starts_with("com.google.android.youtube") || p.starts_with("com.google.android.apps.youtube")
        })
        .map(|s| (s.state, s.state_code, s.speed))
        .collect();
    assert_eq!(youtube, [(PlaybackState::None, Some(0), Some(1.0)), (PlaybackState::None, Some(0), Some(1.0)),]);
}

#[test]
fn api33_paused_player_with_numeric_state_two() {
    let dump = parse(PAUSED_API33);
    let last = dump.sessions.last().expect("a session");
    assert_eq!(last.identity, player());
    assert_eq!(last.state, PlaybackState::Paused);
    assert_eq!(last.state_code, Some(2));
    assert_eq!(last.position_updated_at_ms, Some(277_755));
}

#[test]
fn tv_lists_only_the_player_and_automotive_adds_its_local_player() {
    let tv = parse(PLAYING_TV);
    let rows: Vec<_> = tv.sessions.iter().map(|s| (s.identity.package.as_str(), s.state)).collect();
    assert_eq!(rows, [(PACKAGE, PlaybackState::Playing)]);

    let car = parse(PLAYING_CAR);
    assert!(car.sessions.iter().any(|s| s.identity.package == "com.android.car.media.localmediaplayer"));
    // The head unit runs the player as the secondary user.
    let in_car = car.sessions.iter().find(|s| s.identity.package == PACKAGE);
    assert_eq!(in_car.map(|s| (s.identity.user_id, s.state)), Some((10, PlaybackState::Playing)));
}

#[test]
fn every_capture_parses_and_none_names_a_media_button_session() {
    for (name, text) in [
        ("idle api30", IDLE_API30),
        ("idle api33", IDLE_API33),
        ("idle api34", IDLE_API34),
        ("idle api35", IDLE_API35),
        ("idle api37", IDLE_API37),
        ("idle watch", IDLE_WATCH),
        ("idle tv", IDLE_TV),
        ("idle car", IDLE_CAR),
        ("paused api30", PAUSED_API30),
        ("paused api33", PAUSED_API33),
        ("paused api34", PAUSED_API34),
        ("paused api35", PAUSED_API35),
        ("paused tv", PAUSED_TV),
        ("paused car", PAUSED_CAR),
        ("playing api30", PLAYING_API30),
        ("playing api34", PLAYING_API34),
        ("playing tv", PLAYING_TV),
        ("playing car", PLAYING_CAR),
    ] {
        let dump = parse(text);
        // A TV image with no app playing lists no session at all.
        assert!(name == "idle tv" || !dump.sessions.is_empty(), "{name}");
        assert_eq!(dump.media_button_session, None, "{name}");
        let player = dump.sessions.iter().find(|s| s.identity.package == PACKAGE);
        if name.starts_with("idle") {
            assert!(player.is_none(), "{name}");
        } else {
            let want = if name.starts_with("playing") { PlaybackState::Playing } else { PlaybackState::Paused };
            assert_eq!(player.map(|s| s.state), Some(want), "{name}");
        }
    }
}

#[test]
fn media_button_session_line_names_the_session_it_marks() {
    let text = PLAYING_API34.replace("Media button session is null", &format!("Media button session is {PACKAGE}/{TAG} (userId=0)"));
    let dump = parse(&text);
    assert_eq!(dump.media_button_session, Some(player()));
    let marked: Vec<_> = dump.sessions.iter().filter(|s| s.is_media_button_session).collect();
    assert_eq!(marked.len(), 1);
    assert_eq!(marked[0].identity, player());
}

#[test]
fn session_with_no_playback_state_or_metadata() {
    let dump = parse(
        "  Media button session is null\n\
         \x20 Sessions Stack - have 1 sessions:\n\
         \x20   Tag With Spaces dev.example.app/Tag With Spaces (userId=10)\n\
         \x20     ownerPid=1, ownerUid=1010001, userId=10\n\
         \x20     package=dev.example.app\n\
         \x20     active=false\n\
         \x20     state=null\n\
         \x20     metadata: null\n",
    );
    assert_eq!(
        dump.sessions,
        [Session {
            identity: Identity { package: "dev.example.app".into(), tag: "Tag With Spaces".into(), user_id: 10 },
            active: false,
            state: PlaybackState::None,
            state_code: None,
            position_ms: None,
            position_updated_at_ms: None,
            speed: None,
            actions: Vec::new(),
            metadata: None,
            is_media_button_session: false,
        }]
    );
}

#[test]
fn comma_in_a_title_keeps_only_the_raw_description() {
    let dump = parse(
        "    S dev.example.app/S (userId=0)\n\
         \x20     ownerPid=1, ownerUid=10001, userId=0\n\
         \x20     metadata: size=3, description=Hurry Up, We Are Dreaming, Artist, Album\n",
    );
    assert_eq!(
        dump.sessions[0].metadata,
        Some(Metadata { description: Some("Hurry Up, We Are Dreaming, Artist, Album".into()), size: Some(3), ..Metadata::default() })
    );
}

#[test]
fn unrecognized_output_yields_no_sessions() {
    assert_eq!(parse("Can't find service: media_session"), Dump { sessions: Vec::new(), media_button_session: None });
}

#[test]
fn action_bits_include_bits_above_2_pow_31() {
    assert!(decode_playback_actions(0).is_empty());
    assert_eq!(decode_playback_actions((1 << 22) + 1), ["stop", "set_playback_speed"]);
    assert_eq!(decode_playback_actions((1 << 40) + 4), ["play"]);
    assert_eq!(decode_playback_actions(1 << 31), Vec::<&str>::new());
}

#[test]
fn state_codes_map_and_unknown_codes_say_so() {
    assert_eq!(playback_state_for_code(0), PlaybackState::None);
    assert_eq!(playback_state_for_code(6), PlaybackState::Buffering);
    assert_eq!(playback_state_for_code(11), PlaybackState::SkippingToQueueItem);
    assert_eq!(playback_state_for_code(42), PlaybackState::Unknown);
    assert_eq!(playback_state_for_code(-1), PlaybackState::Unknown);
}

#[test]
fn state_and_key_names_serialize_as_the_wire_names() {
    assert_eq!(serde_json::to_string(&PlaybackState::SkippingToQueueItem).expect("serializes"), "\"skipping_to_queue_item\"");
    for key in DispatchKey::ALL {
        assert_eq!(serde_json::to_string(&key).expect("serializes"), format!("\"{}\"", key.name()));
    }
}

fn after_with(state: &str) -> Dump {
    let code = match state {
        "playing" => "PLAYING(3)",
        "paused" => "PAUSED(2)",
        "stopped" => "STOPPED(1)",
        _ => "BUFFERING(6)",
    };
    let text = PLAYING_API34.replace("PLAYING(3)", code);
    parse(&text)
}

#[test]
fn dispatch_that_changed_state_names_the_key_that_undoes_it() {
    let handler = player();
    for (before, previous, restore) in [
        ("playing", PlaybackState::Playing, DispatchKey::Play),
        ("paused", PlaybackState::Paused, DispatchKey::Pause),
        ("stopped", PlaybackState::Stopped, DispatchKey::Stop),
    ] {
        let after = after_with("buffering");
        let outcome = dispatch_outcome(DispatchKey::PlayPause, Some(&handler), Some(previous), &after);
        assert!(outcome.state_changed, "{before}");
        assert_eq!(outcome.state, Some(PlaybackState::Buffering));
        assert_eq!(outcome.restore, Some(restore), "{before}");
    }
}

#[test]
fn dispatch_that_changed_nothing_has_no_undo_key() {
    let handler = player();
    let outcome = dispatch_outcome(DispatchKey::Play, Some(&handler), Some(PlaybackState::Playing), &after_with("playing"));
    assert!(!outcome.state_changed);
    assert_eq!(outcome.restore, None);
}

#[test]
fn next_and_previous_never_get_an_undo_key() {
    let handler = player();
    for key in [DispatchKey::Next, DispatchKey::Previous] {
        let outcome = dispatch_outcome(key, Some(&handler), Some(PlaybackState::Playing), &after_with("buffering"));
        assert!(outcome.state_changed);
        assert_eq!(outcome.restore, None);
    }
}

#[test]
fn dispatch_with_no_handler_or_no_previous_state_reports_no_change() {
    let after = after_with("paused");
    let none = dispatch_outcome(DispatchKey::Pause, None, None, &after);
    assert_eq!(none.handled_by, None);
    assert_eq!(none.state, None);
    assert!(!none.state_changed);
    assert_eq!(none.restore, None);

    // A state that has no key to restore it (buffering) gives none even when it changed.
    let handler = player();
    let outcome = dispatch_outcome(DispatchKey::Play, Some(&handler), Some(PlaybackState::Buffering), &after);
    assert!(outcome.state_changed);
    assert_eq!(outcome.restore, None);

    // The session left the dump: its state reads as gone, which is a change.
    let gone = dispatch_outcome(DispatchKey::Stop, Some(&handler), Some(PlaybackState::Playing), &parse(IDLE_API34));
    assert_eq!(gone.state, None);
    assert!(gone.state_changed);
    assert_eq!(gone.restore, Some(DispatchKey::Play));
}

#[test]
fn command_unavailable_markers() {
    assert!(command_unavailable("cmd: No shell command implementation."));
    assert!(command_unavailable("Can't find service: media_session"));
    assert!(command_unavailable("Unknown command: dispatch"));
    assert!(!command_unavailable(""));
}
