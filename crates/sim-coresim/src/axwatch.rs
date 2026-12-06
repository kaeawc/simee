//! iOS watch (#2119): reads the screen again when something may have changed it, and yields each
//! change with what caused it.
//!
//! The triggers are the helper's trigger stream ([`AxServer::triggers`]: the accessibility
//! notifications of spike S2, 1021 only for apps on screen) and simee's own calls on the device,
//! poked into `sim_core::a11y::watch::pokes` by the dispatcher and by front ends. The debounce,
//! the settle rule and the cause merging are `sim_core::a11y::watch`'s; this is the loop around
//! them: wait for a trigger, wait until the debounce says the read is due (by default until the
//! triggers have been quiet; when the device's automation mode is already on, the helper's settle
//! actions stand in for the quiet wait), settle, read, hash, and yield a [`Change`] when the screen
//! differs from the last one yielded. A static screen gets no read at all: there is no idle poll.

use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use sim_core::a11y::ios_ax::Observation;
use sim_core::a11y::watch::pokes::{self, Event};
use sim_core::a11y::watch::{Causes, Debounce, Outcome, Settle, Settled, Timings, observation_hashes};

use crate::axserver::{AxServer, Triggers};
use crate::{Device, Error, Result};

/// How long the settle actions may wait for the apps' answers.
const SETTLE_WITHIN: Duration = Duration::from_millis(1000);

/// One change to the screen.
#[derive(Clone, Debug)]
pub struct Change {
    /// The screen after the change.
    pub observation: Observation,
    /// What led to the read that found it, each once with its count.
    pub causes: Causes,
    /// Whether more than bounds changed (false: something moved, an animation's frame).
    pub structural: bool,
    /// How the read was let settle: `quiet`, or `actions` (automation mode was on).
    pub settle: Settle,
    /// The settle actions' answers, when they ran.
    pub settled: Option<Settled>,
    /// When the read that found it started and ended.
    pub read_started: Instant,
    pub read_ended: Instant,
}

/// A watch on one device's screen.
pub struct Watch {
    // Dropped before `server` (fields drop in order): the stream closes before the helper stops.
    _triggers: Triggers,
    server: AxServer,
    rx: mpsc::Receiver<Event>,
    _poked: Option<pokes::Subscription>,
    debounce: Debounce,
    settle: Settle,
    current: Observation,
    ended: Option<String>,
    reads: u64,
}

impl Watch {
    /// Starts the helper (`program`, the built `AXSERVER_SOURCE`) on `device`, opens its trigger
    /// stream, takes simee's own pokes for the device, and reads the screen once: the base the
    /// first change is found against.
    pub fn start(device: &Device, program: &Path) -> Result<Self> {
        Self::over(AxServer::start(device, program)?, Timings::default())
    }

    /// The watch over an already started helper, with these timings.
    pub fn over(mut server: AxServer, timings: Timings) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let poked = server.udid().map(|udid| pokes::subscribe(udid, tx.clone()));
        let (triggers, automation) = server.triggers(tx)?;
        let mut debounce = Debounce::new(timings);
        let started = Instant::now();
        let current = server.observe()?;
        let (structural, full) = observation_hashes(&current);
        debounce.base(started, structural, full);
        let settle = if automation { Settle::Actions } else { Settle::Quiet };
        Ok(Self { server, rx, _triggers: triggers, _poked: poked, debounce, settle, current, ended: None, reads: 1 })
    }

    /// The screen as of the last change (or the first read).
    pub fn current(&self) -> &Observation {
        &self.current
    }

    /// How many reads the watch has made, the first included (an idle screen's cost).
    pub fn reads(&self) -> u64 {
        self.reads
    }

    /// How reads are let settle now: [`Settle::Actions`] while the device's automation mode is on.
    pub fn settle_mode(&self) -> Settle {
        self.settle
    }

    /// The next change, or `None` when none came before `until`. An error ends the watch (the
    /// helper or its trigger stream is gone); start a new one.
    pub fn next(&mut self, until: Instant) -> Result<Option<Change>> {
        loop {
            if let Some(why) = &self.ended {
                return Err(Error::Service { op: "watch", message: format!("the trigger stream ended: {why}") });
            }
            while let Ok(event) = self.rx.try_recv() {
                self.take(event);
            }
            let now = Instant::now();
            let due = self.debounce.due(self.settle);
            if due.is_some_and(|at| at <= now) {
                if let Some(change) = self.read()? {
                    return Ok(Some(change));
                }
                continue;
            }
            if now >= until {
                return Ok(None);
            }
            let wake = due.map_or(until, |at| at.min(until));
            match self.rx.recv_timeout(wake.saturating_duration_since(now)) {
                Ok(event) => self.take(event),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => self.ended = Some("its channel closed".into()),
            }
        }
    }

    fn take(&mut self, event: Event) {
        match event {
            Event::Trigger(cause) => self.debounce.trigger(Instant::now(), cause),
            Event::Ended(why) => self.ended = Some(why),
        }
    }

    /// Settles, reads and compares; the change, if the screen differs.
    fn read(&mut self) -> Result<Option<Change>> {
        let read_started = Instant::now();
        self.debounce.begin_read(read_started);
        let settle = self.settle;
        // Asked every time: the helper answers at once when automation mode is off, and says
        // whether it has been turned on (or off) since.
        let settled = self.server.settle(SETTLE_WITHIN)?;
        self.settle = if settled.automation { Settle::Actions } else { Settle::Quiet };
        let observation = self.server.observe()?;
        self.reads += 1;
        let read_ended = Instant::now();
        let (structural, full) = observation_hashes(&observation);
        let (outcome, causes) = self.debounce.end_read(read_ended, structural, full);
        let Outcome::Changed { structural } = outcome else { return Ok(None) };
        self.current = observation.clone();
        Ok(Some(Change {
            observation,
            causes,
            structural,
            settle,
            settled: settled.automation.then_some(settled),
            read_started,
            read_ended,
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use sim_core::a11y::ios_ax::{self, Screen};
    use sim_core::a11y::watch::Cause;

    use super::*;

    const IPHONE_17: Screen = Screen { scale: 3.0, width_px: 1206, height_px: 2622 };

    /// What the stand-in helper shows and has done.
    #[derive(Default)]
    struct Device {
        label: Mutex<String>,
        observes: AtomicUsize,
        settles: AtomicUsize,
    }

    fn read_frame(conn: &mut UnixStream) -> Option<serde_json::Value> {
        let mut header = [0u8; 4];
        conn.read_exact(&mut header).ok()?;
        let mut body = vec![0; ios_ax::frame_len(header).ok()?];
        conn.read_exact(&mut body).ok()?;
        serde_json::from_slice(&body).ok()
    }

    fn write_frame(conn: &mut UnixStream, body: &str) -> bool {
        conn.write_all(&ios_ax::encode_frame(body.as_bytes()).expect("frame")).is_ok()
    }

    /// A stand-in helper on its own threads: answers `observe` with one button labeled as `device`
    /// says, `settle` with automation off, and `watch` with the handshake and then each trigger
    /// sent on the returned channel.
    fn stand_in(udid: &str) -> (AxServer, Arc<Device>, mpsc::Sender<String>) {
        let socket = crate::axserver::socket_path().expect("path");
        let listener = UnixListener::bind(&socket).expect("bind");
        let (in_r, in_w) = std::io::pipe().expect("pipe");
        let (out_r, mut out_w) = std::io::pipe().expect("pipe");
        out_w.write_all(b"ready\n").expect("ready");
        let device = Arc::new(Device::default());
        *device.label.lock().expect("label") = "One".into();
        let (triggers_tx, triggers_rx) = mpsc::channel::<String>();
        let triggers_rx = Arc::new(Mutex::new(Some(triggers_rx)));
        let shown = Arc::clone(&device);
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut conn) = conn else { return };
                let shown = Arc::clone(&shown);
                let triggers_rx = Arc::clone(&triggers_rx);
                std::thread::spawn(move || {
                    while let Some(req) = read_frame(&mut conn) {
                        let reply = match req["op"].as_str() {
                            Some("watch") => {
                                write_frame(&mut conn, r#"{"t":"watching","automation":false}"#);
                                let rx = triggers_rx.lock().expect("rx").take().expect("one watch");
                                for t in rx {
                                    if !write_frame(&mut conn, &t) {
                                        return;
                                    }
                                }
                                return;
                            }
                            Some("settle") => {
                                shown.settles.fetch_add(1, Ordering::SeqCst);
                                r#"{"t":"settle","automation":false,"apps":0,"idle":0,"animations_done":0,"ms":0}"#.to_string()
                            }
                            _ => {
                                shown.observes.fetch_add(1, Ordering::SeqCst);
                                let label = shown.label.lock().expect("label").clone();
                                format!(
                                    r#"{{"t":"observe","v":1,"ms":1,"processes":[{{"pid":9,"bundle":"a.b","role":"app","tree":
                                    {{"class":"App","type":1,"children":[{{"class":"UIWindow","type":2,"frame":[0,0,402,874],"children":
                                    [{{"class":"B","type":9,"label":"{label}","frame":[10,20,30,40]}}]}}]}}}}]}}"#
                                )
                            }
                        };
                        if !write_frame(&mut conn, &reply) {
                            return;
                        }
                    }
                });
            }
        });
        // The helper "exits" when its stdin closes.
        std::thread::spawn(move || {
            let mut in_r = in_r;
            let mut rest = Vec::new();
            in_r.read_to_end(&mut rest).ok();
            drop(out_w);
        });
        let server = AxServer::from_parts(None, in_w, out_r, socket, Some(udid.to_string()), IPHONE_17).expect("connects");
        (server, device, triggers_tx)
    }

    fn fast() -> Timings {
        Timings {
            quick: Duration::from_millis(1),
            interval: Duration::from_millis(20),
            animation: Duration::from_millis(10),
            quiet: Duration::from_millis(30),
            quiet_cap: Duration::from_millis(200),
        }
    }

    fn label(o: &Observation) -> Option<&str> {
        o.windows.first()?.root.children.first()?.label.as_deref()
    }

    #[test]
    fn no_trigger_no_read() {
        let (server, device, _triggers) = stand_in("axwatch-test-idle");
        let mut watch = Watch::over(server, fast()).expect("watch");
        assert_eq!(watch.next(Instant::now() + Duration::from_millis(300)).expect("next").map(|c| c.causes), None);
        assert_eq!(device.observes.load(Ordering::SeqCst), 1, "only the base read");
        assert_eq!(watch.reads(), 1);
    }

    #[test]
    fn a_notification_that_changed_the_screen_yields_a_change_with_its_cause() {
        let (server, device, triggers) = stand_in("axwatch-test-note");
        let mut watch = Watch::over(server, fast()).expect("watch");
        assert_eq!(label(watch.current()), Some("One"));
        *device.label.lock().expect("label") = "Two".into();
        triggers.send(r#"{"t":"trigger","n":4002,"pid":9,"event":"TouchEventsCompleted"}"#.into()).expect("send");
        let change = watch.next(Instant::now() + Duration::from_secs(5)).expect("next").expect("a change");
        assert_eq!(label(&change.observation), Some("Two"));
        assert!(change.structural);
        assert_eq!(change.settle, Settle::Quiet);
        assert_eq!(change.causes.causes.len(), 1);
        assert_eq!(change.causes.causes[0].cause, Cause::accessibility(4002, Some("TouchEventsCompleted".into()), Some(9)));
        assert_eq!(device.settles.load(Ordering::SeqCst), 1, "asked whether automation is on");
        // A trigger that changed nothing yields nothing.
        triggers.send(r#"{"t":"trigger","n":1001,"pid":9}"#.into()).expect("send");
        assert!(watch.next(Instant::now() + Duration::from_millis(300)).expect("next").is_none());
        assert_eq!(device.observes.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn simees_own_input_is_a_trigger_and_triggers_merge() {
        let (server, device, triggers) = stand_in("axwatch-test-poke");
        let mut watch = Watch::over(server, fast()).expect("watch");
        *device.label.lock().expect("label") = "Two".into();
        pokes::poke("axwatch-test-poke", Cause::simee("tap"));
        pokes::poke("axwatch-test-other", Cause::simee("swipe"));
        triggers.send(r#"{"t":"trigger","n":4002,"pid":9,"event":"TouchEventsCompleted"}"#.into()).expect("send");
        pokes::poke("axwatch-test-poke", Cause::simee("tap"));
        let change = watch.next(Instant::now() + Duration::from_secs(5)).expect("next").expect("a change");
        let causes: Vec<(String, u32)> = change
            .causes
            .causes
            .iter()
            .map(|c| {
                let name = match &c.cause {
                    Cause::Simee { method } => method.clone(),
                    Cause::Accessibility { notification, .. } => notification.to_string(),
                };
                (name, c.count)
            })
            .collect();
        assert_eq!(causes, vec![("tap".to_string(), 2), ("4002".to_string(), 1)]);
        assert_eq!(device.observes.load(Ordering::SeqCst), 2, "one read for all three");
    }

    #[test]
    fn a_closed_trigger_stream_ends_the_watch() {
        let (server, _device, triggers) = stand_in("axwatch-test-end");
        let mut watch = Watch::over(server, fast()).expect("watch");
        drop(triggers);
        match watch.next(Instant::now() + Duration::from_secs(5)) {
            Err(Error::Service { op: "watch", message }) => assert!(message.contains("ended"), "{message}"),
            other => panic!("{:?}", other.map(|c| c.map(|c| c.causes))),
        }
    }
}
