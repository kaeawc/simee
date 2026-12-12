//! An Android guest's rotations as `device` events (#1344): the turn's line, and a take on a
//! device whose display socket is a fake emulator that sends `EMUO` records.

#![allow(clippy::unwrap_used)]

use sim_core::rotation::Rotation;

use super::rotation::turn;

#[test]
fn a_turn_is_a_guest_rotate_event_in_degrees_and_no_turn_is_none() {
    assert!(turn(Rotation::Deg90, Rotation::Deg90, 5).is_none());
    let note = turn(Rotation::Deg0, Rotation::Deg270, 5).unwrap();
    assert_eq!((note.track, note.kind, note.src, note.t_ns, note.d_ns, note.ok), ("device", "rotate", "guest", 5, 0, None));
    assert_eq!(note.args, serde_json::json!({"rotation": 270, "from": 0}));
}

#[cfg(unix)]
mod on_a_display {
    use std::io::{BufRead, BufReader, Write};
    use std::path::PathBuf;
    use std::sync::mpsc::{Receiver, channel};
    use std::thread::JoinHandle;

    use sim_core::device::DeviceState;
    use sim_core::net::UnixListener;
    use sim_core::rotation::Rotation;
    use sim_core::stream::{FrameHeader, Record};

    use super::super::tests::CountingMedia;
    use super::super::*;
    use crate::stream::Target;

    /// A fake emulator's display socket: it sends where the guest is, then each turn it is told
    /// to (`Some`), ahead of a frame, as emu does to a client that sent `rotates`; told `None`, it
    /// quits with the connection open. Joining it says the lines it got and whether the client
    /// closed the connection.
    struct Emulator {
        avd: PathBuf,
        turns: std::sync::mpsc::Sender<Option<Rotation>>,
        server: Option<JoinHandle<(Vec<String>, bool)>>,
        /// The first emulator on an AVD owns its directory; a restarted one leaves it.
        _dir: Option<sim_core::scratch::Scratch>,
    }

    impl Emulator {
        fn new(at: Rotation) -> Emulator {
            // Short: a socket path must fit a unix socket address (104 bytes on macOS).
            let dir = sim_core::scratch::Scratch::short("sr-rot");
            let avd = dir.to_path_buf();
            std::fs::create_dir_all(avd.join("simee")).unwrap();
            Emulator::serve(avd, at, Some(dir))
        }

        /// The emulator on the same AVD after a restart, its guest at `at`: a new display socket.
        fn restarted(&self, at: Rotation) -> Emulator {
            let _ = std::fs::remove_file(sim_android::display::socket(&self.avd));
            Emulator::serve(self.avd.clone(), at, None)
        }

        fn serve(avd: PathBuf, at: Rotation, dir: Option<sim_core::scratch::Scratch>) -> Emulator {
            let listener = UnixListener::bind(sim_android::display::socket(&avd)).unwrap();
            let (turns, told): (_, Receiver<Option<Rotation>>) = channel();
            let server = std::thread::spawn(move || {
                let (mut conn, _) = listener.accept().unwrap();
                let mut lines = BufReader::new(conn.try_clone().unwrap()).lines();
                let got: Vec<String> = (0..3).map(|_| lines.next().unwrap().unwrap()).collect();
                let send = |conn: &mut sim_core::net::UnixStream, r: Rotation, n: u64| {
                    let h = FrameHeader { width: 1, height: 2, device_width: 16, device_height: 32, frame: n, len: 8 };
                    let msg = [Record::Rotation(r).encode().to_vec(), h.encode().to_vec(), vec![0; 8]].concat();
                    conn.write_all(&msg).unwrap();
                };
                send(&mut conn, at, 1);
                for (n, r) in told.iter().enumerate() {
                    let Some(r) = r else { return (got, false) };
                    send(&mut conn, r, n as u64 + 2);
                }
                // The watch closes the connection when the device isn't recorded any more.
                (got, lines.next().is_none())
            });
            Emulator { avd, turns, server: Some(server), _dir: dir }
        }

        fn devices(&self) -> impl FnMut(&Value, bool) -> Result<Target, String> + use<> {
            let avd = self.avd.clone();
            move |_, _| {
                Ok(Target {
                    platform: Platform::Android,
                    udid: "pixel".into(),
                    name: "pixel".into(),
                    state: DeviceState::Booted,
                    avd_dir: Some(avd.clone()),
                    screen: Some((96, 160)),
                    set: None,
                })
            }
        }

        /// Stops sending turns and waits for the client to close.
        fn join(mut self) -> (Vec<String>, bool) {
            let (tx, _) = channel();
            drop(std::mem::replace(&mut self.turns, tx));
            self.server.take().unwrap().join().unwrap()
        }

        /// Waits for a server told `None` to quit, keeping the AVD.
        fn join_quit(&mut self) -> (Vec<String>, bool) {
            self.server.take().unwrap().join().unwrap()
        }
    }

    fn recorders(root: &std::path::Path) -> Arc<Recorders> {
        let none = |_: &Value, _: bool| -> Result<Target, String> { Err("no lookup".into()) };
        Recorders::new(
            root.join("recordings"),
            Arc::new(crate::stream::SystemClock),
            Arc::new(CountingMedia::default()),
            Arc::new(Hubs::new()),
            Arc::new(none),
        )
    }

    fn events(rec: &Recorders, id: &str) -> Vec<Value> {
        let dir = rec.store.dir("pixel", id).unwrap();
        let text = std::fs::read_to_string(dir.join("events.jsonl")).unwrap_or_default();
        text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_take_records_each_guest_turn_after_the_baseline_and_lets_the_display_go_at_its_stop() {
        let root = sim_core::scratch::Scratch::new("simee-record-rot");
        let rec = recorders(&root);
        let emu = Emulator::new(Rotation::Deg90);
        let mut devices = emu.devices();
        let id = rec.call("record_start", &json!({"device": "pixel"}), &mut devices).unwrap()["id"].as_str().unwrap().to_owned();
        assert!(rec.watches_rotations("pixel"));
        emu.turns.send(Some(Rotation::Deg180)).unwrap();
        emu.turns.send(Some(Rotation::Deg0)).unwrap();
        let take = rec.take(&id).unwrap();
        wait_until("two turns", || {
            take.flush_events();
            events(&rec, &id).len() >= 2
        });
        rec.call("record_stop", &json!({"id": id}), &mut devices).unwrap();
        assert!(!rec.watches_rotations("pixel"), "nothing records it: the watch went");
        let (lines, closed) = emu.join();
        assert_eq!(lines, ["rotates", "fps 10", "hello 16"]);
        assert!(closed, "the display connection closed with the watch");
        let rows = events(&rec, &id);
        let seen: Vec<(&str, &str, &str, &Value)> = rows
            .iter()
            .map(|r| (r["track"].as_str().unwrap(), r["type"].as_str().unwrap(), r["src"].as_str().unwrap(), &r["args"]))
            .collect();
        let (a, b) = (json!({"rotation": 180, "from": 90}), json!({"rotation": 0, "from": 180}));
        assert_eq!(seen, [("device", "rotate", "guest", &a), ("device", "rotate", "guest", &b)], "the baseline isn't an event");
        assert!(rows.iter().all(|r| r.get("d").is_none() && r.get("ok").is_none()), "{rows:?}");
    }

    /// A turn's `t` is when emu's record reached this process on the host's monotonic clock, on
    /// the recording's time: between a reading taken before the fake emulator sends it and one
    /// taken once its line is written, so no wait in between can make it fail.
    #[test]
    fn a_guest_turn_is_stamped_when_its_record_arrives_on_the_recording_clock() {
        let root = sim_core::scratch::Scratch::new("simee-record-rot-time");
        let rec = recorders(&root);
        let emu = Emulator::new(Rotation::Deg0);
        let mut devices = emu.devices();
        let id = rec.call("record_start", &json!({"device": "pixel"}), &mut devices).unwrap()["id"].as_str().unwrap().to_owned();
        let origin = rec.read(&id).unwrap().1.clock.origin_mono_ns;
        let mut spans = Vec::new();
        for (n, r) in [Rotation::Deg90, Rotation::Deg180].into_iter().enumerate() {
            let before = sim_hostclock::mono_ns();
            emu.turns.send(Some(r)).unwrap();
            let take = rec.take(&id).unwrap();
            wait_until("the turn's line", || {
                take.flush_events();
                events(&rec, &id).len() > n
            });
            spans.push((before, sim_hostclock::mono_ns()));
        }
        rec.call("record_stop", &json!({"id": id}), &mut devices).unwrap();
        emu.join();
        let rows = events(&rec, &id);
        assert_eq!(rows.len(), 2, "{rows:?}");
        for (row, (before, after)) in rows.iter().zip(spans) {
            assert_eq!((&row["track"], &row["type"], &row["src"]), (&json!("device"), &json!("rotate"), &json!("guest")));
            let t = row["t"].as_u64().unwrap();
            assert!(t >= before - origin && t <= after - origin, "t {t} is outside [{}, {}]", before - origin, after - origin);
        }
        assert_eq!(rows[1]["args"], json!({"rotation": 180, "from": 90}));
    }

    /// #1524: an emulator that restarts mid-recording ends the watch; the next take on the device
    /// watches the restarted emulator instead of keeping the dead watch.
    #[test]
    fn a_take_after_the_emulator_restarts_watches_the_new_display() {
        let root = sim_core::scratch::Scratch::new("simee-record-rot-restart");
        let rec = recorders(&root);
        let mut emu = Emulator::new(Rotation::Deg0);
        let mut devices = emu.devices();
        let first = rec.call("record_start", &json!({"device": "pixel"}), &mut devices).unwrap()["id"].as_str().unwrap().to_owned();
        assert_eq!(rec.rotation_watch_running("pixel"), Some(true));
        emu.turns.send(None).unwrap();
        let (lines, closed) = emu.join_quit();
        assert_eq!((lines.len(), closed), (3, false), "the emulator quit, the watch didn't close it");
        wait_until("the watch to see the emulator go", || rec.rotation_watch_running("pixel") == Some(false));
        let back = emu.restarted(Rotation::Deg90);
        let second = rec.call("record_start", &json!({"device": "pixel"}), &mut devices).unwrap()["id"].as_str().unwrap().to_owned();
        assert_eq!(rec.rotation_watch_running("pixel"), Some(true), "re-armed on the restarted emulator");
        back.turns.send(Some(Rotation::Deg180)).unwrap();
        let take = rec.take(&second).unwrap();
        wait_until("the turn on the restarted emulator", || {
            take.flush_events();
            !events(&rec, &second).is_empty()
        });
        let turn = &events(&rec, &second)[0];
        assert_eq!((&turn["src"], &turn["args"]), (&json!("guest"), &json!({"rotation": 180, "from": 90})), "from its own baseline");
        rec.call("record_stop", &json!({"id": first}), &mut devices).unwrap();
        assert!(rec.watches_rotations("pixel"), "a take still records it");
        rec.call("record_stop", &json!({"id": second}), &mut devices).unwrap();
        assert!(!rec.watches_rotations("pixel"));
        assert!(back.join().1, "the new watch closed its connection");
        drop(emu);
    }

    #[test]
    fn a_device_without_a_display_still_records_and_an_ios_device_is_never_watched() {
        let root = sim_core::scratch::Scratch::new("simee-record-rot-none");
        let rec = recorders(&root);
        let gone = PathBuf::from("/nonexistent-avd");
        let mut devices = |p: &Value, _: bool| -> Result<Target, String> {
            let ios = p["device"] == "iphone";
            Ok(Target {
                platform: if ios { Platform::Ios } else { Platform::Android },
                udid: p["device"].as_str().unwrap().into(),
                name: "x".into(),
                state: DeviceState::Booted,
                avd_dir: (!ios).then(|| gone.clone()),
                screen: Some((96, 160)),
                set: None,
            })
        };
        let started = rec.call("record_start", &json!({"device": "pixel"}), &mut devices).unwrap();
        assert!(!rec.watches_rotations("pixel"), "no display socket: no watch, the take goes on");
        rec.call("record_stop", &json!({"id": started["id"]}), &mut devices).unwrap();
        if cfg!(target_os = "macos") {
            let started = rec.call("record_start", &json!({"device": "iphone"}), &mut devices).unwrap();
            assert!(!rec.watches_rotations("iphone"));
            rec.call("record_stop", &json!({"id": started["id"]}), &mut devices).unwrap();
        }
    }
}
