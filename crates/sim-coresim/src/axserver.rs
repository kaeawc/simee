//! iOS observation (#2118): runs the in-device accessibility helper and asks it for the screen.
//!
//! The helper ([`AXSERVER_SOURCE`], built by the caller for the device's simulator SDK with
//! [`AXSERVER_ENTITLEMENTS`] linked into `__TEXT,__entitlements`, as the hinge relay is) reads
//! SpringBoard's tree and each on-screen app's the way XCTest does, and listens on a Unix socket at a
//! short host path. [`AxServer::start`] spawns it with [`Device::exec_piped`] (the `spawnWithPath:`
//! of [`Device::spawn`]) and connects; [`AxServer::observe`] sends one request and parses the
//! answer with `sim_core::a11y::ios_ax`; dropping the server closes the helper's stdin, and it
//! exits at EOF (it is killed if it hasn't within `END_WITHIN`). The framing and the parsing are
//! sim-core's; this is only the transport.
//!
//! A request whose answer doesn't arrive whole (a timeout, a refused length, a short read) breaks
//! the connection: the helper's late answer would otherwise be read as the next request's. The
//! stream is shut down and every later request fails; start a new server.
//!
//! The helper turns ApplicationAccessibility on for its first read when it is off, and turns it
//! back off when it exits at stdin's EOF; a device that already had it on keeps it on, unless it was
//! watched: [`AxServer::triggers`] and [`AxServer::settle`] make the helper create an AXObserver,
//! and a process that did turns ApplicationAccessibility and automation mode off when it exits.
//! `crate::axwatch` is the watch loop over them.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use sim_core::a11y::ios_ax::{self, Observation, Reply, Screen};
use sim_core::a11y::watch::{self, IosWatchMessage, Settled, pokes::Event};

use crate::{Device, Error, Result};

/// The in-device program's source and the entitlements it is linked with.
pub const AXSERVER_SOURCE: &str = include_str!("../native/axserver.m");
pub const AXSERVER_ENTITLEMENTS: &str = include_str!("../native/axserver.entitlements");

/// How long the helper may take to load its frameworks and listen.
const READY_WITHIN: Duration = Duration::from_secs(10);
/// How long a request may take to go out.
const WRITE_WITHIN: Duration = Duration::from_secs(5);
/// How long an answer may take beyond the helper's own retry wait: a first read after an app
/// launched took a few hundred milliseconds in the spikes, a web page's one more call each.
const ANSWER_SLACK: Duration = Duration::from_secs(30);
/// How long dropping the server waits for the helper to exit at EOF before killing it.
const END_WITHIN: Duration = Duration::from_secs(1);
/// `sockaddr_un.sun_path`'s size on Darwin, its terminating NUL included.
const SUN_PATH: usize = 104;

/// A running accessibility helper on one device.
pub struct AxServer {
    /// The helper's pid; `None` for a test's stand-in, which nothing may signal.
    pid: Option<i32>,
    /// The helper's stdin: dropping it is how the helper is stopped.
    stdin: Option<std::io::PipeWriter>,
    stream: UnixStream,
    socket: PathBuf,
    /// Closed when the helper's stdout reaches EOF (it has exited).
    exited: mpsc::Receiver<()>,
    /// The device's UDID, to find its SpringBoard per request (it may restart).
    udid: Option<String>,
    screen: Screen,
    wait_ms: u64,
    /// How long an answer may take beyond `wait_ms`.
    slack: Duration,
    /// Why the connection broke, once a request's answer didn't arrive whole.
    broken: Option<String>,
}

impl AxServer {
    /// Starts `program` (the built [`AXSERVER_SOURCE`]) on `device`, which must be booted, and
    /// connects to it. A helper that says a framework, class or symbol is missing is
    /// [`Error::Unavailable`].
    pub fn start(device: &Device, program: &Path) -> Result<Self> {
        let ty = device.device_type()?;
        if !(ty.screen_scale > 0.0 && ty.screen_width >= 1.0 && ty.screen_height >= 1.0) {
            return Err(Error::Unavailable(format!("{}: the device type gives no screen size and scale", ty.name)));
        }
        let screen =
            Screen { scale: ty.screen_scale, width_px: ty.screen_width.round() as u32, height_px: ty.screen_height.round() as u32 };
        let path = program.to_str().ok_or_else(|| Error::Invalid(format!("{}: not UTF-8", program.display())))?;
        let socket = socket_path()?;
        let arg = socket.to_str().ok_or_else(|| Error::Invalid(format!("{}: not UTF-8", socket.display())))?.to_string();
        let (pid, input, output) = device.exec_piped(path, &[arg], &[])?;
        Self::from_parts(Some(pid), input, output, socket, Some(device.udid()), screen)
    }

    /// The server around an already started helper: its pid, stdin and stdout, and the socket it
    /// was told to listen on. The seam `start` goes through, so a test drives a stand-in.
    pub(crate) fn from_parts(
        pid: Option<i32>,
        input: std::io::PipeWriter,
        output: impl Read + Send + 'static,
        socket: PathBuf,
        udid: Option<String>,
        screen: Screen,
    ) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let (exited_tx, exited) = mpsc::channel::<()>();
        std::thread::Builder::new()
            .name("axserver-out".into())
            .spawn(move || {
                // The first line says whether it listens; the rest is drained so the helper never
                // blocks on a full pipe. `exited_tx` drops at EOF.
                let mut reader = BufReader::new(output);
                let mut first = String::new();
                drop(tx.send(reader.read_line(&mut first).map(|_| first)));
                for _ in reader.lines() {}
                drop(exited_tx);
            })
            .map_err(|e| Error::Invalid(format!("thread: {e}")))?;
        let unready = |message: String| {
            if let Some(pid) = pid.filter(|&p| p > 0) {
                crate::procs::signal(pid, libc::SIGKILL).ok();
            }
            std::fs::remove_file(&socket).ok();
            Err(Error::Service { op: "accessibility helper", message })
        };
        match rx.recv_timeout(READY_WITHIN) {
            Ok(Ok(line)) if line.trim() == "ready" => {}
            Ok(Ok(line)) if line.trim_start().starts_with("unavailable:") => {
                let what = line.trim().trim_start_matches("unavailable:").trim().to_string();
                if let Some(pid) = pid.filter(|&p| p > 0) {
                    crate::procs::signal(pid, libc::SIGKILL).ok();
                }
                return Err(Error::Unavailable(format!("accessibility helper: {what}")));
            }
            Ok(Ok(line)) if line.is_empty() => return unready("the helper exited before it listened".into()),
            Ok(Ok(line)) => return unready(line.trim().to_string()),
            Ok(Err(e)) => return unready(format!("reading the helper: {e}")),
            Err(_) => return unready(format!("the helper wasn't listening in {}s", READY_WITHIN.as_secs())),
        }
        let stream = match UnixStream::connect(&socket) {
            Ok(s) => s,
            Err(e) => return unready(format!("connecting to {}: {e}", socket.display())),
        };
        stream.set_write_timeout(Some(WRITE_WITHIN)).ok();
        Ok(Self {
            pid,
            stdin: Some(input),
            stream,
            socket,
            exited,
            udid,
            screen,
            wait_ms: ios_ax::DEFAULT_WAIT_MS,
            slack: ANSWER_SLACK,
            broken: None,
        })
    }

    /// How long the helper keeps retrying a process whose accessibility server is still loading
    /// (default [`ios_ax::DEFAULT_WAIT_MS`]).
    pub fn set_wait(&mut self, wait: Duration) {
        self.wait_ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
    }

    /// The helper's pid inside the device.
    pub fn pid(&self) -> Option<i32> {
        self.pid
    }

    /// The device's UDID; `None` for a test's stand-in.
    pub fn udid(&self) -> Option<&str> {
        self.udid.as_deref()
    }

    /// Every window on screen with its tree: SpringBoard's (alerts included) and each on-screen
    /// app's (its keyboard included), web content hung under its host.
    pub fn observe(&mut self) -> Result<Observation> {
        let springboard = self.udid.as_deref().and_then(springboard_pid);
        match self.request(&ios_ax::observe_request(springboard, self.wait_ms))? {
            Reply::Observation(o) => Ok(o),
            Reply::Pong => Err(service("the helper answered pong to observe".into())),
        }
    }

    /// Whether the helper answers.
    pub fn ping(&mut self) -> Result<()> {
        match self.request(&ios_ax::ping_request())? {
            Reply::Pong => Ok(()),
            Reply::Observation(_) => Err(service("the helper answered an observation to ping".into())),
        }
    }

    /// Settles the screen before a read (owner decision C on #2119): when the device's automation
    /// mode is already on, the helper runs the run-loop-idle and animations-done actions on each
    /// app on screen and waits up to `wait` for their answers; otherwise it answers at once with
    /// `automation: false` and runs nothing. It never turns automation mode on.
    pub fn settle(&mut self, wait: Duration) -> Result<Settled> {
        let springboard = self.udid.as_deref().and_then(springboard_pid);
        let wait_ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
        let body = self.request_raw(&watch::ios_settle_request(springboard, wait_ms), wait)?;
        match watch::parse_ios_watch(&body).map_err(service)? {
            IosWatchMessage::Settled(s) => Ok(s),
            other => Err(service(format!("the helper answered {other:?} to settle"))),
        }
    }

    /// Opens the helper's trigger stream on a second connection: each notification that should
    /// lead to a read arrives on `tx` as [`Event::Trigger`], and [`Event::Ended`] when the stream
    /// ends. Answers whether the device's automation mode is on. Dropping the [`Triggers`] closes
    /// the stream.
    pub fn triggers(&self, tx: mpsc::Sender<Event>) -> Result<(Triggers, bool)> {
        let mut stream = UnixStream::connect(&self.socket).map_err(|e| service(format!("connecting to the helper: {e}")))?;
        stream.set_write_timeout(Some(WRITE_WITHIN)).ok();
        stream.set_read_timeout(Some(READY_WITHIN)).ok();
        let frame = ios_ax::encode_frame(&watch::ios_watch_request()).map_err(Error::Invalid)?;
        stream.write_all(&frame).map_err(|e| service(format!("sending to the helper: {e}")))?;
        let first = read_frame(&mut stream).map_err(|e| service(read_error(&e, READY_WITHIN)))?;
        let automation = match watch::parse_ios_watch(&first).map_err(service)? {
            IosWatchMessage::Watching { automation, .. } => automation,
            other => return Err(service(format!("the helper answered {other:?} to watch"))),
        };
        stream.set_read_timeout(None).ok();
        let mut reader = stream.try_clone().map_err(|e| service(format!("the trigger stream: {e}")))?;
        let thread = std::thread::Builder::new()
            .name("axserver-triggers".into())
            .spawn(move || {
                let why = loop {
                    let body = match read_frame(&mut reader) {
                        Ok(b) => b,
                        Err(e) => break read_error(&e, Duration::ZERO),
                    };
                    match watch::parse_ios_watch(&body) {
                        Ok(IosWatchMessage::Trigger(cause)) => {
                            if tx.send(Event::Trigger(cause)).is_err() {
                                return;
                            }
                        }
                        Ok(other) => break format!("the helper sent {other:?} on its trigger stream"),
                        Err(e) => break e,
                    }
                };
                tx.send(Event::Ended(why)).ok();
            })
            .map_err(|e| Error::Invalid(format!("thread: {e}")))?;
        Ok((Triggers { stream, thread: Some(thread) }, automation))
    }

    fn request(&mut self, body: &[u8]) -> Result<Reply> {
        let wait = Duration::from_millis(self.wait_ms);
        let answer = self.request_raw(body, wait)?;
        ios_ax::parse(&answer, self.screen).map_err(service)
    }

    /// Sends one request and reads its answer's body, allowing `wait` plus the slack for it.
    fn request_raw(&mut self, body: &[u8], wait: Duration) -> Result<Vec<u8>> {
        if let Some(why) = &self.broken {
            return Err(service(format!("the connection to the helper broke earlier ({why}); start a new one")));
        }
        let frame = ios_ax::encode_frame(body).map_err(Error::Invalid)?;
        let answer = self.exchange(&frame, wait.saturating_add(self.slack)).inspect_err(|why| {
            // The answer may still be on its way, or half read: nothing after it can be trusted.
            self.stream.shutdown(std::net::Shutdown::Both).ok();
            self.broken = Some(why.clone());
        });
        answer.map_err(service)
    }

    /// Sends one frame and reads one answer's body whole.
    fn exchange(&mut self, frame: &[u8], within: Duration) -> std::result::Result<Vec<u8>, String> {
        self.stream.write_all(frame).map_err(|e| format!("sending to the helper: {e}"))?;
        self.stream.set_read_timeout(Some(within)).ok();
        read_frame(&mut self.stream).map_err(|e| read_error(&e, within))
    }
}

/// The helper's trigger stream; dropping it closes the stream and joins its reader.
pub struct Triggers {
    stream: UnixStream,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Triggers {
    fn drop(&mut self) {
        self.stream.shutdown(std::net::Shutdown::Both).ok();
        if let Some(t) = self.thread.take() {
            t.join().ok();
        }
    }
}

/// One frame's body: a refused length is `InvalidData`.
fn read_frame(stream: &mut UnixStream) -> std::io::Result<Vec<u8>> {
    let mut header = [0u8; 4];
    stream.read_exact(&mut header)?;
    let len = ios_ax::frame_len(header).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body)?;
    Ok(body)
}

impl Drop for AxServer {
    /// Closes the helper's stdin (it exits at EOF), waits up to `END_WITHIN` for it to go, and
    /// kills it if it hasn't; then removes its socket.
    fn drop(&mut self) {
        drop(self.stdin.take());
        self.stream.shutdown(std::net::Shutdown::Both).ok();
        let gone = matches!(self.exited.recv_timeout(END_WITHIN), Err(mpsc::RecvTimeoutError::Disconnected) | Ok(()));
        if !gone && let Some(pid) = self.pid.filter(|&p| p > 0) {
            crate::procs::signal(pid, libc::SIGKILL).ok();
        }
        std::fs::remove_file(&self.socket).ok();
    }
}

/// Reads the screen once: starts the helper, observes, stops it. A caller that observes often
/// keeps an [`AxServer`].
pub fn observe(device: &Device, program: &Path) -> Result<Observation> {
    AxServer::start(device, program)?.observe()
}

fn service(message: String) -> Error {
    Error::Service { op: "observe", message }
}

fn read_error(e: &std::io::Error, within: Duration) -> String {
    match e.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => format!("the helper didn't answer in {}s", within.as_secs()),
        std::io::ErrorKind::UnexpectedEof => "the helper closed the connection (it exited)".into(),
        _ => format!("reading the helper: {e}"),
    }
}

/// A fresh socket path for one helper: in the temp directory when that fits `sun_path`, else `/tmp`.
pub(crate) fn socket_path() -> Result<PathBuf> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let name = format!("simee-ax-{}-{}.sock", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
    let path = [std::env::temp_dir(), PathBuf::from("/tmp")]
        .into_iter()
        .map(|dir| dir.join(&name))
        .find(|p| p.as_os_str().len() < SUN_PATH)
        .ok_or_else(|| Error::Invalid(format!("no socket path for {name} fits {SUN_PATH} bytes")))?;
    std::fs::remove_file(&path).ok();
    Ok(path)
}

/// The device's running SpringBoard, from its process tree.
fn springboard_pid(udid: &str) -> Option<i32> {
    let root = crate::procs::launchd_sim(udid)?;
    crate::procs::tree(root).into_iter().find(|&pid| crate::procs::proc(pid).is_some_and(|p| p.name() == "SpringBoard"))
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;

    use super::*;

    const IPHONE_17: Screen = Screen { scale: 3.0, width_px: 1206, height_px: 2622 };

    /// A stand-in helper: says `ready`, then answers each frame on `socket` with `answer(request)`;
    /// exits (closing its stdout) once its stdin reaches EOF.
    fn stand_in(answer: fn(&serde_json::Value) -> String) -> (AxServer, std::thread::JoinHandle<Vec<serde_json::Value>>) {
        let socket = socket_path().expect("path");
        let listener = UnixListener::bind(&socket).expect("bind");
        let (in_r, in_w) = std::io::pipe().expect("pipe");
        let (out_r, mut out_w) = std::io::pipe().expect("pipe");
        let helper = std::thread::spawn(move || {
            out_w.write_all(b"ready\n").expect("ready");
            let (mut conn, _) = listener.accept().expect("accept");
            let mut seen = Vec::new();
            let mut header = [0u8; 4];
            while conn.read_exact(&mut header).is_ok() {
                let mut body = vec![0; ios_ax::frame_len(header).expect("len")];
                conn.read_exact(&mut body).expect("body");
                let req: serde_json::Value = serde_json::from_slice(&body).expect("json");
                let reply = answer(&req);
                seen.push(req);
                if conn.write_all(&ios_ax::encode_frame(reply.as_bytes()).expect("frame")).is_err() {
                    break;
                }
            }
            // The client hung up; wait for EOF on stdin, as the helper does, then exit.
            let mut rest = Vec::new();
            let mut in_r = in_r;
            in_r.read_to_end(&mut rest).ok();
            drop(out_w);
            seen
        });
        let server = AxServer::from_parts(None, in_w, out_r, socket, None, IPHONE_17).expect("connects");
        (server, helper)
    }

    #[test]
    fn observe_sends_one_frame_and_parses_the_answer() {
        let (mut server, helper) = stand_in(|req| match req["op"].as_str() {
            Some("ping") => r#"{"t":"pong"}"#.into(),
            _ => r#"{"t":"observe","v":1,"ms":3,"processes":[{"pid":9,"bundle":"a.b","role":"app","tree":
                {"class":"App","type":1,"children":[{"class":"UIWindow","type":2,"frame":[0,0,402,874],"children":
                [{"class":"B","type":9,"label":"OK","frame":[10,20,30,40]}]}]}}]}"#
                .into(),
        });
        server.ping().expect("pong");
        let o = server.observe().expect("observation");
        assert_eq!(o.windows.len(), 1);
        let ok = &o.windows[0].root.children[0];
        assert_eq!((ok.label.as_deref(), ok.bounds.map(|b| (b.x, b.y, b.width, b.height))), (Some("OK"), Some((30, 60, 90, 120))));
        let socket = server.socket.clone();
        drop(server);
        let seen = helper.join().expect("helper");
        assert_eq!(seen[1]["op"], "observe");
        assert_eq!(seen[1]["wait_ms"], ios_ax::DEFAULT_WAIT_MS);
        assert!(!socket.exists(), "the socket is removed");
    }

    #[test]
    fn a_timed_out_answer_breaks_the_connection_and_is_never_read_as_the_next() {
        let (mut server, helper) = stand_in(|req| match req["op"].as_str() {
            Some("ping") => {
                // Later than the client waits.
                std::thread::sleep(Duration::from_millis(500));
                r#"{"t":"pong"}"#.into()
            }
            _ => r#"{"t":"observe","v":1,"ms":1,"processes":[]}"#.into(),
        });
        server.set_wait(Duration::ZERO);
        server.slack = Duration::from_millis(100);
        match server.ping() {
            Err(Error::Service { message, .. }) => assert!(message.contains("didn't answer"), "{message}"),
            other => panic!("{other:?}"),
        }
        // Give the late pong time to arrive: it must not be taken for the observation's answer.
        std::thread::sleep(Duration::from_millis(600));
        match server.observe() {
            Err(Error::Service { message, .. }) => assert!(message.contains("broke earlier"), "{message}"),
            other => panic!("{other:?}"),
        }
        drop(server);
        let seen = helper.join().expect("helper");
        assert_eq!(seen.len(), 1, "the observation was never sent: {seen:?}");
    }

    #[test]
    fn a_bad_body_keeps_the_connection_and_a_short_read_breaks_it() {
        let (mut server, helper) = stand_in(|_| "x".repeat(8));
        // A body that isn't JSON leaves the stream in step: the next request is still sent.
        assert!(server.ping().is_err());
        assert!(server.broken.is_none());
        server.stream.shutdown(std::net::Shutdown::Read).ok();
        assert!(server.ping().is_err());
        assert!(server.broken.is_some());
        assert!(matches!(server.ping(), Err(Error::Service { message, .. }) if message.contains("broke earlier")));
        drop(server);
        helper.join().expect("helper");
    }

    #[test]
    fn a_refusal_is_an_error() {
        let (mut server, helper) = stand_in(|_| r#"{"t":"error","code":"bad_request","message":"unknown op"}"#.into());
        match server.observe() {
            Err(Error::Service { op: "observe", message }) => assert!(message.contains("unknown op"), "{message}"),
            other => panic!("{other:?}"),
        }
        drop(server);
        helper.join().expect("helper");
    }

    #[test]
    fn a_helper_missing_an_api_is_unavailable() {
        let socket = socket_path().expect("path");
        let (_in_r, in_w) = std::io::pipe().expect("pipe");
        let out: &[u8] = b"unavailable: XCTAccessibilityFramework userTestingSnapshotForElement:options:error:\n";
        match AxServer::from_parts(None, in_w, out, socket, None, IPHONE_17) {
            Err(Error::Unavailable(what)) => assert!(what.contains("XCTAccessibilityFramework"), "{what}"),
            other => panic!("{:?}", other.err()),
        }
    }

    #[test]
    fn socket_paths_fit_sun_path_and_differ() {
        let (a, b) = (socket_path().expect("a"), socket_path().expect("b"));
        assert_ne!(a, b);
        assert!(a.as_os_str().len() < SUN_PATH);
    }

    #[test]
    fn the_helper_looks_up_what_it_needs_and_reads_the_way_the_spikes_found() {
        for symbol in ["_AXUIElementCreateAppElementWithPid", "AXUIElementGetPid", "_AXSApplicationAccessibilitySetEnabled"] {
            assert!(AXSERVER_SOURCE.contains(&format!("dlsym(RTLD_DEFAULT, \"{symbol}\")")), "{symbol} is looked up by name");
        }
        for needed in [
            "initForRemoteAccess",
            "userTestingSnapshotForElement:options:error:",
            "XCTElementSnapshotRequest",
            "statesForPredicate:withDescriptor:error:",
            "focusedApps",
        ] {
            assert!(AXSERVER_SOURCE.contains(needed), "{needed}");
        }
        // Retried while a process's accessibility server loads.
        assert!(AXSERVER_SOURCE.contains("c == -25215 || c == -25218"));
        assert!(AXSERVER_ENTITLEMENTS.contains("com.apple.runningboard.process-state"));
        // Watching creates the pid-0 AXObserver (#2119), looked up by name like the rest; reading
        // alone doesn't (an observer resets the accessibility switches when its process exits).
        for symbol in ["AXObserverCreate", "AXObserverAddNotification", "AXUIElementPerformAction", "_AXSAutomationEnabled"] {
            assert!(AXSERVER_SOURCE.contains(&format!("dlsym(RTLD_DEFAULT, \"{symbol}\")")), "{symbol} is looked up by name");
        }
        let observe = AXSERVER_SOURCE.split("static NSDictionary *observe(").nth(1).and_then(|s| s.split("\n}\n").next()).expect("observe");
        assert!(!observe.contains("startObserving"), "a plain read creates no observer");
        // It never turns automation mode on, and settle answers aren't triggers.
        assert!(!AXSERVER_SOURCE.contains("_AXSSetAutomationEnabled"));
        assert!(AXSERVER_SOURCE.contains("@\"RunLoopIsIdle\"") && AXSERVER_SOURCE.contains("@\"AnimationsNonActive\""));
        // 1025 is too noisy to watch; the rest of spike S2's set is.
        let notes = AXSERVER_SOURCE.split("static const int NOTES[] = {").nth(1).and_then(|s| s.split('}').next()).expect("NOTES");
        let notes: Vec<u32> = notes.split(',').map(|n| n.trim().parse().expect("number")).collect();
        assert_eq!(notes, watch::IOS_NOTIFICATIONS);
    }
}
