//! A stand-in for a running simee, for tests here and in crates that drive Android devices
//! (feature `testing`): an advertisement naming this process, a console that records commands
//! and answers like simee, and a display socket that records input lines.
use std::io::{BufRead, BufReader, Write};
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};

use sim_core::frame::Frame;

use crate::Android;

/// What a fake emulator received.
pub struct FakeEmulator {
    /// Console commands, in order.
    pub console: Arc<Mutex<Vec<String>>>,
    /// Lines written to the display socket (touches, keys, wheel), in order.
    pub display: Arc<Mutex<Vec<String>>>,
    /// What `fold status` answers before its `OK` (simee's hinge report); None: a bare `OK`.
    pub fold_status: Arc<Mutex<Option<String>>>,
    /// What simee's `rotation` answers: degrees the guest rotated its display (0 at first).
    pub rotation: Arc<Mutex<u32>>,
    /// What each camera is linked to (`camera list`): `camera link` sets it, and a test can seed
    /// it. Empty: `camera list` answers a bare `OK`.
    pub cameras: Arc<Mutex<Vec<(String, String)>>>,
    /// A facing (`back`, `front`) whose `camera link` fails with `KO`; None: none does.
    pub camera_link_fails: Arc<Mutex<Option<String>>>,
    /// The NAT's conditions, as `network status` reports them: a test can seed them (a loss the
    /// API's integer percent can't ask for).
    pub network: Arc<Mutex<sim_core::network::Conditions>>,
    /// The NAT's connection starts and DNS lookups, as simee's `network flows` and `network dns`
    /// report them: a test seeds them.
    pub nat_flows: Arc<Mutex<sim_core::network::NatFlows>>,
    /// What `clipboard status` answers (`delivered`, `pending`, `no-guest`); starts `delivered`.
    pub clipboard_status: Arc<Mutex<String>>,
    /// Once this many `clipboard set-hex` commands have been answered, the next ones fail with `KO`
    /// (0: never).
    pub clipboard_fails_after: Arc<std::sync::atomic::AtomicUsize>,
    /// While true, `network loss` fails with `KO` (an emu that has the command but errs).
    pub loss_fails: Arc<std::sync::atomic::AtomicBool>,
    /// When set, `memory` reports a balloon waiting for its driver (no statistics) until this
    /// file exists, as a guest that hasn't loaded `virtio_balloon`; None: the driver runs.
    pub balloon_driver: Arc<Mutex<Option<std::path::PathBuf>>>,
    /// When set, every console command is also appended to this file, as `console <command>`,
    /// before it is answered: pointed at [`FakeAdb`]'s `adb.log`, one file holds the console and
    /// adb calls in the order the client made them.
    pub trail: Arc<Mutex<Option<std::path::PathBuf>>>,
    /// Every console command with when it arrived, for tests of the pauses between them.
    pub console_at: Arc<Mutex<Vec<(std::time::Instant, String)>>>,
    /// simee's guest clock as `clock status` reports it: whether it is frozen, and its lead in
    /// nanoseconds. `clock freeze` and `clock resume` set the first; a test moves the lead to stand
    /// for host time passing while the guest is frozen.
    pub clock: Arc<Mutex<(bool, i64)>>,
    /// [`fake_exiting_emulator`]'s process, ended when the fake goes if `kill` didn't end it.
    _stand_in: StandIn,
}

type Exiting = Arc<Mutex<Option<(std::process::Child, std::path::PathBuf)>>>;

struct StandIn(Exiting);

impl Drop for StandIn {
    fn drop(&mut self) {
        if let Some((mut child, ad)) = self.0.lock().unwrap_or_else(|p| p.into_inner()).take() {
            let _ = std::fs::remove_file(ad);
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// What the fake's `frames stats` answers: a scrolling list's last 5 s, with two long frames.
pub const FAKE_FRAME_STATS: &str = "fps=59.80 frames=299 window_s=5.000 p50_ms=16.67 p95_ms=17.20 p99_ms=34.10 long=2 \
                                    idle_s=0.000 idle=0 vsync_hz=60 total=12000 since_s=200.000";

/// The tone the fake emulator's guest plays into an `audio capture`.
pub const FAKE_TONE_HZ: f64 = 1000.0;

/// Starts a fake emulator for AVD `avd` and advertises it in `android`'s running dir, so the AVD
/// lists as booted. `screenshot <path>` writes a 2x1 PNG; `car get`/`car list` answer with
/// vehicle HAL readings; `audio capture stop` writes half a second of [`FAKE_TONE_HZ`].
pub fn fake_emulator(android: &Android, avd: &str) -> FakeEmulator {
    fake(android, avd, false, false)
}

/// [`fake_emulator`] as the stock emulator: advertised without `emulator=simee`, and simee's own
/// console commands (`fold status`, `network loss`) get stock's refusal.
pub fn fake_stock_emulator(android: &Android, avd: &str) -> FakeEmulator {
    fake(android, avd, true, false)
}

/// [`fake_emulator`] as a simee emu built before `network loss`: advertised `emulator=simee`, but
/// its console answers `network loss` with stock's `KO:  bad sub-command`, and it advertises no
/// display input version (it predates `touches`).
pub fn fake_old_emulator(android: &Android, avd: &str) -> FakeEmulator {
    fake(android, avd, false, true)
}

/// [`fake_emulator`] as a process that exits on the console's `kill`: advertised under a child's
/// PID, which `kill` ends (and reaps) and whose advertisement it removes, so a `shutdown` sees the
/// device stop as it would a real emu.
pub fn fake_exiting_emulator(android: &Android, avd: &str) -> FakeEmulator {
    fake_with(android, avd, false, false, true)
}

/// A process whose command line reads as a stock qemu for `avd`
/// (`/bin/sh -c <loop> qemu-system-aarch64-headless -avd <avd>`): it lives until the test process
/// that started it has gone, checking once a second, so it needs no stopping. Returns once its
/// script runs, which it says on a pipe: right after an `exec` the kernel can show an empty
/// command line, and a lookup in that window finds no qemu and so no running device. Polling the
/// host until it shows the command line isn't enough: macOS's `/bin/sh` is a shim that execs the
/// shell `/private/var/select/sh` names, so the line shows once before that second exec too
/// (#1578). Once the script runs, every exec is behind it and the command line stays as it is.
fn stock_stand_in(avd: &str) -> u32 {
    stand_in_under(std::path::Path::new("/bin/sh"), avd)
}

/// [`stock_stand_in`] run by `shell`.
fn stand_in_under(shell: &std::path::Path, avd: &str) -> u32 {
    use std::process::Stdio;
    ready(
        std::process::Command::new(shell)
            .args(["-c", "echo ready; while kill -0 $PPID 2>/dev/null; do sleep 1; done", "qemu-system-aarch64-headless", "-avd", avd])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("stand-in qemu"),
    )
}

/// The PID of a stand-in `child`, once its script has said `ready`. It is never waited for: it
/// ends after the test process does.
fn ready(mut child: std::process::Child) -> u32 {
    let pid = child.id();
    let mut line = String::new();
    // The pipe's end is dropped here: the script writes nothing after `ready`.
    let _ = BufReader::new(child.stdout.take().expect("stdout")).read_line(&mut line);
    assert_eq!(line.trim_end(), "ready", "the stand-in qemu (PID {pid}) ended before its script ran");
    pid
}

fn fake(android: &Android, avd: &str, stock: bool, no_loss: bool) -> FakeEmulator {
    fake_with(android, avd, stock, no_loss, false)
}

fn fake_with(android: &Android, avd: &str, stock: bool, no_loss: bool, exits: bool) -> FakeEmulator {
    // The fake runs no adbd: its tests use the fake adb binary, never the native client.
    crate::adb::Mode::pin(crate::adb::Mode::Binary);
    let running = android.running_dir.clone().expect("running dir");
    // The process [`fake_exiting_emulator`] advertises, and its advertisement: ended by `kill`.
    let exiting: Exiting = Arc::new(Mutex::new(exits.then(|| {
        let child = std::process::Command::new("sleep").arg("600").stdin(std::process::Stdio::null()).spawn().expect("stand-in emu");
        let ad = running.join(format!("pid_{}.ini", child.id()));
        (child, ad)
    })));
    let advertised = exiting.lock().expect("exiting").as_ref().map(|(c, _)| c.id());
    let console = Arc::new(Mutex::new(Vec::new()));
    let fold_status: Arc<Mutex<Option<String>>> = Arc::default();
    let status = fold_status.clone();
    let rotation = Arc::new(Mutex::new(0));
    let turned = rotation.clone();
    let cameras: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let camera_link_fails: Arc<Mutex<Option<String>>> = Arc::default();
    let (links, fails) = (cameras.clone(), camera_link_fails.clone());
    // `network speed|delay|status`, shared by every console session as the emulator's NAT is.
    let network: Arc<Mutex<sim_core::network::Conditions>> = Arc::default();
    let shared_network = network.clone();
    let nat_flows: Arc<Mutex<sim_core::network::NatFlows>> = Arc::default();
    let shared_flows = nat_flows.clone();
    let loss_fails: Arc<std::sync::atomic::AtomicBool> = Arc::default();
    let loss_broken = loss_fails.clone();
    // The battery, radio, calls and sensors (`power`, `gsm`, `sensor`), shared as the emulator's are.
    let hardware: Arc<Mutex<Hardware>> = Arc::default();
    let balloon_driver: Arc<Mutex<Option<std::path::PathBuf>>> = Arc::default();
    let driver = balloon_driver.clone();
    // The guest clipboard, hex as `clipboard get-hex` and `set-hex` carry it, shared by every session.
    let clipboard: Arc<Mutex<String>> = Arc::default();
    let clipboard_status: Arc<Mutex<String>> = Arc::new(Mutex::new("delivered".into()));
    let clipboard_fails_after: Arc<std::sync::atomic::AtomicUsize> = Arc::default();
    let clipboard_sets: Arc<std::sync::atomic::AtomicUsize> = Arc::default();
    let (served_status, served_fails_after) = (clipboard_status.clone(), clipboard_fails_after.clone());
    // The sound card's tap (`audio capture`): the file a running capture writes, shared by every session.
    let capture: Arc<Mutex<Option<String>>> = Arc::default();
    // The advertised adb port is the console's plus one, so the console must not be on 65535 (an
    // ephemeral port the OS hands out now and then): bind again, keeping the unusable one held so
    // the next bind gets another.
    let mut skipped = Vec::new();
    let listener = loop {
        let l = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("console");
        if l.local_addr().expect("addr").port() < u16::MAX {
            break l;
        }
        skipped.push(l);
    };
    drop(skipped);
    let port = listener.local_addr().expect("addr").port();
    let log = console.clone();
    let trail: Arc<Mutex<Option<std::path::PathBuf>>> = Arc::default();
    let served_trail = trail.clone();
    let console_at: Arc<Mutex<Vec<(std::time::Instant, String)>>> = Arc::default();
    let served_at = console_at.clone();
    let served_exiting = exiting.clone();
    let clock: Arc<Mutex<(bool, i64)>> = Arc::default();
    let served_clock = clock.clone();
    // `redir add|del|list`, shared by every session as the NAT's table is (stock has it too).
    let redirs: Arc<Mutex<Vec<sim_core::redir::Redir>>> = Arc::default();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            // A thread per connection, so concurrent clients are served concurrently.
            let (log, status, turned) = (log.clone(), status.clone(), turned.clone());
            let (links, fails, network, flows) = (links.clone(), fails.clone(), network.clone(), nat_flows.clone());
            let (loss_broken, hardware, driver) = (loss_broken.clone(), hardware.clone(), driver.clone());
            let (clipboard, clipboard_status) = (clipboard.clone(), served_status.clone());
            let (fails_after, sets) = (served_fails_after.clone(), clipboard_sets.clone());
            let (capture, exiting, trail) = (capture.clone(), served_exiting.clone(), served_trail.clone());
            let (at, clock) = (served_at.clone(), served_clock.clone());
            let redirs = redirs.clone();
            std::thread::spawn(move || {
                let mut out = stream.try_clone().expect("clone");
                let _ = out.write_all(b"Android Console: type 'help' for a list of commands\r\nOK\r\n");
                for line in BufReader::new(stream).lines().map_while(Result::ok) {
                    let line = line.trim().to_owned();
                    if line == "quit" {
                        break;
                    }
                    let reply = match line.split_whitespace().collect::<Vec<_>>().as_slice() {
                        // Authentication is the session's, not a command: answered, never recorded
                        // (clients send it whenever `~/.emulator_console_auth_token` exists).
                        ["auth", ..] => {
                            let _ = out.write_all(b"Android Console: type 'help' for a list of commands\r\nOK\r\n");
                            continue;
                        }
                        ["ping"] => "I am alive!\r\nOK".to_owned(),
                        ["redir", "add", args] => match sim_core::redir::parse_add(args) {
                            Ok(r) => {
                                redirs.lock().expect("redirs").push(r);
                                "OK".to_owned()
                            }
                            Err(e) => e.reply().to_owned(),
                        },
                        ["redir", "del", args] => {
                            let mut all = redirs.lock().expect("redirs");
                            match sim_core::redir::parse_del(args) {
                                Some((proto, Ok(host))) => match all.iter().position(|r| r.proto == proto && r.host_port == host) {
                                    Some(i) => {
                                        all.remove(i);
                                        "OK".to_owned()
                                    }
                                    None => sim_core::redir::unknown(proto, host),
                                },
                                _ => sim_core::redir::BAD_DEL.to_owned(),
                            }
                        }
                        ["redir", "list"] => format!("{}\r\nOK", sim_core::redir::list(&redirs.lock().expect("redirs"))),
                        ["frames"] => "3\r\nOK".to_owned(),
                        // A scrolling list's last 5 s, with two long frames; a stock console refuses it.
                        ["frames", "stats", ..] if stock => "KO: unknown command, try 'help'".to_owned(),
                        ["frames", "stats", ..] if no_loss => "3\r\nOK".to_owned(),
                        ["frames", "stats", ..] => FAKE_FRAME_STATS.to_owned() + "\r\nOK",
                        ["clipboard", ..] if stock => "KO: unknown command, try 'help'".to_owned(),
                        ["clipboard", "get-hex"] => format!("{}\r\nOK", clipboard.lock().expect("clipboard")),
                        ["clipboard", "status"] => format!("{}\r\nOK", clipboard_status.lock().expect("status")),
                        ["clipboard", "set-hex", rest @ ..] => {
                            let n = sets.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                            let limit = fails_after.load(std::sync::atomic::Ordering::SeqCst);
                            if limit > 0 && n > limit {
                                "KO: clipboard unavailable".to_owned()
                            } else {
                                *clipboard.lock().expect("clipboard") = rest.concat();
                                "OK".to_owned()
                            }
                        }
                        ["clock", ..] if stock => "KO: unknown command, try 'help'".to_owned(),
                        ["clock", op @ ("status" | "freeze" | "resume")] => {
                            let mut c = clock.lock().expect("clock");
                            match *op {
                                "freeze" => c.0 = true,
                                "resume" => c.0 = false,
                                _ => {}
                            }
                            let state = if c.0 { "frozen" } else { "running" };
                            format!("state={state} rate=1 guest_ns=1000 host_ns=1000 lead_ns={} applied=yes\r\nOK", c.1)
                        }
                        ["rotation"] if stock => "KO: unknown command, try 'help'".to_owned(),
                        ["rotation"] => format!("rotation: {}\r\nOK", turned.lock().expect("rotation")),
                        ["fold", "status"] if stock => "KO: Usage: \"fold\"".to_owned(),
                        ["fold", "status"] => match status.lock().expect("status").as_deref() {
                            Some(lines) => format!("{lines}\r\nOK"),
                            None => "OK".to_owned(),
                        },
                        ["car", "get", ..] => "property=GEAR_SELECTION id=0x11400400 area=0 status=available value=8\r\nOK".to_owned(),
                        ["car", "list"] => "property=GEAR_SELECTION id=0x11400400 area=0 status=available value=8\r\n\
                                        property=INFO_MAKE id=0x11100101 area=0 status=available value=Toy Car\r\nOK"
                            .to_owned(),
                        ["camera", "list"] => {
                            let mut text = String::new();
                            for (facing, source) in links.lock().expect("cameras").iter() {
                                text.push_str(&format!("{facing}: {source}\r\n"));
                            }
                            format!("{text}OK")
                        }
                        // Like emu's console: the source is the rest of the line, its whitespace
                        // collapsed to single spaces.
                        ["camera", "link", facing, source @ ..] if !source.is_empty() => {
                            if fails.lock().expect("fails").as_deref() == Some(*facing) {
                                "KO: camera link failed".to_owned()
                            } else {
                                let mut links = links.lock().expect("cameras");
                                links.retain(|(f, _)| f != facing);
                                // The stock values are the test card, as emu reports them.
                                let source = match source.join(" ").as_str() {
                                    "emulated" | "virtualscene" => "pattern:testcard".to_owned(),
                                    other => other.to_owned(),
                                };
                                links.push(((*facing).to_owned(), source));
                                "OK".to_owned()
                            }
                        }
                        // As emu's console (and stock's) answer them.
                        ["network", "status"] => format!("{}\r\nOK", network.lock().expect("network").status()),
                        ["network", "speed", speed] => match network.lock().expect("network").set_speed(speed) {
                            true => "OK".to_owned(),
                            false => "KO: invalid <speed> argument, see 'help network speed' for valid values".to_owned(),
                        },
                        ["network", "delay", delay] => match network.lock().expect("network").set_latency(delay) {
                            true => "OK".to_owned(),
                            false => "KO: invalid <delay> argument, see 'help network delay' for valid values".to_owned(),
                        },
                        // simee's own: stock's console has no such sub-command.
                        ["network", "loss" | "flows" | "dns", ..] if stock || no_loss => "KO:  bad sub-command".to_owned(),
                        ["network", "flows"] => match flows.lock().expect("flows").report() {
                            r if r.is_empty() => "OK".to_owned(),
                            r => format!("{}\r\nOK", r.replace('\n', "\r\n")),
                        },
                        ["network", "dns"] => match flows.lock().expect("flows").dns.report() {
                            r if r.is_empty() => "OK".to_owned(),
                            r => format!("{}\r\nOK", r.replace('\n', "\r\n")),
                        },
                        ["network", "loss", ..] if loss_broken.load(std::sync::atomic::Ordering::SeqCst) => {
                            "KO: network loss failed".to_owned()
                        }
                        ["network", "loss", loss @ ..] => match network.lock().expect("network").set_loss(&loss.join(" ")) {
                            Ok(()) => "OK".to_owned(),
                            Err(why) => format!("KO: invalid <loss> argument: {why}; use <percent> or <up>:<down>"),
                        },
                        ["power" | "gsm" | "sensor", ..] => hardware.lock().expect("hardware").answer(&line),
                        ["memory", ..] if stock || no_loss => "KO: 'memory' is not implemented in simee yet".to_owned(),
                        ["memory", "resident"] => emu_proto::memory::resident_line(Some(FAKE_GUEST_RESIDENT)),
                        ["memory", ..] => {
                            let waiting = driver.lock().expect("driver").as_ref().is_some_and(|f| !f.exists());
                            hardware.lock().expect("hardware").memory(&line, waiting)
                        }
                        // emu's playback tap; the guest "plays" FAKE_TONE_HZ for half a second while it runs.
                        ["audio", ..] if stock => "KO: unknown command, try 'help'".to_owned(),
                        ["audio", "capture", "start", path, "wav"] => {
                            let mut running = capture.lock().expect("capture");
                            if running.is_some() {
                                "KO: already capturing; stop it first".to_owned()
                            } else {
                                match std::fs::File::create(path) {
                                    Ok(_) => {
                                        *running = Some((*path).to_owned());
                                        "OK".to_owned()
                                    }
                                    Err(e) => format!("KO: cannot open {path}: {e}"),
                                }
                            }
                        }
                        ["audio", "capture", "stop"] => match capture.lock().expect("capture").take() {
                            None => "KO: no capture is running".to_owned(),
                            Some(path) => {
                                let tone = sim_core::wav::tone_s16(FAKE_TONE_HZ, 48_000, 2, 0.5, 0.25);
                                std::fs::write(&path, sim_core::wav::encode_s16(48_000, 2, &tone)).expect("capture file");
                                "capture: stopped\r\nformat: 48000 Hz 2 ch s16\r\nframes captured: 24000\r\nframes dropped: 0\r\nOK"
                                    .to_owned()
                            }
                        },
                        ["screenshot", path] => {
                            let frame = Frame { width: 2, height: 1, rgba: vec![9, 9, 9, 255, 8, 8, 8, 255] };
                            std::fs::write(path, sim_core::frame::encode_png(&frame).expect("png")).expect("write png");
                            // The emulator takes a moment to encode, so overlapping screenshots overlap here.
                            sleep(Duration::from_millis(150));
                            format!("{path} (2x1, frame 3)\r\nOK")
                        }
                        ["kill"] if exiting.lock().expect("exiting").is_some() => {
                            if let Some((mut child, ad)) = exiting.lock().expect("exiting").take() {
                                let _ = std::fs::remove_file(ad);
                                let _ = child.kill();
                                let _ = child.wait();
                            }
                            "OK: killing emulator, bye bye".to_owned()
                        }
                        _ => "OK".to_owned(),
                    };
                    if let Some(path) = trail.lock().expect("trail").as_deref() {
                        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).expect("trail");
                        writeln!(f, "console {line}").expect("trail line");
                    }
                    at.lock().expect("at").push((std::time::Instant::now(), line.clone()));
                    log.lock().expect("log").push(line);
                    let _ = out.write_all(format!("{reply}\r\n").as_bytes());
                }
            });
        }
    });
    let display = Arc::new(Mutex::new(Vec::new()));
    let dir = android.env.avd_home.join(format!("{avd}.avd/simee"));
    std::fs::create_dir_all(&dir).expect("simee dir");
    let socket = std::os::unix::net::UnixListener::bind(dir.join("display.sock")).expect("display");
    let lines = display.clone();
    std::thread::spawn(move || {
        for conn in socket.incoming().flatten() {
            let lines = lines.clone();
            std::thread::spawn(move || {
                let mut out = conn.try_clone().expect("display writer");
                for l in BufReader::new(conn).lines().map_while(Result::ok) {
                    // Recorded before any reply: a client that has its frame sees its line counted.
                    let hello = l.starts_with("hello ");
                    lines.lock().expect("lines").push(l);
                    // Like emu, the newest frame at once after `hello`: here a 4x2 one, two gray
                    // levels side by side (the size `hello` asks for is not honored).
                    if hello {
                        let header = sim_core::stream::FrameHeader::new(4, 2, 4, 2, 1).expect("header");
                        let rows: Vec<u8> =
                            [[40u8, 40, 40, 255], [40, 40, 40, 255], [200, 200, 200, 255], [200, 200, 200, 255]].repeat(2).concat();
                        let _ = out.write_all(&header.encode()).and_then(|()| out.write_all(&rows));
                    }
                }
            });
        }
    });
    std::fs::create_dir_all(&running).expect("running");
    let emulator = if stock { "" } else { "emulator=simee\n" };
    // The display socket's input version (`touches`, #1176): an old emu advertises none.
    let input = if stock || no_loss { String::new() } else { format!("{}=2\n", sim_core::stream::ADVERTISED_INPUT_KEY) };
    // Stock writes `avd.dir`; simee trusts a stock advertisement only for that AVD directory.
    let dir = if stock { format!("avd.dir={}\n", android.env.content_dir(avd).expect("avd dir").display()) } else { String::new() };
    let ad = format!("port.serial={port}\nport.adb={}\navd.name={avd}\n{dir}{emulator}{input}", port + 1);
    // simee trusts a stock advertisement only once its PID is a qemu started with `-avd <avd>`
    // (#927), so the stock fake advertises a stand-in whose command line is one.
    let pid = if stock { stock_stand_in(avd) } else { advertised.unwrap_or_else(std::process::id) };
    std::fs::write(running.join(format!("pid_{pid}.ini")), ad).expect("advertise");
    FakeEmulator {
        console,
        display,
        fold_status,
        rotation,
        cameras,
        camera_link_fails,
        network: shared_network,
        nat_flows: shared_flows,
        loss_fails,
        balloon_driver,
        clipboard_status,
        clipboard_fails_after,
        trail,
        console_at,
        clock,
        _stand_in: StandIn(exiting),
    }
}

/// What the fake's `power`, `gsm` and `sensor` commands keep, answered as emu's console answers.
struct Hardware {
    ac: bool,
    status: &'static str,
    capacity: u32,
    voice: String,
    data: String,
    /// (inbound, number, state) per call.
    calls: Vec<(bool, String, &'static str)>,
    acceleration: String,
    /// The balloon's target in MiB (`memory target`), which the fake's guest follows at once.
    balloon_mib: u64,
}

/// The fake guest's memory, as its balloon statistics report it.
pub const FAKE_GUEST_TOTAL: u64 = 2 << 30;
/// The fake emu's resident guest RAM, which `memory resident` reports.
pub const FAKE_GUEST_RESIDENT: u64 = 1500 << 20;
/// The fake emu's resident memory, before the balloon gives any back.
pub const FAKE_HOST_RSS: u64 = 1536 << 20;

impl Default for Hardware {
    fn default() -> Hardware {
        Hardware {
            ac: true,
            status: "Charging",
            capacity: 50,
            voice: "home".into(),
            data: "home".into(),
            calls: Vec::new(),
            acceleration: "0:9.80665:0".into(),
            balloon_mib: 0,
        }
    }
}

impl Hardware {
    /// emu's `memory` and `memory target <MiB>`, on a 2 GiB guest with a running balloon and
    /// free page reporting: what the balloon holds comes out of the guest's free memory and the
    /// host's resident set. `waiting`: no driver has the balloon yet (no statistics, nothing held).
    fn memory(&mut self, line: &str, waiting: bool) -> String {
        use emu_proto::memory::{Balloon, Report, target_refusal};
        match line.split_whitespace().collect::<Vec<_>>().as_slice() {
            ["memory"] => {}
            ["memory", "target", mib] => match mib.parse::<u64>() {
                Ok(mib) => match target_refusal(mib, FAKE_GUEST_TOTAL, Some(FAKE_GUEST_TOTAL)) {
                    Some(why) => return format!("KO: {why}"),
                    None => self.balloon_mib = mib,
                },
                Err(_) => return "KO: usage: memory | memory target <MiB>".into(),
            },
            _ => return "KO: usage: memory | memory target <MiB>".into(),
        }
        let held = self.balloon_mib << 20;
        let report = Report {
            host_rss_bytes: Some(FAKE_HOST_RSS - held.min(FAKE_HOST_RSS)),
            guest_ram_resident_bytes: Some(FAKE_GUEST_RESIDENT),
            balloon: Balloon::Active,
            reporting: true,
            balloon_bytes: held,
            target_bytes: held,
            reported_bytes: 512 << 20,
            released_bytes: (512 << 20) + held,
            guest_total_bytes: Some(FAKE_GUEST_TOTAL),
            guest_free_bytes: Some((1 << 30) - held.min(1 << 30)),
            guest_available_bytes: Some((1280 << 20) - held.min(1280 << 20)),
            guest_caches_bytes: Some(256 << 20),
        };
        if waiting {
            let report = Report { balloon: Balloon::Waiting, target_bytes: held, ..Report::without_balloon(Some(FAKE_HOST_RSS)) };
            return format!("{}\r\nOK", report.to_line());
        }
        format!("{}\r\nOK", report.to_line())
    }

    fn answer(&mut self, line: &str) -> String {
        let ok = "OK".to_owned();
        match line.split_whitespace().collect::<Vec<_>>().as_slice() {
            ["power", "display"] => format!(
                "AC: {}\r\nstatus: {}\r\nhealth: Good\r\npresent: true\r\ncapacity: {}\r\nOK",
                if self.ac { "online" } else { "offline" },
                self.status,
                self.capacity
            ),
            ["power", "ac", v] => {
                self.ac = *v == "on";
                ok
            }
            ["power", "status", v] => {
                self.status = match *v {
                    "charging" => "Charging",
                    "discharging" => "Discharging",
                    "not-charging" => "Not charging",
                    "full" => "Full",
                    _ => "Unknown",
                };
                ok
            }
            ["power", "capacity", v] => match v.parse::<u32>() {
                Ok(n) if n <= 100 => {
                    self.capacity = n;
                    ok
                }
                _ => "KO: Usage: \"capacity <percentage>\"".to_owned(),
            },
            ["gsm", "status"] => format!("gsm voice state: {}\r\ngsm data state:  {}\r\nOK", self.voice, self.data),
            ["gsm", "voice", v] => {
                self.voice = (*v).to_owned();
                ok
            }
            ["gsm", "data", v] => {
                self.data = (*v).to_owned();
                ok
            }
            ["gsm", "list"] => {
                let mut s: String = self
                    .calls
                    .iter()
                    .map(|(inbound, n, st)| format!("{} {n:<10} : {st}\r\n", if *inbound { "inbound from" } else { "outbound to " }))
                    .collect();
                s.push_str("OK");
                s
            }
            ["gsm", "call", n] => {
                self.calls.push((true, (*n).to_owned(), "incoming"));
                ok
            }
            ["gsm", op @ ("accept" | "busy" | "hold" | "cancel"), n] => match self.calls.iter().position(|c| c.1 == *n) {
                None => format!("KO: no current call to/from number '{n}'"),
                Some(i) if matches!(*op, "cancel" | "busy") => {
                    self.calls.remove(i);
                    ok
                }
                Some(i) => {
                    self.calls[i].2 = if *op == "accept" { "active" } else { "held" };
                    ok
                }
            },
            ["sensor", "status"] => "acceleration: enabled.\r\nlight: enabled.\r\nOK".to_owned(),
            ["sensor", "get", "acceleration"] => format!("acceleration = {}\r\nOK", self.acceleration),
            ["sensor", "get", "light"] => "light = 400\r\nOK".to_owned(),
            ["sensor", "set", "acceleration", v] => {
                self.acceleration = (*v).to_owned();
                ok
            }
            ["sensor", "get" | "set", name, ..] if sim_core::goldfish::sensor_handle(name).is_none() => {
                format!("KO: unknown sensor '{name}'")
            }
            _ => ok,
        }
    }
}

/// How long [`wait_for`] waits for its entries. It returns the moment they are there, so the
/// limit only decides when a test that never gets them gives up: it is long because a host
/// running a whole workspace's tests at once can starve the fake's reader threads for seconds
/// (#284), and a 5 s limit turned that into a failure of whichever test was waiting.
const WAIT_FOR_LIMIT: Duration = Duration::from_secs(60);

/// `lines` once it holds `n` entries (or after [`WAIT_FOR_LIMIT`], whatever it holds).
pub fn wait_for(lines: &Mutex<Vec<String>>, n: usize) -> Vec<String> {
    wait_for_within(lines, n, WAIT_FOR_LIMIT)
}

/// [`wait_for`] giving up after `limit`.
fn wait_for_within(lines: &Mutex<Vec<String>>, n: usize, limit: Duration) -> Vec<String> {
    let deadline = Instant::now() + limit;
    while lines.lock().expect("lines").len() < n && Instant::now() < deadline {
        sleep(Duration::from_millis(10));
    }
    lines.lock().expect("lines").clone()
}

/// A stand-in `adb` in `android`'s SDK (`platform-tools/adb`, a shell script): it logs each
/// invocation and answers the app commands the way a device does, with the texts a real
/// API 36 guest prints. Package `com.example.app` is installed with a launcher activity (and
/// third-party), `com.missing.app` isn't, `broken.apk` fails to install, `com.example.crash`
/// has an activity that doesn't start, `com.example.svc` launches but never has a process (its
/// `pidof` exits 1, as toybox's does), `com.example.late`'s process shows up on the third
/// `pidof`, `com.example.leaky` has two launcher activities (LeakCanary's alias second), and
/// `am force-stop com.example.hang` never returns (it writes its PID to `hang.pid` beside the
/// script first). `ps` lists a guest's processes (init, zygote, system_server, the native daemons,
/// apps); `kill` succeeds (logged only: no host process is signaled) except on pids 520
/// (surfaceflinger) and 530 (cameraserver), which need `su 0` (present for `-9`, missing for 530's
/// `-15`); an `exec` line, and its stop, run on the host's `sh`; and the audio commands keep a
/// media stream (index 5 of 0..25, unmuted at first) that `dumpsys audio` reports
/// ([`FakeAdb::image`] makes it an API 34 or an API 29 image). Airplane mode is a file
/// beside the script that `cmd connectivity airplane-mode` (or `settings put`) sets; `sdk` beside it sets the API level (36 without it) and `settings get` reads, and `settings list` lists two rows of any table; the
/// network listings (`sim_android::net`) answer with a root listing of the kernel's socket tables
/// and an eBPF per-uid stats dump. The settle probe
/// (`sim_android::settle::PROBE`) answers a booted guest whose uptime moves 1 s per probe and whose
/// system_server uses 60% of a core between the first two probes and 2% after (the probe's own
/// shell and `cat` busy throughout, as they are left out). The package manager has the `slim`
/// profile's `apps.turbo`, `apps.wellbeing` and `partnersetup` (which it refuses to disable) and
/// not `apps.restore`; what is disabled is kept in `disabled` beside the script. `com.example.app` has
/// an FCM receiver that a root `am broadcast` reaches (`noroot` beside the script: no `su`), and
/// `am broadcast -a` succeeds except for the protected `BOOT_COMPLETED`. `forward` keeps the adb
/// server's forwards (every device's) in `forwards` beside the script, host ports from 41001, and
/// the TCP tables say 8080 listens (`ports_bound` makes adb unable to bind a host port range, as
/// a farm's emulators do). `reverse` keeps each device's reverses in `reverses`, and the
/// Wear OS pairing's commands (`sim_android::wear`) answer from `wear.<what>.<serial>` files
/// ([`FakeAdb::wear`]): a phone and a watch with Play services, `logcat -T 1` that prints the
/// companion's states only after its activity starts. `logcat -v threadtime` streams each device's
/// own log ([`FakeAdb::logcat`]).
pub fn fake_adb(android: &Android) -> FakeAdb {
    let dir = android.env.sdk_root.as_ref().expect("sdk root").join("platform-tools");
    std::fs::create_dir_all(&dir).expect("platform-tools");
    for (name, body) in FAKE_ADB_PARTS {
        write_script(&dir.join(name), body);
    }
    write_script(&dir.join("adb"), FAKE_ADB);
    // `exec-out screencap -p`'s screen: the fake emulator's 2x1 screenshot.
    let frame = Frame { width: 2, height: 1, rgba: vec![9, 9, 9, 255, 8, 8, 8, 255] };
    std::fs::write(dir.join("screencap.png"), sim_core::frame::encode_png(&frame).expect("png")).expect("screencap.png");
    // The guest's clock tools, which exec's lines would otherwise run as the host's (`date -u` on a
    // root host sets the real clock): `shims/` leads the PATH of every exec line.
    let shims = dir.join("shims");
    std::fs::create_dir_all(&shims).expect("shims");
    write_script(&shims.join("date"), FAKE_DATE);
    write_script(&shims.join("cmd"), FAKE_CMD);
    FakeAdb { log: dir.join("adb.log") }
}

/// The guest's `date`: reads the host's time plus the offset `cmd alarm set-time` left beside it.
/// Setting it the `date -u` way isn't faked and fails loudly, as does any other form.
const FAKE_DATE: &str = r#"off=$(cat "$(dirname "$0")/clock.offset" 2>/dev/null || echo 0)
case "$*" in
  "+%s") echo $(( $(/bin/date +%s) + off ));;
  "+%z") /bin/date +%z;;
  *) echo "fake date: unhandled: $*" >&2; exit 2;;
esac
"#;

/// The guest's `cmd`: `alarm set-time <ms>` moves the fake clock ([`FAKE_DATE`]); `uimode night
/// [yes|no|auto]` sets and reads the night mode (`no` at first), kept in `night` beside it, as an
/// API 36 guest answers; anything else fails loudly.
const FAKE_CMD: &str = r#"case "$*" in
  "alarm set-time "*) echo $(( $3 / 1000 - $(/bin/date +%s) )) > "$(dirname "$0")/clock.offset"; echo true;;
  "uimode night") echo "Night mode: $(cat "$(dirname "$0")/night" 2>/dev/null || echo no)";;
  "uimode night yes"|"uimode night no"|"uimode night auto") echo "$3" > "$(dirname "$0")/night"; echo "Night mode: $3";;
  *) echo "fake cmd: unhandled: $*" >&2; exit 2;;
esac
"#;

/// A fake adb in a fresh SDK under `/tmp` (one per call), for tests of calls that go through adb
/// alone. Dropping it removes the SDK.
pub struct AdbRig {
    pub root: std::path::PathBuf,
    pub fake: FakeAdb,
    pub android: Android,
}

impl AdbRig {
    pub fn new(tag: &str) -> AdbRig {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::path::PathBuf::from("/tmp").join(format!("sa-rig-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let android = Android::new(emu_avd::Env { sdk_root: Some(root.join("sdk")), avd_home: root.join("avd") });
        let fake = fake_adb(&android);
        AdbRig { root, fake, android }
    }

    /// adb bound to the device `serial`.
    pub fn adb(&self, serial: &str) -> crate::apps::Adb {
        crate::apps::Adb {
            adb: self.root.join("sdk/platform-tools/adb"),
            serial: serial.into(),
            bundletool: None,
            pid_wait: Duration::ZERO,
            deadlines: crate::apps::Deadlines::default(),
            native: None,
        }
    }
}

impl Drop for AdbRig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// The shared test-script writer (`emu_proto::script`), under the name this module's callers know.
pub use emu_proto::script::write_script;

/// What a [`fake_adb`] was asked.
pub struct FakeAdb {
    log: std::path::PathBuf,
}

impl FakeAdb {
    /// A closure that holds once a call starting with (`prefix`) or holding (`!prefix`) `needle`
    /// has been made since now, reading the log afresh each time: a trigger for
    /// [`crate::clock::jump_when`]. Calls made before don't count: a deadline starts on a clock
    /// that hasn't jumped.
    pub fn has_call(&self, needle: &'static str, prefix: bool) -> impl Fn() -> bool + 'static {
        let log = self.log.clone();
        let count = move || {
            let text = std::fs::read_to_string(&log).unwrap_or_default();
            text.lines()
                .filter(|l| {
                    let call = l.split_once(' ').and_then(|(_, rest)| rest.split_once(' ')).map_or(*l, |(_, r)| r);
                    if prefix { call.starts_with(needle) } else { call.contains(needle) }
                })
                .count()
        };
        let before = count();
        move || count() > before
    }

    /// Puts the fake guest's `date` `secs` ahead of the host's, as a guest whose clock drifted.
    pub fn guest_clock_offset(&self, secs: i64) {
        std::fs::write(self.log.with_file_name("shims").join("clock.offset"), format!("{secs}\n")).expect("clock.offset");
    }

    /// Android Auto on the phone at `version` (`None`: not installed), as `dumpsys package` says.
    pub fn android_auto(&self, version: Option<&str>) {
        let flag = self.log.with_file_name("gearhead");
        match version {
            Some(v) => std::fs::write(flag, v).expect("gearhead flag"),
            None => drop(std::fs::remove_file(flag)),
        }
    }

    /// Whether the head unit server listens on the phone's port 5277.
    pub fn head_unit_server(&self, listening: bool) {
        let flag = self.log.with_file_name("gearhead.server");
        if listening {
            std::fs::write(flag, b"").expect("server flag");
        } else {
            let _ = std::fs::remove_file(flag);
        }
    }

    /// Makes every `forward tcp:0` pick host port `port`: where a test's own listener (a
    /// [`FakeSettingsAgent`]) stands in for the guest socket forwarded to.
    pub fn forward_to(&self, port: u16) {
        std::fs::write(self.log.with_file_name("forward.fixed"), port.to_string()).expect("forward.fixed");
    }

    /// Makes the next `n` forwards fail as adb does for a host port another program took.
    pub fn ports_taken(&self, n: u32) {
        std::fs::write(self.log.with_file_name("forward.busy"), n.to_string()).expect("busy flag");
    }

    /// Makes adb unable to bind host ports `first` to `last`, as when emulators hold their console
    /// and adb sockets there (a farm: 5554 to 5682). Adds to what was set before.
    pub fn ports_bound(&self, first: u16, last: u16) {
        use std::io::Write;
        let mut f =
            std::fs::OpenOptions::new().create(true).append(true).open(self.log.with_file_name("forward.bound")).expect("bound flag");
        writeln!(f, "{first} {last}").expect("bound range");
    }

    /// The forwards adb holds now, as `adb forward --list` prints them (`<serial> tcp:<host>
    /// tcp:<device>`).
    pub fn forwards(&self) -> Vec<String> {
        std::fs::read_to_string(self.log.with_file_name("forwards")).unwrap_or_default().lines().map(str::to_owned).collect()
    }

    /// The reverses the devices hold now, `<serial> tcp:<device> tcp:<host>` per line (a reverse
    /// belongs to one device; `adb reverse --list` shows a device its own).
    pub fn reverses(&self) -> Vec<String> {
        std::fs::read_to_string(self.log.with_file_name("reverses")).unwrap_or_default().lines().map(str::to_owned).collect()
    }

    /// Makes `adb reverse tcp:<a> tcp:<b>` fail from now on, as it does when the device's adbd
    /// closes the stream.
    pub fn reverse_fails(&self) {
        std::fs::write(self.log.with_file_name("reverse.fail"), b"").expect("reverse flag");
    }

    /// What a Wear OS pairing reads from `serial` (`sim_android::wear`): `what` is `status` (the
    /// text `get-pairing-status` prints after its `Broadcasting:` line), `setting` and `prop` (the
    /// watch's companion choice), `abis`, `primer` (the line `logcat -T 1` prints first, after a buffer divider),
    /// `logcat` (the lines the pairing logs once the companion's activity starts), `refresh.fail` (the refresh broadcast fails, as when adb times out), `logcat.exit` (the log
    /// ends after them instead of staying open), `noactivity`
    /// (the companion has no `EmulatorActivity`: any text), or `pkg.<package>` (what `dumpsys
    /// package` greps: `versionCode=` and `versionName=` lines; a package without one isn't
    /// installed, and Play services without one is version 240000000).
    pub fn wear(&self, what: &str, serial: &str, text: &str) {
        std::fs::write(self.log.with_file_name(format!("wear.{what}.{serial}")), text).expect("wear flag");
    }

    /// What `adb devices -l` lists (its rows, without the header), as the physical phones a test
    /// plugs in.
    pub fn devices(&self, rows: &str) {
        std::fs::write(self.log.with_file_name("devices"), rows).expect("devices file");
    }

    /// What phone `serial` answers the getprop shell of `sim_android::physical` with: the API
    /// level, model and characteristics lines.
    pub fn props(&self, serial: &str, text: &str) {
        std::fs::write(self.log.with_file_name(format!("props.{serial}")), text).expect("props file");
    }

    /// Removes `wear.<what>.<serial>`: a guest state that a reboot ends (`root`, `gms.listen`).
    pub fn wear_clear(&self, what: &str, serial: &str) {
        let _ = std::fs::remove_file(self.log.with_file_name(format!("wear.{what}.{serial}")));
    }

    /// Whether `wear.<what>.<serial>` exists: a switch a test set, or a state the fake's guest made
    /// (`flag`, `row`, `gms.listen`).
    pub fn wear_has(&self, what: &str, serial: &str) -> bool {
        self.log.with_file_name(format!("wear.{what}.{serial}")).exists()
    }

    /// [`FakeAdb::wear`]`("status", ..)` as Play services prints it: the guest's own node (none
    /// when `local` is `None`: Play services isn't ready) and its peers `(node, connected,
    /// enabled)`.
    pub fn wear_status(&self, serial: &str, local: Option<&str>, peers: &[(&str, bool, bool)]) {
        let text = match local {
            None => "Broadcast completed: result=0\n".to_owned(),
            Some(local) => {
                let mut data = format!("Local:[{local}]");
                for (node, connected, enabled) in peers {
                    data.push_str(&format!("\nPeer:[{node},{connected},{enabled}]"));
                }
                format!("Broadcast completed: result=1, data=\"{data}\"\n")
            }
        };
        self.wear("status", serial, &text);
    }

    /// The companion's `[EMULATOR_PAIRING:<state>]` lines for each of `states`, in logcat's
    /// `threadtime` format, for [`FakeAdb::wear`]`("logcat", ..)`.
    pub fn wear_logcat(&self, serial: &str, states: &[&str]) {
        let lines: String = states
            .iter()
            .enumerate()
            .map(|(i, s)| format!("08-17 11:35:0{}.797   439  2734 I EmulatorActivity:[EMULATOR_PAIRING:{s}]\n", i % 10))
            .collect();
        self.wear("logcat", serial, &lines);
    }

    /// Adds `lines` to the log `adb logcat -v threadtime` streams from `serial` (what a running
    /// stream follows, and a new one starts with).
    pub fn logcat(&self, serial: &str, lines: &[&str]) {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.log.with_file_name(format!("logcat.{serial}")))
            .expect("logcat file");
        for line in lines {
            writeln!(f, "{line}").expect("logcat line");
        }
    }

    /// The pid of the last `adb logcat -v threadtime` started for `serial`, `None` before one.
    pub fn logcat_pid(&self, serial: &str) -> Option<u32> {
        std::fs::read_to_string(self.log.with_file_name(format!("logcat.pid.{serial}"))).ok()?.trim().parse().ok()
    }

    /// Makes the guest's `package-restrictions.xml` never change after a profile's disables, so
    /// the flush wait ends at its deadline.
    pub fn flush_stuck(&self) {
        std::fs::write(self.log.with_file_name("flush.stuck"), b"").expect("stuck flag");
    }

    /// Each invocation's arguments, in order, without the leading `-s <serial>`.
    pub fn calls(&self) -> Vec<String> {
        let text = std::fs::read_to_string(&self.log).unwrap_or_default();
        text.lines().map(|l| l.split_once(' ').and_then(|(_, rest)| rest.split_once(' ')).map_or(l, |(_, r)| r).to_owned()).collect()
    }

    /// Makes the fake answer as another kind of image from now on: `api34` (its `cmd audio` has
    /// no `adj-mute`, and only root's `cmd media_session volume --set` applies), `old-media` (no `cmd media_session volume`: only the `media` tool, as on
    /// API 29), `fixed-volume` (a volume set is ignored), `mute-ignored` (so is a mute).
    pub fn image(&self, kind: &str) {
        std::fs::write(self.log.with_file_name(kind), b"").expect("image flag");
    }

    /// Writes `bytes` as the file `name` beside the script: `hprof.sample` is what `am dumpheap`
    /// writes on the fake device (nothing without it).
    pub fn put(&self, name: &str, bytes: &[u8]) {
        std::fs::write(self.log.with_file_name(name), bytes).expect("fake file");
    }

    /// The file `name` beside the script, None when there is none.
    pub fn read(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.log.with_file_name(name)).ok()
    }

    /// Makes the fake a golden clone before its first `sms`: Google Messages is off for user 0 and
    /// the golden's marker (`emu_avd::golden::MESSAGES_OFF_MARKER`) is in the guest's
    /// `/data/local/tmp` (`guest-tmp/` beside the script).
    pub fn golden_messages_off(&self) {
        self.put("disabled", format!("package:{}\n", emu_avd::golden::MESSAGES).as_bytes());
        let tmp = self.log.with_file_name("guest-tmp");
        std::fs::create_dir_all(&tmp).expect("guest-tmp");
        std::fs::write(tmp.join("simee-messages-off"), b"").expect("marker");
    }

    /// Whether the golden's marker is still in the fake guest's `/data/local/tmp`.
    pub fn golden_marker(&self) -> bool {
        self.log.with_file_name("guest-tmp").join("simee-messages-off").exists()
    }

    /// Removes the file `name` beside the script that [`FakeAdb::put`] wrote.
    pub fn remove(&self, name: &str) {
        std::fs::remove_file(self.log.with_file_name(name)).expect("fake file");
    }

    /// Makes adb itself fail every call with `message` (exit 1, on stderr), as for a device that
    /// is offline, not found or unauthorized.
    pub fn adb_error(&self, message: &str) {
        std::fs::write(self.log.with_file_name("adb_error"), format!("{message}\n")).expect("adb_error");
    }

    /// Makes the guest have no root shell (`su`), as a google_play image.
    pub fn no_root(&self) {
        self.image("noroot");
    }

    /// Whether a CA simee added is in the fake guest's system store now.
    pub fn ca_trusted(&self) -> bool {
        std::fs::read_to_string(self.log.with_file_name("ca.added")).is_ok_and(|t| !t.trim().is_empty())
    }

    /// What a guest reboot does to the CA stores: simee's tmpfs goes and the boot id changes;
    /// the user store and simee's added list (in `/data`) stay.
    pub fn drop_ca_tmpfs(&self) {
        let _ = std::fs::remove_dir_all(self.log.with_file_name("ca.ovl"));
        let n: u32 =
            std::fs::read_to_string(self.log.with_file_name("boot_id.n")).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(1) + 1;
        std::fs::write(self.log.with_file_name("boot_id.n"), n.to_string()).expect("boot count");
        std::fs::write(self.log.with_file_name("boot_id"), format!("5a1c0f3e-0000-4000-8000-{n:012}\n")).expect("boot id");
    }

    /// What a build from before the added list left: the tmpfs holds the CAs, nothing lists them.
    pub fn forget_ca_added(&self) {
        let _ = std::fs::remove_file(self.log.with_file_name("ca.added"));
    }

    /// Mounts another tool's tmpfs (source `source`) over the fake guest's APEX store, on top of
    /// what is there.
    pub fn ca_mount_apex(&self, source: &str) {
        let path = self.log.with_file_name("ca.apexmounts");
        let mut t = std::fs::read_to_string(&path).unwrap_or_default();
        t.push_str(source);
        t.push('\n');
        std::fs::write(path, t).expect("apex mounts");
    }

    /// Unmounts the top mount over the fake guest's APEX store (another tool's going away).
    pub fn ca_unmount_apex(&self) {
        let mut mounts = self.ca_apex_mounts();
        mounts.pop();
        let t: String = mounts.iter().map(|m| format!("{m}\n")).collect();
        std::fs::write(self.log.with_file_name("ca.apexmounts"), t).expect("apex mounts");
    }

    /// Mounts another tool's tmpfs (source `source`) over the fake guest's system store, on top
    /// of simee's.
    pub fn ca_mount_system(&self, source: &str) {
        let path = self.log.with_file_name("ca.sysmounts");
        let mut t = std::fs::read_to_string(&path).unwrap_or_default();
        t.push_str(source);
        t.push('\n');
        std::fs::write(path, t).expect("system mounts");
    }

    /// Makes what simee installed look as an older simee left it (#1837): its tmpfs and its APEX
    /// binds under the source `tmpfs`, not `simee-ca`.
    pub fn ca_as_older_simee(&self) {
        std::fs::write(self.log.with_file_name("ca.ovl.src"), "tmpfs\n").expect("tmpfs source");
        let path = self.log.with_file_name("ca.apexmounts");
        let t = std::fs::read_to_string(&path).unwrap_or_default().replace("simee-ca", "tmpfs");
        std::fs::write(path, t).expect("apex mounts");
    }

    /// The fake guest's list of the CAs simee added.
    pub fn ca_added(&self) -> Vec<String> {
        std::fs::read_to_string(self.log.with_file_name("ca.added")).unwrap_or_default().lines().map(str::to_owned).collect()
    }

    /// The mounts over the fake guest's APEX store, bottom to top, by source.
    pub fn ca_apex_mounts(&self) -> Vec<String> {
        std::fs::read_to_string(self.log.with_file_name("ca.apexmounts")).unwrap_or_default().lines().map(str::to_owned).collect()
    }

    /// Whether the simee CA was left in the fake guest's Download folder (the manual path).
    pub fn ca_offered(&self) -> bool {
        self.log.with_file_name("ca.offered").exists()
    }

    /// Puts the file `name` holding `bytes` in the fake guest's store: `ca.img` (the image's
    /// system store), `ca.apex` (the Conscrypt APEX store; without it `ca.img` is both),
    /// `ca.user` (the user store) or `ca.off` (system CAs turned off).
    pub fn ca_file(&self, store: &str, name: &str, bytes: &[u8]) {
        let dir = self.log.with_file_name(store);
        std::fs::create_dir_all(&dir).expect("store");
        std::fs::write(dir.join(name), bytes).expect("ca file");
    }

    /// Makes the fake guest's store `store` an empty directory (`ca.apex`: an APEX store with no
    /// files, which Conscrypt passes over).
    pub fn ca_empty_dir(&self, store: &str) {
        let dir = self.log.with_file_name(store);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("store");
    }

    /// The bytes of the file `name` in the fake guest's store `store` (empty when there is none).
    pub fn ca_read(&self, store: &str, name: &str) -> Vec<u8> {
        std::fs::read(self.log.with_file_name(store).join(name)).unwrap_or_default()
    }

    /// The file names in the fake guest's store `store` (as [`FakeAdb::ca_file`] names them, or
    /// `ca.ovl`: simee's tmpfs), sorted.
    pub fn ca_names(&self, store: &str) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.log.with_file_name(store))
            .map(|r| r.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        v.sort();
        v
    }

    /// The fake guest's global HTTP proxy, if set.
    pub fn http_proxy(&self) -> Option<String> {
        std::fs::read_to_string(self.log.with_file_name("http_proxy")).ok().map(|s| s.trim().to_owned()).filter(|s| s != ":0")
    }
}

/// The fake adb: logs the call, then hands it to the script for its command (and, for `shell`, for the
/// first word of what it runs). Each part holds only the arms and helpers its calls need, as `sh`
/// parses a whole script before running any of it. See [`FAKE_ADB_PARTS`].
const FAKE_ADB: &str = r#"echo "$*" >> "${0%/*}/adb.log"
d="${0%/*}"
# The command word and, for `shell`, the first word of what it runs: each part holds only the
# arms its calls need: sh parses a script whole, and one script for every call was 78 KB. The
# directory is `${0%/*}`, not `$(dirname ...)`: each of those forks a process (~2.5 ms).
c="$1"; w="$2"; [ "$1" = "-s" ] && { c="$3"; w="$4"; }
# `adb_error` beside the script: adb itself fails, as for an offline or unauthorized device.
if [ -s "$d/adb_error" ]; then cat "$d/adb_error" >&2; exit 1; fi
case "$c" in
forward|reverse) exec "$d/adb-forward" "$@";;
shell)
  case "${w%% *}" in
    "'content'") exec "$d/adb-shell-content" "$@";;
    "am") exec "$d/adb-shell-am" "$@";;
    "appops") exec "$d/adb-shell-appops" "$@";;
    "cat") exec "$d/adb-shell-cat" "$@";;
    "cmd") exec "$d/adb-shell-cmd" "$@";;
    "dumpsys") exec "$d/adb-shell-dumpsys" "$@";;
    "echo") exec "$d/adb-shell-echo" "$@";;
    "getprop") exec "$d/adb-shell-getprop" "$@";;
    "input") exec "$d/adb-shell-input" "$@";;
    "m=/data/local/tmp/simee-messages-off;") exec "$d/adb-shell-messages-off" "$@";;
    "pm") exec "$d/adb-shell-pm" "$@";;
    "ps") exec "$d/adb-shell-ps" "$@";;
    "settings") exec "$d/adb-shell-settings" "$@";;
    "sh") exec "$d/adb-shell-sh" "$@";;
    "su") exec "$d/adb-shell-su" "$@";;
    *) exec "$d/adb-shell-misc" "$@";;
  esac;;
*) exec "$d/adb-cmd" "$@";;
esac
"#;

const ADB_SHELL_CONTENT: &str = r#"d="${0%/*}"
here="$d"
serial=""
[ "$1" = "-s" ] && serial="$2" && shift 2
# The network listings' tables: an API 36 guest's /proc/net, fds, ps and pm (trimmed).
net_owners() {
  printf '%s\n' '@net:ps' '  PID   UID USER           NAME' '    1     0 root           init' \
'  612  1000 system         system_server' ' 4321 10086 u0_a86         com.example.app' \
'@net:packages' 'package:com.example.app uid:10086' 'package:android uid:1000' 'package:com.android.settings uid:1000'
}
net_sockets() {
  printf '%s\n' '@net:root' '@net:tcp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 0F02000A:A1B2 2E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18002 2 0000000000000000 20 4 30 10 -1' \
'@net:tcp6' \
'  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 00000000000000000000000000000000:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 18003 1 0000000000000000 100 0 0 10 0' \
'   1: 0000000000000000FFFF00000F02000A:B000 0000000000000000FFFF00002E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18004 2 0000000000000000 20 4 30 10 -1' \
'@net:udp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops' \
'  100: 00000000:14E9 00000000:0000 07 00000000:00000000 00:00000000 00000000  1021        0 18005 2 0000000000000000 0' \
'@net:udp6'
  # `ss -tine`'s part, only when the listing asked for it (the shell command has `echo @net:ss;`).
  if [ "$ss" = 1 ]; then
    printf '%s\n' '@net:ss' \
'ESTAB 0 0 10.0.2.15:41394 216.58.46.46:443 uid:10086 ino:18002 sk:1a cgroup:/ <->' \
'	 cubic rto:204 rtt:3.1/1.5 mss:1448 cwnd:10 bytes_sent:2000 bytes_acked:1901 bytes_received:51200 segs_out:20 segs_in:60'
  fi
  printf '%s\n' '@net:fd' '/proc/612/fd:' 'lrwx------ 1 system system 64 2026-11-28 10:00 300 -> socket:[18003]' '' \
'/proc/4321/fd:' 'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 57 -> socket:[18002]' \
'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 58 -> socket:[18004]'
  net_owners
}
net_traffic() {
  printf '%s\n' '@net:bpf' 'BPF map status:' '  mAppUidStatsMap: OK' '  mStatsMapA: OK' 'TrafficController:' '  mAppUidStatsMap:' '    uid rxBytes rxPackets txBytes txPackets' \
'    1000 4096 10 2048 8' '    10086 123456 100 23456 50' '  mStatsMapA:'
  net_owners
}
case "$2" in
    # sim_android::malloc_debug: `setprop wrap.<pkg>` as root (`noroot` beside the script: no `su`),
    # the Android 12 fix's property (`zygote-loop`), `pidof` of every process, and the malloc_debug lines
    # of the log (`malloc.logcat`); `getprop wrap.` reads `wrap.stale` and fails with `wrap.unreadable`.
    *"setprop wrap."*)
      if [ -e "$d/noroot" ]; then echo "/system/bin/sh: su: inaccessible or not found" >&2; exit 127; fi
      case "$2" in *'""'*) rm -f "$d/wrap.stale";; esac;;
    # `/proc/<pid>/maps` as root: `malloc.maps` is what it holds, `maps.unreadable` fails the read.
    *"cat /proc/4321/maps")
      if [ -e "$d/noroot" ] || [ -e "$d/maps.unreadable" ]; then echo "cat: /proc/4321/maps: No such file or directory" >&2; exit 1; fi
      cat "$d/malloc.maps" 2>/dev/null || echo "7a1c000000-7a1c200000 r-xp 00000000 fd:05 1234  /apex/com.android.runtime/lib64/bionic/libc.so";;
    # `debuggerd -b <pid>` as root (#2972): `stacks.txt` beside the script is what it prints
    # (`stacks.unreadable`: it fails), else one thread waiting in its looper.
    *"debuggerd -b "*)
      if [ -e "$d/noroot" ] || [ -e "$d/stacks.unreadable" ]; then echo "debuggerd: failed to get process info: Permission denied" >&2; exit 1; fi
      cat "$d/stacks.txt" 2>/dev/null || printf '%s\n' '"main" sysTid=4321' '    #00 pc 00000000000b8658  /apex/com.android.runtime/lib64/bionic/libc.so (__epoll_pwait+8)';;
    # sim_android::net's socket listing, as root (google_apis has su), and its traffic counters.
    *"echo @net:fd;"*)
      case "$2" in *"echo @net:ss;"*) ss=1;; *) ss=0;; esac
      net_sockets;;
    *"mAppUidStatsMap"*) net_traffic;;
    # sim_api's `content` (#2476): a settings query lists two rows, any other provider is empty; a
    # write prints nothing; a call answers a Bundle; a provider the shell can't open throws (exit 0,
    # as the real command does).
    "'content' 'query' '--uri' 'content://secret'"*)
      printf 'java.lang.SecurityException: Permission Denial: opening provider\n\tat android.os.Binder.execTransact(Binder.java:1)\n';;
    "'content' 'query' '--uri' 'content://settings/system'"*)
      printf 'Row: 0 name=accelerometer_rotation, value=1\nRow: 1 name=font_scale, value=NULL\n';;
    "'content' 'query'"*) echo "No result found.";;
    "'content' 'call'"*) echo 'Result: Bundle[{success=true, result=[]}]';;
    "'content' "*) ;;
    *) echo "fake adb: unhandled: $2" >&2; exit 2;;
esac
"#;

const ADB_SHELL_AM: &str = r#"d="${0%/*}"
here="$d"
serial=""
[ "$1" = "-s" ] && serial="$2" && shift 2
# The network listings' tables: an API 36 guest's /proc/net, fds, ps and pm (trimmed).
net_owners() {
  printf '%s\n' '@net:ps' '  PID   UID USER           NAME' '    1     0 root           init' \
'  612  1000 system         system_server' ' 4321 10086 u0_a86         com.example.app' \
'@net:packages' 'package:com.example.app uid:10086' 'package:android uid:1000' 'package:com.android.settings uid:1000'
}
net_sockets() {
  printf '%s\n' '@net:root' '@net:tcp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 0F02000A:A1B2 2E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18002 2 0000000000000000 20 4 30 10 -1' \
'@net:tcp6' \
'  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 00000000000000000000000000000000:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 18003 1 0000000000000000 100 0 0 10 0' \
'   1: 0000000000000000FFFF00000F02000A:B000 0000000000000000FFFF00002E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18004 2 0000000000000000 20 4 30 10 -1' \
'@net:udp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops' \
'  100: 00000000:14E9 00000000:0000 07 00000000:00000000 00:00000000 00000000  1021        0 18005 2 0000000000000000 0' \
'@net:udp6'
  # `ss -tine`'s part, only when the listing asked for it (the shell command has `echo @net:ss;`).
  if [ "$ss" = 1 ]; then
    printf '%s\n' '@net:ss' \
'ESTAB 0 0 10.0.2.15:41394 216.58.46.46:443 uid:10086 ino:18002 sk:1a cgroup:/ <->' \
'	 cubic rto:204 rtt:3.1/1.5 mss:1448 cwnd:10 bytes_sent:2000 bytes_acked:1901 bytes_received:51200 segs_out:20 segs_in:60'
  fi
  printf '%s\n' '@net:fd' '/proc/612/fd:' 'lrwx------ 1 system system 64 2026-11-28 10:00 300 -> socket:[18003]' '' \
'/proc/4321/fd:' 'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 57 -> socket:[18002]' \
'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 58 -> socket:[18004]'
  net_owners
}
net_traffic() {
  printf '%s\n' '@net:bpf' 'BPF map status:' '  mAppUidStatsMap: OK' '  mStatsMapA: OK' 'TrafficController:' '  mAppUidStatsMap:' '    uid rxBytes rxPackets txBytes txPackets' \
'    1000 4096 10 2048 8' '    10086 123456 100 23456 50' '  mStatsMapA:'
  net_owners
}
case "$2" in
    # sim_android::wear: Play services' pairing broadcasts, the watch's companion choice, the
    # package versions and the companion's activity, answered per serial from `wear.<what>.<serial>`
    # files beside the script (FakeAdb::wear). Text here is spelled out, not shared with the code.
    "am broadcast -a com.google.android.gms.wearable.EMULATOR --es operation get-pairing-status")
      echo "Broadcasting: Intent { act=com.google.android.gms.wearable.EMULATOR flg=0x400000 (has extras) }"
      # Wakes Play services: with the flag set the table exists, and with the row too it listens.
      # `wear.needsrestart`: Wear reads the flag only when Play services starts (a force-stop first).
      if [ -e "$d/wear.upgrading.$serial" ] && [ ! -e "$d/wear.upgrade.stuck.$serial" ]; then
        rm -f "$d/wear.upgrading.$serial"; touch "$d/wear.upgraded.$serial"
      fi
      if [ -e "$d/wear.flag.$serial" ] && [ ! -e "$d/wear.needsrestart.$serial" ]; then
        rm -f "$d/wear.nodb.$serial"
        [ -e "$d/wear.row.$serial" ] && touch "$d/wear.gms.listen.$serial"
      fi
      if [ -e "$d/wear.status.$serial" ]; then cat "$d/wear.status.$serial"
      else echo "Broadcast completed: result=1, data=\"Local:[node-$serial]\""; fi;;
    "am broadcast -a com.google.android.gms.wearable.EMULATOR --es operation refresh-emulator-connection")
      if [ -e "$d/wear.refresh.fail.$serial" ]; then echo "error: closed" >&2; exit 1; fi
      printf 'Broadcasting: Intent { act=com.google.android.gms.wearable.EMULATOR flg=0x400000 (has extras) }\nBroadcast completed: result=1, data="Emulator connection refresh succeeded."\n';;
    "am force-stop com.google.android.gms") rm -f "$d/wear.gms.listen.$serial" "$d/wear.needsrestart.$serial";;
    "am start -n "*"/.EmulatorActivity --es emulator-name "*)
      comp=${2#am start -n }; comp=${comp%%/*}
      echo "Starting: Intent { cmp=$comp/.EmulatorActivity (has extras) }"
      if [ -e "$d/wear.noactivity.$serial" ]; then
        printf 'Error type 3\nError: Activity class {%s/%s.EmulatorActivity} does not exist.\n' "$comp" "$comp"
      elif [ -e "$d/wear.logcat.listening.$serial" ]; then touch "$d/wear.logcat.go.$serial"; fi;;
    # Device state (#418): settings and SystemUI's demo broadcasts succeed, com.example.app is in
    # the foreground, and a trim-memory signal reaches it.
    "am broadcast -a com.android.systemui.demo "*) printf 'Broadcasting: Intent { act=com.android.systemui.demo flg=0x400000 (has extras) }\nBroadcast completed: result=0\n';;
    "am get-current-user")
      if [ -e "$d/users.nocurrent" ]; then printf 'usage: am [subcommand] [options]\n'; exit 0; fi
      cat "$d/users.current" 2>/dev/null || echo 0;;
    "am start "*" --windowingMode "*)
      echo "$2" >> "$d/wm.log"
      if [ -e "$d/wm.refuse" ]; then printf 'Starting: Intent { }\nError type 3\nError: Activity class does not exist.\n'; exit 0; fi
      [ -e "$d/activities.mode${2##* }" ] && cp "$d/activities.mode${2##* }" "$d/activities.dump"
      printf 'Starting: Intent { act=android.intent.action.MAIN cmp=com.example.app/.MainActivity }\nWarning: Activity not started, its current task has been brought to the front\n';;
    "am task resize "*) echo "$2" >> "$d/wm.log"; [ -e "$d/activities.resized" ] && cp "$d/activities.resized" "$d/activities.dump"; true;;
    "am broadcast -a com.google.android.wearable.app.DEBUG_S"*)
      echo "$2" >> "$d/wear.log"
      if [ -e "$d/wear.old" ]; then printf 'Broadcasting: Intent { }\nBroadcast completed: result=0\n'
      elif [ -e "$d/wear.refuse" ]; then printf 'Broadcast completed: result=3, data="A complication slot is required."\n'
      else case "$2" in *add-tile*) printf 'Broadcast completed: result=1, data="Index=[2]"\n';; *) printf 'Broadcast completed: result=1\n';; esac; fi;;
    # `intent` (#2440): a broadcast to `x.FAIL` is refused as a protected one; a
    # service named `.Gone` isn't found.
    "am broadcast "*"x.FAIL"*) echo "java.lang.SecurityException: Permission Denial: not allowed to send broadcast x.FAIL from pid=1, uid=2000";;
    "am startservice "*".Gone"*) echo "Error: Not found; no service started.";;
    "am startservice "*) printf 'Starting service: Intent { cmp=com.example.app/.Sync }\n';;
    "am send-trim-memory com.example.app RUNNING_CRITICAL") ;;
    # sim_android::malloc_debug: `setprop wrap.<pkg>` as root (`noroot` beside the script: no `su`),
    # the Android 12 fix's property (`zygote-loop`), `pidof` of every process, and the malloc_debug lines
    # of the log (`malloc.logcat`); `getprop wrap.` reads `wrap.stale` and fails with `wrap.unreadable`.
    *"setprop wrap."*)
      if [ -e "$d/noroot" ]; then echo "/system/bin/sh: su: inaccessible or not found" >&2; exit 127; fi
      case "$2" in *'""'*) rm -f "$d/wrap.stale";; esac;;
    # `/proc/<pid>/maps` as root: `malloc.maps` is what it holds, `maps.unreadable` fails the read.
    *"cat /proc/4321/maps")
      if [ -e "$d/noroot" ] || [ -e "$d/maps.unreadable" ]; then echo "cat: /proc/4321/maps: No such file or directory" >&2; exit 1; fi
      cat "$d/malloc.maps" 2>/dev/null || echo "7a1c000000-7a1c200000 r-xp 00000000 fd:05 1234  /apex/com.android.runtime/lib64/bionic/libc.so";;
    "am start"*"com.example.crash/.Gone"*)
      printf 'Starting: Intent { act=android.intent.action.MAIN cat=[android.intent.category.LAUNCHER] cmp=com.example.crash/.Gone }\nError type 3\nError: Activity class {com.example.crash/com.example.crash.Gone} does not exist.\n';;
    "am start"*"android.intent.action.VIEW"*"nowhere://"*)
      printf 'Starting: Intent { act=android.intent.action.VIEW dat=nowhere://x }\nError: Activity not started, unable to resolve Intent { act=android.intent.action.VIEW dat=nowhere://x flg=0x10000000 }\n';;
    "am start"*"android.intent.action.VIEW"*) printf 'Starting: Intent { act=android.intent.action.VIEW dat=https://example.com/ }\n';;
    # The nth `am start` takes its `LaunchState` and `TotalTime` from line n of `start.states` and
    # `start.times` (beside the script), COLD and 812 where there are none.
    "am start"*)
      n=$(( $(cat "$d/start.n" 2>/dev/null || echo 0) + 1 )); echo $n > "$d/start.n"
      st=$(sed -n "${n}p" "$d/start.states" 2>/dev/null); tt=$(sed -n "${n}p" "$d/start.times" 2>/dev/null)
      printf 'Starting: Intent { act=android.intent.action.MAIN cat=[android.intent.category.LAUNCHER] cmp=com.example.app/.MainActivity }\nStatus: ok\nLaunchState: %s\nActivity: com.example.app/.MainActivity\nTotalTime: %s\nWaitTime: %s\nComplete\n' "${st:-COLD}" "${tt:-812}" "$(( ${tt:-812} + 8 ))";;
    "am force-stop com.example.hang") echo $$ > "${0%/*}/hang.pid"; exec sleep 10;;
    "am force-stop "*) ;;
    # `debuggerd -b <pid>` as root (#2972): `stacks.txt` beside the script is what it prints
    # (`stacks.unreadable`: it fails), else one thread waiting in its looper.
    *"debuggerd -b "*)
      if [ -e "$d/noroot" ] || [ -e "$d/stacks.unreadable" ]; then echo "debuggerd: failed to get process info: Permission denied" >&2; exit 1; fi
      cat "$d/stacks.txt" 2>/dev/null || printf '%s\n' '"main" sysTid=4321' '    #00 pc 00000000000b8658  /apex/com.android.runtime/lib64/bionic/libc.so (__epoll_pwait+8)';;
    "am dumpheap "*)
      set -- $2; shift 2
      [ "$1" = -g ] && shift
      native=0; [ "$1" = -n ] && { native=1; shift; }
      # What Android 10 and later print for a refusal (BasicShellCommandHandler): a blank line, the
      # header and the exception; ART's own failure is `HEAP DUMP FAILED`. Both exit -1 (255).
      if [ "$1" = 4400 ]; then
        printf '\nException occurred while executing '"'dumpheap'"':\njava.lang.SecurityException: Process not debuggable: com.example.app:remote\n\tat com.android.server.am.ActivityManagerService.dumpHeap(ActivityManagerService.java:15432)\n\tat com.android.server.am.ActivityManagerShellCommand.runDumpHeap(ActivityManagerShellCommand.java:1118)\n' >&2
        exit 255
      fi
      if [ "$1" = 4500 ]; then echo "HEAP DUMP FAILED on process com.google.android.gms.persistent." >&2; exit 255; fi
      mkdir -p "$d/device$(dirname "$2")"
      if [ $native = 1 ]; then
        # `-n`: malloc_debug's text dump, `nativeheap.sample` beside the script (an empty file without it:
        # the process has no malloc_debug; `nativeheap.hang`: a deadlocked app's dump never returns).
        if [ -e "$d/nativeheap.hang" ]; then exec sleep 10; fi
        if [ -e "$d/nativeheap.sample" ]; then cp "$d/nativeheap.sample" "$d/device$2"; else : > "$d/device$2"; fi
        exit 0
      fi
      if [ -e "$d/hprof.sample" ] && [ -e "$d/slowdump" ]; then
        # Android 9 and older: the command returns at once and the file is written afterwards.
        half=$(( $(wc -c < "$d/hprof.sample") / 2 ))
        head -c "$half" "$d/hprof.sample" > "$d/device$2"
        ( sleep 0.4; cp "$d/hprof.sample" "$d/device$2" ) >/dev/null 2>&1 &
        exit 0
      fi
      [ -e "$d/hprof.sample" ] && cp "$d/hprof.sample" "$d/device$2"
      printf 'File: %s\nWaiting for dump to finish...\n' "$2";;
    "am compat "*|"cmd activity compat "*)
      set -- $2; shift 2
      [ "$1" = compat ] && shift
      case "$1" in
        enable) printf 'Enabled change %s for %s.\n' "$2" "$3";;
        disable) printf 'Disabled change %s for %s.\n' "$2" "$3";;
        reset) printf 'Reset change %s for %s.\n' "$2" "$3";;
        reset-all) printf 'Reset all compat changes for %s.\n' "$2";;
        *) echo "Unknown command: $1";;
      esac;;
    "am broadcast -a android.intent.action.AIRPLANE_MODE"*) echo "Broadcast completed: result=0";;
    "am broadcast -a 'android.intent.action.BOOT_COMPLETED'"*)
      printf 'Broadcasting: Intent { act=android.intent.action.BOOT_COMPLETED flg=0x400000 }\nSecurity exception: Permission Denial: not allowed to send broadcast android.intent.action.BOOT_COMPLETED from pid=7001, uid=2000\n\njava.lang.SecurityException: Permission Denial: not allowed to send broadcast android.intent.action.BOOT_COMPLETED from pid=7001, uid=2000\n' >&2; exit 255;;
    "am broadcast -a '"*) printf 'Broadcasting: Intent { flg=0x400000 }\nBroadcast completed: result=0\n';;
    # sim_android::net's socket listing, as root (google_apis has su), and its traffic counters.
    *"echo @net:fd;"*)
      case "$2" in *"echo @net:ss;"*) ss=1;; *) ss=0;; esac
      net_sockets;;
    *"mAppUidStatsMap"*) net_traffic;;
    *) echo "fake adb: unhandled: $2" >&2; exit 2;;
esac
"#;

const ADB_SHELL_APPOPS: &str = r#"d="${0%/*}"
here="$d"
serial=""
[ "$1" = "-s" ] && serial="$2" && shift 2
# The network listings' tables: an API 36 guest's /proc/net, fds, ps and pm (trimmed).
net_owners() {
  printf '%s\n' '@net:ps' '  PID   UID USER           NAME' '    1     0 root           init' \
'  612  1000 system         system_server' ' 4321 10086 u0_a86         com.example.app' \
'@net:packages' 'package:com.example.app uid:10086' 'package:android uid:1000' 'package:com.android.settings uid:1000'
}
net_sockets() {
  printf '%s\n' '@net:root' '@net:tcp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 0F02000A:A1B2 2E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18002 2 0000000000000000 20 4 30 10 -1' \
'@net:tcp6' \
'  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 00000000000000000000000000000000:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 18003 1 0000000000000000 100 0 0 10 0' \
'   1: 0000000000000000FFFF00000F02000A:B000 0000000000000000FFFF00002E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18004 2 0000000000000000 20 4 30 10 -1' \
'@net:udp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops' \
'  100: 00000000:14E9 00000000:0000 07 00000000:00000000 00:00000000 00000000  1021        0 18005 2 0000000000000000 0' \
'@net:udp6'
  # `ss -tine`'s part, only when the listing asked for it (the shell command has `echo @net:ss;`).
  if [ "$ss" = 1 ]; then
    printf '%s\n' '@net:ss' \
'ESTAB 0 0 10.0.2.15:41394 216.58.46.46:443 uid:10086 ino:18002 sk:1a cgroup:/ <->' \
'	 cubic rto:204 rtt:3.1/1.5 mss:1448 cwnd:10 bytes_sent:2000 bytes_acked:1901 bytes_received:51200 segs_out:20 segs_in:60'
  fi
  printf '%s\n' '@net:fd' '/proc/612/fd:' 'lrwx------ 1 system system 64 2026-11-28 10:00 300 -> socket:[18003]' '' \
'/proc/4321/fd:' 'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 57 -> socket:[18002]' \
'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 58 -> socket:[18004]'
  net_owners
}
net_traffic() {
  printf '%s\n' '@net:bpf' 'BPF map status:' '  mAppUidStatsMap: OK' '  mStatsMapA: OK' 'TrafficController:' '  mAppUidStatsMap:' '    uid rxBytes rxPackets txBytes txPackets' \
'    1000 4096 10 2048 8' '    10086 123456 100 23456 50' '  mStatsMapA:'
  net_owners
}
case "$2" in
    # `app_ops` (#2472): one file `appops.<OP>` beside the script per op the app has set, holding
    # its package mode, and `uidops.<OP>` per op set for its uid, printed first as AppOpsService's
    # shell does on API 36 (`Uid mode: ` before the first only); `NOPE` is an op the device doesn't know (an error on a
    # zero exit, as `appops` does it). `notification_policy`: `notif.listeners` and `notif.dnd`
    # hold one entry a line: the listeners joined by their secure setting, the do-not-disturb
    # grants by `dumpsys notification`'s condition providers (an API 36 device leaves the setting
    # unset, #2932; `notif.dnd-setting` lists them in the setting instead, and the dump without
    # the condition providers); `notif.log` lists the
    # commands run; `perm.post` is POST_NOTIFICATIONS' grant once `pm` set it (a revoke also sets
    # the uid's op to ignore and the app's importance to NONE, as an API 36 device does);
    # `notif.importance` overrides that importance; `notif.broken` fails the dump.
    "appops get 'com.example.app'")
      ls "$d" | grep -Eq '^(appops\.[A-Z]|uidops\.)' || { echo "No operations."; exit 0; }
      pre="Uid mode: "; for f in "$d"/uidops.*; do [ -e "$f" ] && { echo "$pre${f##*uidops.}: $(cat "$f")"; pre=; }; done
      for f in "$d"/appops.[A-Z]*; do [ -e "$f" ] && echo "${f##*appops.}: $(cat "$f"); time=+1m ago"; done; true;;
    "appops get 'com.example.app' "*)
      op=$(echo "${2##* }" | tr -d "'" | sed 's/^android://' | tr a-z A-Z)
      [ "$op" = NOPE ] && { printf 'Error: Unknown operation string: NOPE\n'; exit 0; }
      [ -e "$d/uidops.$op" ] && echo "Uid mode: $op: $(cat "$d/uidops.$op")"
      if [ -e "$d/appops.$op" ]; then echo "$op: $(cat "$d/appops.$op"); time=+1m ago"
      elif [ ! -e "$d/uidops.$op" ]; then echo "No operations."; fi; true;;
    "appops set 'com.example.app' "*)
      rest=${2#appops set \'com.example.app\' }
      op=$(echo "${rest%% *}" | tr -d "'" | sed 's/^android://' | tr a-z A-Z); mode=$(echo "${rest##* }" | tr -d "'")
      [ "$op" = NOPE ] && { printf 'Error: Unknown operation string: NOPE\n'; exit 0; }
      if [ -e "$d/appops.stuck" ]; then exit 0; fi
      echo "$2" >> "$d/appops.log"; echo "$mode" > "$d/appops.$op";;
    "appops "*) printf 'Package com.missing.app not found\n';;
    # sim_android::malloc_debug: `setprop wrap.<pkg>` as root (`noroot` beside the script: no `su`),
    # the Android 12 fix's property (`zygote-loop`), `pidof` of every process, and the malloc_debug lines
    # of the log (`malloc.logcat`); `getprop wrap.` reads `wrap.stale` and fails with `wrap.unreadable`.
    *"setprop wrap."*)
      if [ -e "$d/noroot" ]; then echo "/system/bin/sh: su: inaccessible or not found" >&2; exit 127; fi
      case "$2" in *'""'*) rm -f "$d/wrap.stale";; esac;;
    # `/proc/<pid>/maps` as root: `malloc.maps` is what it holds, `maps.unreadable` fails the read.
    *"cat /proc/4321/maps")
      if [ -e "$d/noroot" ] || [ -e "$d/maps.unreadable" ]; then echo "cat: /proc/4321/maps: No such file or directory" >&2; exit 1; fi
      cat "$d/malloc.maps" 2>/dev/null || echo "7a1c000000-7a1c200000 r-xp 00000000 fd:05 1234  /apex/com.android.runtime/lib64/bionic/libc.so";;
    # `debuggerd -b <pid>` as root (#2972): `stacks.txt` beside the script is what it prints
    # (`stacks.unreadable`: it fails), else one thread waiting in its looper.
    *"debuggerd -b "*)
      if [ -e "$d/noroot" ] || [ -e "$d/stacks.unreadable" ]; then echo "debuggerd: failed to get process info: Permission denied" >&2; exit 1; fi
      cat "$d/stacks.txt" 2>/dev/null || printf '%s\n' '"main" sysTid=4321' '    #00 pc 00000000000b8658  /apex/com.android.runtime/lib64/bionic/libc.so (__epoll_pwait+8)';;
    # sim_android::net's socket listing, as root (google_apis has su), and its traffic counters.
    *"echo @net:fd;"*)
      case "$2" in *"echo @net:ss;"*) ss=1;; *) ss=0;; esac
      net_sockets;;
    *"mAppUidStatsMap"*) net_traffic;;
    *) echo "fake adb: unhandled: $2" >&2; exit 2;;
esac
"#;

const ADB_SHELL_CAT: &str = r#"d="${0%/*}"
here="$d"
serial=""
[ "$1" = "-s" ] && serial="$2" && shift 2
# The network listings' tables: an API 36 guest's /proc/net, fds, ps and pm (trimmed).
net_owners() {
  printf '%s\n' '@net:ps' '  PID   UID USER           NAME' '    1     0 root           init' \
'  612  1000 system         system_server' ' 4321 10086 u0_a86         com.example.app' \
'@net:packages' 'package:com.example.app uid:10086' 'package:android uid:1000' 'package:com.android.settings uid:1000'
}
net_sockets() {
  printf '%s\n' '@net:root' '@net:tcp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 0F02000A:A1B2 2E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18002 2 0000000000000000 20 4 30 10 -1' \
'@net:tcp6' \
'  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 00000000000000000000000000000000:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 18003 1 0000000000000000 100 0 0 10 0' \
'   1: 0000000000000000FFFF00000F02000A:B000 0000000000000000FFFF00002E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18004 2 0000000000000000 20 4 30 10 -1' \
'@net:udp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops' \
'  100: 00000000:14E9 00000000:0000 07 00000000:00000000 00:00000000 00000000  1021        0 18005 2 0000000000000000 0' \
'@net:udp6'
  # `ss -tine`'s part, only when the listing asked for it (the shell command has `echo @net:ss;`).
  if [ "$ss" = 1 ]; then
    printf '%s\n' '@net:ss' \
'ESTAB 0 0 10.0.2.15:41394 216.58.46.46:443 uid:10086 ino:18002 sk:1a cgroup:/ <->' \
'	 cubic rto:204 rtt:3.1/1.5 mss:1448 cwnd:10 bytes_sent:2000 bytes_acked:1901 bytes_received:51200 segs_out:20 segs_in:60'
  fi
  printf '%s\n' '@net:fd' '/proc/612/fd:' 'lrwx------ 1 system system 64 2026-11-28 10:00 300 -> socket:[18003]' '' \
'/proc/4321/fd:' 'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 57 -> socket:[18002]' \
'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 58 -> socket:[18004]'
  net_owners
}
net_traffic() {
  printf '%s\n' '@net:bpf' 'BPF map status:' '  mAppUidStatsMap: OK' '  mStatsMapA: OK' 'TrafficController:' '  mAppUidStatsMap:' '    uid rxBytes rxPackets txBytes txPackets' \
'    1000 4096 10 2048 8' '    10086 123456 100 23456 50' '  mStatsMapA:'
  net_owners
}
case "$2" in
    # sim_android::malloc_debug: `setprop wrap.<pkg>` as root (`noroot` beside the script: no `su`),
    # the Android 12 fix's property (`zygote-loop`), `pidof` of every process, and the malloc_debug lines
    # of the log (`malloc.logcat`); `getprop wrap.` reads `wrap.stale` and fails with `wrap.unreadable`.
    *"setprop wrap."*)
      if [ -e "$d/noroot" ]; then echo "/system/bin/sh: su: inaccessible or not found" >&2; exit 127; fi
      case "$2" in *'""'*) rm -f "$d/wrap.stale";; esac;;
    # `/proc/<pid>/maps` as root: `malloc.maps` is what it holds, `maps.unreadable` fails the read.
    *"cat /proc/4321/maps")
      if [ -e "$d/noroot" ] || [ -e "$d/maps.unreadable" ]; then echo "cat: /proc/4321/maps: No such file or directory" >&2; exit 1; fi
      cat "$d/malloc.maps" 2>/dev/null || echo "7a1c000000-7a1c200000 r-xp 00000000 fd:05 1234  /apex/com.android.runtime/lib64/bionic/libc.so";;
    "cat /data/local/tmp/simee-media-mute") cat "$here/media-mute" 2>/dev/null || { echo "cat: /data/local/tmp/simee-media-mute: No such file or directory" >&2; exit 1; };;
    # `debuggerd -b <pid>` as root (#2972): `stacks.txt` beside the script is what it prints
    # (`stacks.unreadable`: it fails), else one thread waiting in its looper.
    *"debuggerd -b "*)
      if [ -e "$d/noroot" ] || [ -e "$d/stacks.unreadable" ]; then echo "debuggerd: failed to get process info: Permission denied" >&2; exit 1; fi
      cat "$d/stacks.txt" 2>/dev/null || printf '%s\n' '"main" sysTid=4321' '    #00 pc 00000000000b8658  /apex/com.android.runtime/lib64/bionic/libc.so (__epoll_pwait+8)';;
    "cat /data/local/tmp/simee-"*".txt") cat "$d/device${2#cat }";;
    "cat /proc/net/tcp /proc/net/tcp6")
      echo '  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode'
      echo '   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 1 1 0'
      [ -e "$d/gearhead.server" ] && echo '   1: 00000000:149D 00000000:0000 0A 00000000:00000000 00:00000000 00000000 10170        0 2 1 0'
      true;;
    "cat /proc/sys/kernel/random/boot_id") cat "$d/boot_id" 2>/dev/null || echo 5a1c0f3e-0000-4000-8000-000000000001;;
    # sim_android::net's socket listing, as root (google_apis has su), and its traffic counters.
    *"echo @net:fd;"*)
      case "$2" in *"echo @net:ss;"*) ss=1;; *) ss=0;; esac
      net_sockets;;
    *"mAppUidStatsMap"*) net_traffic;;
    *) echo "fake adb: unhandled: $2" >&2; exit 2;;
esac
"#;

const ADB_SHELL_CMD: &str = r#"d="${0%/*}"
here="$d"
serial=""
[ "$1" = "-s" ] && serial="$2" && shift 2
# The media stream's volume index (0..25, 5 at first) and mute, kept beside the script.
music_volume() { cat "$here/music.volume" 2>/dev/null || echo 5; }
# What the guest's VolumeCtrl (`cmd media_session volume`, `media volume`) prints for --stream 3.
volume_ctrl() {
  printf '[V] will control stream=3\n'
  case "$1" in
    "--stream 3 --get") ;;
    "--stream 3 --set "*" --get")
      n=${1#--stream 3 --set }; n=${n% --get}
      if [ "$n" -gt 25 ] 2>/dev/null || [ "$n" -lt 0 ] 2>/dev/null; then
        printf '[V] will set volume\n[V] will get volume\n[V] Connecting to AudioService\n'
        echo "Error: invalid volume index $n for stream 3 (should be in [0..25])" >&2; return 0
      fi
      # API 34's AudioService refuses the shell's VolumeCtrl (it notes AUDIO_MEDIA_VOLUME for the
      # package com.android.server.media on uid 2000, which fails) and logs it; root's goes through.
      # An index of 0 mutes the stream and any other unmutes it, as AudioService does.
      if [ ! -e "$here/fixed-volume" ] && { [ ! -e "$here/api34" ] || [ "$root" = 1 ]; }; then
        echo "$n" > "$here/music.volume"
        if [ "$n" = 0 ]; then touch "$here/music.muted"; else rm -f "$here/music.muted"; fi
      fi
      printf '[V] will set volume\n';;
    *) echo "fake adb: unhandled volume: $1" >&2; return 2;;
  esac
  printf '[V] will get volume\n[V] Connecting to AudioService\n[V] volume is %s in range [0..25]\n' "$(music_volume)"
}
# The network listings' tables: an API 36 guest's /proc/net, fds, ps and pm (trimmed).
net_owners() {
  printf '%s\n' '@net:ps' '  PID   UID USER           NAME' '    1     0 root           init' \
'  612  1000 system         system_server' ' 4321 10086 u0_a86         com.example.app' \
'@net:packages' 'package:com.example.app uid:10086' 'package:android uid:1000' 'package:com.android.settings uid:1000'
}
net_sockets() {
  printf '%s\n' '@net:root' '@net:tcp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 0F02000A:A1B2 2E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18002 2 0000000000000000 20 4 30 10 -1' \
'@net:tcp6' \
'  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 00000000000000000000000000000000:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 18003 1 0000000000000000 100 0 0 10 0' \
'   1: 0000000000000000FFFF00000F02000A:B000 0000000000000000FFFF00002E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18004 2 0000000000000000 20 4 30 10 -1' \
'@net:udp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops' \
'  100: 00000000:14E9 00000000:0000 07 00000000:00000000 00:00000000 00000000  1021        0 18005 2 0000000000000000 0' \
'@net:udp6'
  # `ss -tine`'s part, only when the listing asked for it (the shell command has `echo @net:ss;`).
  if [ "$ss" = 1 ]; then
    printf '%s\n' '@net:ss' \
'ESTAB 0 0 10.0.2.15:41394 216.58.46.46:443 uid:10086 ino:18002 sk:1a cgroup:/ <->' \
'	 cubic rto:204 rtt:3.1/1.5 mss:1448 cwnd:10 bytes_sent:2000 bytes_acked:1901 bytes_received:51200 segs_out:20 segs_in:60'
  fi
  printf '%s\n' '@net:fd' '/proc/612/fd:' 'lrwx------ 1 system system 64 2026-11-28 10:00 300 -> socket:[18003]' '' \
'/proc/4321/fd:' 'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 57 -> socket:[18002]' \
'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 58 -> socket:[18004]'
  net_owners
}
net_traffic() {
  printf '%s\n' '@net:bpf' 'BPF map status:' '  mAppUidStatsMap: OK' '  mStatsMapA: OK' 'TrafficController:' '  mAppUidStatsMap:' '    uid rxBytes rxPackets txBytes txPackets' \
'    1000 4096 10 2048 8' '    10086 123456 100 23456 50' '  mStatsMapA:'
  net_owners
}
case "$2" in
    "cmd jobscheduler run -f com.example.app "*) echo "Running job [FORCED]";;
    "cmd jobscheduler run com.example.app 7") echo "Running job";;
    "cmd jobscheduler run com.example.app "*) echo "Job not ready (constraints unsatisfied); use -f to force";;
    "cmd jobscheduler run "*) echo "Package not found";;
    "cmd notification allow_listener "*)
      echo "$2" >> "$d/notif.log"; c=$(echo "${2##* }" | tr -d "'")
      case "$c" in *Gone*) printf 'java.lang.IllegalArgumentException: Unknown component\n'; exit 0;; esac
      echo "$c" >> "$d/notif.listeners";;
    "cmd notification disallow_listener "*)
      echo "$2" >> "$d/notif.log"; c=$(echo "${2##* }" | tr -d "'")
      [ -e "$d/notif.listeners" ] && { grep -vx "$c" "$d/notif.listeners" > "$d/notif.tmp"; mv "$d/notif.tmp" "$d/notif.listeners"; }; true;;
    "cmd notification allow_dnd "*) echo "$2" >> "$d/notif.log"; echo "${2##* }" | tr -d "'" >> "$d/notif.dnd";;
    "cmd notification disallow_dnd "*)
      echo "$2" >> "$d/notif.log"; c=$(echo "${2##* }" | tr -d "'")
      [ -e "$d/notif.dnd" ] && { grep -vx "$c" "$d/notif.dnd" > "$d/notif.tmp"; mv "$d/notif.tmp" "$d/notif.dnd"; }; true;;
    # `notifications` and `notification_post` (#2471): a post is a `tag~title~text` line of
    # `notif.posted` (the same tag replaces its line; `notif.nopost` makes `cmd` print an error on a
    # zero exit; `notif.silent` accepts and lists nothing); the dump lists them as the shell's own.
    "cmd notification post "*)
      line=$2; [ -e "$d/notif.nopost" ] && { printf 'Error: notification service not ready\n'; exit 0; }
      echo "$line" >> "$d/notif.log"; [ -e "$d/notif.silent" ] && exit 0
      eval "set -- ${line#cmd notification post }"; t=; [ "$1" = -t ] && { t=$2; shift 2; }
      [ -e "$d/notif.posted" ] && { awk -F'~' -v k="$1" '$1!=k' "$d/notif.posted" > "$d/notif.tmp"; mv "$d/notif.tmp" "$d/notif.posted"; }
      printf '%s~%s~%s\n' "$1" "$t" "$2" >> "$d/notif.posted"; echo "Posted: Notification(channel=shell_cmd)";;
    "cmd package query-activities --brief --components -a android.intent.action.MAIN -c android.intent.category.LAUNCHER com.example.app") echo 'com.example.app/.MainActivity';;
    "cmd package query-activities --brief --components -a android.intent.action.MAIN -c android.intent.category.LAUNCHER com.example.crash") echo 'com.example.crash/.Gone';;
    "cmd package query-activities --brief --components -a android.intent.action.MAIN -c android.intent.category.LAUNCHER com.example.svc") echo 'com.example.svc/.Main';;
    "cmd package query-activities --brief --components -a android.intent.action.MAIN -c android.intent.category.LAUNCHER com.example.late") echo 'com.example.late/.Main';;
    "cmd package query-activities --brief --components -a android.intent.action.MAIN -c android.intent.category.LAUNCHER com.example.leaky")
      printf 'com.example.leaky/.MainActivity\ncom.example.leaky/leakcanary.internal.activity.LeakLauncherActivity\n';;
    "cmd package query-activities"*) echo "No activities found";;
    # sim_android::malloc_debug: `setprop wrap.<pkg>` as root (`noroot` beside the script: no `su`),
    # the Android 12 fix's property (`zygote-loop`), `pidof` of every process, and the malloc_debug lines
    # of the log (`malloc.logcat`); `getprop wrap.` reads `wrap.stale` and fails with `wrap.unreadable`.
    *"setprop wrap."*)
      if [ -e "$d/noroot" ]; then echo "/system/bin/sh: su: inaccessible or not found" >&2; exit 127; fi
      case "$2" in *'""'*) rm -f "$d/wrap.stale";; esac;;
    # `/proc/<pid>/maps` as root: `malloc.maps` is what it holds, `maps.unreadable` fails the read.
    *"cat /proc/4321/maps")
      if [ -e "$d/noroot" ] || [ -e "$d/maps.unreadable" ]; then echo "cat: /proc/4321/maps: No such file or directory" >&2; exit 1; fi
      cat "$d/malloc.maps" 2>/dev/null || echo "7a1c000000-7a1c200000 r-xp 00000000 fd:05 1234  /apex/com.android.runtime/lib64/bionic/libc.so";;
    # `debuggerd -b <pid>` as root (#2972): `stacks.txt` beside the script is what it prints
    # (`stacks.unreadable`: it fails), else one thread waiting in its looper.
    *"debuggerd -b "*)
      if [ -e "$d/noroot" ] || [ -e "$d/stacks.unreadable" ]; then echo "debuggerd: failed to get process info: Permission denied" >&2; exit 1; fi
      cat "$d/stacks.txt" 2>/dev/null || printf '%s\n' '"main" sysTid=4321' '    #00 pc 00000000000b8658  /apex/com.android.runtime/lib64/bionic/libc.so (__epoll_pwait+8)';;
    # The audio methods: VolumeCtrl through `cmd media_session` (API 30 on) or the `media` tool.
    "cmd media_session volume "*)
      if [ -e "$here/old-media" ]; then echo "No shell command implementation."; exit 255; fi
      root=0 volume_ctrl "${2#cmd media_session volume }";;
    "am compat "*|"cmd activity compat "*)
      set -- $2; shift 2
      [ "$1" = compat ] && shift
      case "$1" in
        enable) printf 'Enabled change %s for %s.\n' "$2" "$3";;
        disable) printf 'Disabled change %s for %s.\n' "$2" "$3";;
        reset) printf 'Reset change %s for %s.\n' "$2" "$3";;
        reset-all) printf 'Reset all compat changes for %s.\n' "$2";;
        *) echo "Unknown command: $1";;
      esac;;
    # `cmd audio adj-mute` arrived in API 35. AOSP 13 and 14's AudioManagerShellCommand has no
    # default case: an unknown command prints nothing and exits 0.
    "cmd audio adj-mute 3"|"cmd audio adj-unmute 3")
      verb=${2#cmd audio }; verb=${verb% 3}
      if [ -e "$here/api34" ] || [ -e "$here/mute-ignored" ]; then exit 0; fi
      if [ "$verb" = adj-mute ]; then touch "$here/music.muted"; else rm -f "$here/music.muted"; fi;;
    # sim_android::notify: com.example.app has an FCM receiver; the broadcast goes as root unless
    # `noroot` is beside the script (no su); BOOT_COMPLETED is a protected broadcast.
    "cmd package query-receivers --brief --components -a com.google.android.c2dm.intent.RECEIVE com.example.app")
      echo 'com.example.app/com.google.firebase.iid.FirebaseInstanceIdReceiver';;
    "cmd package query-receivers"*) echo "No receivers found";;
    "cmd connectivity airplane-mode enable") echo 1 > "${0%/*}/airplane";;
    "cmd connectivity airplane-mode disable") echo 0 > "${0%/*}/airplane";;
    # sim_android::net's socket listing, as root (google_apis has su), and its traffic counters.
    *"echo @net:fd;"*)
      case "$2" in *"echo @net:ss;"*) ss=1;; *) ss=0;; esac
      net_sockets;;
    *"mAppUidStatsMap"*) net_traffic;;
    *) echo "fake adb: unhandled: $2" >&2; exit 2;;
esac
"#;

const ADB_SHELL_DUMPSYS: &str = r#"d="${0%/*}"
here="$d"
serial=""
[ "$1" = "-s" ] && serial="$2" && shift 2
# The media stream's volume index (0..25, 5 at first) and mute, kept beside the script.
music_volume() { cat "$here/music.volume" 2>/dev/null || echo 5; }
music_muted() { [ -e "$here/music.muted" ] && echo true || echo false; }
# An API 34 guest's `dumpsys audio` (trimmed): focus, the stream volumes, the ringer.
dumpsys_audio() {
  cat <<EOF
MediaFocusControl dump time: 10:42:01 AM

Audio Focus stack entries (last is top of stack):
  source:android.os.BinderProxy@1f2e3d -- pack: com.example.zeta -- client: android.media.AudioManager@5a6b7c8com.example.zeta.Player@9d8e7f -- gain: GAIN_TRANSIENT -- flags:  -- loss: LOSS -- notified: true -- limbo: false -- uid: 10191 -- attr: AudioAttributes: usage=USAGE_MEDIA content=CONTENT_TYPE_MUSIC flags=0x800 tags= bundle=null -- sdk:34
  source:android.os.BinderProxy@2a3b4c -- pack: com.example.app -- client: android.media.AudioManager@6b7c8d9com.example.app.Player@1a2b3c -- gain: GAIN -- flags:  -- loss: none -- notified: true -- limbo: false -- uid: 10190 -- attr: AudioAttributes: usage=USAGE_MEDIA content=CONTENT_TYPE_MUSIC flags=0x800 tags= bundle=null -- sdk:34

No external focus policy

Stream volumes (device: index)
- STREAM_VOICE_CALL:
   Muted: false
   Muted Internally: false
   Min: 1
   Max: 5
   streamVolume:4
   Current: 2 (speaker): 4, 40000000 (default): 4
   Devices: speaker(2)
   Volume Group: AUDIO_STREAM_VOICE_CALL

- STREAM_RING:
   Muted: false
   Muted Internally: false
   Min: 0
   Max: 7
   streamVolume:5
   Current: 2 (speaker): 5, 40000000 (default): 5
   Devices: speaker(2)
   Volume Group: AUDIO_STREAM_RING

- STREAM_MUSIC:
   Muted: $(music_muted)
   Muted Internally: false
   Min: 0
   Max: 25
   streamVolume:$(music_volume)
   Current: 2 (speaker): $(music_volume), 4000000 (usb_headset): 12, 40000000 (default): 15
   Devices: speaker(2)
   Volume Group: AUDIO_STREAM_MUSIC

- mute affected streams = 0x2f
- user mutable streams = 0x2f

Ringer mode:
- mode (internal) = NORMAL
- mode (external) = VIBRATE
- zen mode:0
EOF
}
# The network listings' tables: an API 36 guest's /proc/net, fds, ps and pm (trimmed).
net_owners() {
  printf '%s\n' '@net:ps' '  PID   UID USER           NAME' '    1     0 root           init' \
'  612  1000 system         system_server' ' 4321 10086 u0_a86         com.example.app' \
'@net:packages' 'package:com.example.app uid:10086' 'package:android uid:1000' 'package:com.android.settings uid:1000'
}
net_sockets() {
  printf '%s\n' '@net:root' '@net:tcp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 0F02000A:A1B2 2E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18002 2 0000000000000000 20 4 30 10 -1' \
'@net:tcp6' \
'  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 00000000000000000000000000000000:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 18003 1 0000000000000000 100 0 0 10 0' \
'   1: 0000000000000000FFFF00000F02000A:B000 0000000000000000FFFF00002E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18004 2 0000000000000000 20 4 30 10 -1' \
'@net:udp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops' \
'  100: 00000000:14E9 00000000:0000 07 00000000:00000000 00:00000000 00000000  1021        0 18005 2 0000000000000000 0' \
'@net:udp6'
  # `ss -tine`'s part, only when the listing asked for it (the shell command has `echo @net:ss;`).
  if [ "$ss" = 1 ]; then
    printf '%s\n' '@net:ss' \
'ESTAB 0 0 10.0.2.15:41394 216.58.46.46:443 uid:10086 ino:18002 sk:1a cgroup:/ <->' \
'	 cubic rto:204 rtt:3.1/1.5 mss:1448 cwnd:10 bytes_sent:2000 bytes_acked:1901 bytes_received:51200 segs_out:20 segs_in:60'
  fi
  printf '%s\n' '@net:fd' '/proc/612/fd:' 'lrwx------ 1 system system 64 2026-11-28 10:00 300 -> socket:[18003]' '' \
'/proc/4321/fd:' 'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 57 -> socket:[18002]' \
'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 58 -> socket:[18004]'
  net_owners
}
net_traffic() {
  printf '%s\n' '@net:bpf' 'BPF map status:' '  mAppUidStatsMap: OK' '  mStatsMapA: OK' 'TrafficController:' '  mAppUidStatsMap:' '    uid rxBytes rxPackets txBytes txPackets' \
'    1000 4096 10 2048 8' '    10086 123456 100 23456 50' '  mStatsMapA:'
  net_owners
}
# `dumpsys -t <s> meminfo [-d|--unreachable] <pid>`: the pid is the last word.
dumpsys_meminfo() {
  for pid; do :; done
  case "$*" in
    *--unreachable*)
      # `unreachable.timeout` beside the script: the scan ran past the activity manager's 30 s (#2972).
      if [ -e "$d/unreachable.timeout" ]; then echo 'Got IoException!'; return 0; fi
      case "$pid" in
        4321) printf '%s\n' ' Unreachable memory' '  512 bytes in 2 unreachable allocations' "  ABI: 'arm64'" '' '  320 bytes unreachable at 71d37787d0' '   first 20 bytes of contents:' '   71d37787d0: 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 ................' '' '  192 bytes unreachable at 71b37b2f50' '';;
        4400) printf '%s\n' 'Failed to get unreachable memory' 'If you are trying to get unreachable memory from a system app';;
        *) echo "No process found for: $pid";;
      esac;;
    *)
      case "$pid" in 4321|4400) ;; *) echo "No process found for: $pid"; return 0;; esac
      printf 'Applications Memory Usage (in Kilobytes):\nUptime: 4000 Realtime: 4000\n\n** MEMINFO in pid %s [com.example.app] **\n' "$pid"
      printf '%s\n' '                   Pss  Private  Private  Swapped     Heap     Heap     Heap' '                 Total    Dirty    Clean    Dirty     Size    Alloc     Free' '                ---   ---   ---   ---   ---   ---   ---' \
'  Native Heap    10468    10408        0        0    20480    14462     6017' \
'  Dalvik Heap    34340    33816        0        0    62436    53883     8553' \
'     .so mmap     1943      504      188        0' \
'        TOTAL    46751    44728      188        0    82916    68345    14570'
      case "$*" in *" -d "*) printf '%s\n' '' ' Dalvik Details' '        .Heap     6568     6568        0        0' '         .LOS    24771    24404        0        0';; esac
      printf '%s\n' '' ' Objects' '               Views:       90         ViewRootImpl:        1' '         AppContexts:        4           Activities:        1';;
  esac
}
installed() { printf 'package:android\npackage:com.android.systemui\npackage:com.google.android.apps.turbo\npackage:com.google.android.apps.wellbeing\npackage:com.google.android.partnersetup\n'; }
case "$2" in
    "dumpsys package "*" | grep -e versionCode -e versionName")
      pkg=${2#dumpsys package }; pkg=${pkg%% *}
      if [ -e "$d/wear.pkg.$pkg.$serial" ]; then cat "$d/wear.pkg.$pkg.$serial"
      elif [ "$pkg" = com.google.android.gms ]; then printf '    versionCode=240000000 minSdk=26 targetSdk=34\n    versionName=24.00.00 (190400-1)\n'
      else exit 1; fi;;
    "dumpsys package com.google.android.gms | grep -c WearableService")
      if [ -e "$d/wear.nomodule.$serial" ]; then echo 0; exit 1; fi; echo 3;;
    "dumpsys activity service com.google.android.gms/com.google.android.gms.wearable.service.WearableService")
      if [ -e "$d/wear.dump.$serial" ]; then cat "$d/wear.dump.$serial"; else echo "No services match"; fi;;
    # sim_android::foreground (#2447): the marked shell; Settings in front of an awake phone with
    # no keyguard showing.
    "dumpsys -t 3 activity activities; echo @@simee-foreground:policy"*)
      # The file `foreground.fail` beside the script (a count) fails that many questions first.
      if [ -s "$d/foreground.fail" ]; then
        k=$(cat "$d/foreground.fail"); [ "$k" -gt 0 ] && { echo $((k - 1)) > "$d/foreground.fail"; echo "error: closed" >&2; exit 1; }
      fi
      printf 'Display #0 (activities from top to bottom):\n    topResumedActivity=ActivityRecord{6d5b2c1 u0 com.android.settings/.Settings t12}\n    * Hist  #0: ActivityRecord{6d5b2c1 u0 com.android.settings/.Settings t12}\n      app=ProcessRecord{a1 1234:com.android.settings/1000}\n@@simee-foreground:policy\n    KeyguardServiceDelegate\n      showing=false\n      occluded=false\n      secure=false\n@@simee-foreground:power\n  mWakefulness=Awake\n@@simee-foreground:displays\n@@simee-foreground:end\n';;
    # `app_info` (#2443): `dumpsys.package` beside the script, and the base APK when `base.apk` is there.
    "dumpsys package com.example.app")
      if [ -e "$d/dumpsys.package" ]; then cat "$d/dumpsys.package"
      else printf 'Packages:\n  Package [com.example.app] (a1b2c3d):\n    versionCode=1 minSdk=24 targetSdk=36\n    versionName=1.0\n'; fi;;
    # Scheduled work (#2513): the dumps are `dumpsys.jobscheduler` and `dumpsys.alarm` beside the
    # script (empty when absent); a job run prints what AOSP does: started, or why not.
    "dumpsys jobscheduler"*) if [ -e "$d/dumpsys.jobscheduler" ]; then cat "$d/dumpsys.jobscheduler"; fi;;
    "dumpsys alarm") if [ -e "$d/dumpsys.alarm" ]; then cat "$d/dumpsys.alarm"; fi;;
    # Home-screen widgets (#3050): no provider installed, nothing bound.
    "dumpsys appwidget") printf 'Providers:\n \nWidgets:\n \nHosts:\n \nGrants:\n';;
    "dumpsys package com.missing.app") printf 'Activity Resolver Table:\n\nPackages:\n';;
    "dumpsys package 'com.example.app'")
      printf 'Packages:\n  Package [com.example.app] (a1b2c3d):\n    versionCode=1 minSdk=24 targetSdk=36\n    requested permissions:\n      android.permission.POST_NOTIFICATIONS\n'
      [ -e "$d/perm.post" ] && printf '    User 0: ceDataInode=1 installed=true\n      runtime permissions:\n        android.permission.POST_NOTIFICATIONS: granted=%s, flags=[ USER_SET ]\n' "$(cat "$d/perm.post")"; true;;
    "dumpsys notification --noredact")
      [ -e "$d/notif.broken" ] && { echo "Can't find service: notification"; exit 1; }
      imp=DEFAULT; [ "$(cat "$d/perm.post" 2>/dev/null)" = false ] && imp=NONE
      [ -e "$d/notif.importance" ] && imp=$(cat "$d/notif.importance")
      printf '%s\n' 'Current Notification Manager state:' '  Notification List:' \
        '    NotificationRecord(0x0bb2: pkg=com.example.app user=UserHandle{0} id=7 tag=null importance=3 key=0|com.example.app|7|null|10164: Notification(channel=alerts flags=0x0))' \
        '      extras={' '        android.title=String (Sync)' '        android.text=String (Done)' '      }' \
        '      actions={' '        [0] "Open" -> PendingIntent{1}' '      }'
      if [ -s "$d/notif.posted" ]; then
        while IFS='~' read -r tag title text; do
          printf '%s\n' "    NotificationRecord(0x0aa1: pkg=com.android.shell user=UserHandle{0} id=2000 tag=$tag importance=3 key=0|com.android.shell|2000|$tag|2000: Notification(channel=shell_cmd flags=0x0))" '      extras={'
          [ -n "$title" ] && echo "        android.title=String ($title)"
          printf '%s\n' "        android.text=String ($text)" '      }'
        done < "$d/notif.posted"
      fi
      printf '%s\n' \
        "      AppSettings: com.example.app (10164) importance=$imp userSet=false" \
        "        NotificationChannel{mId='alerts', mName=Alerts, mDescription=null, mImportance=4, mBypassDnd=false}" \
        '      AppSettings: com.other.app (10170) importance=DEFAULT userSet=false' \
        "        NotificationChannel{mId='other', mName=Other, mImportance=3}"
      [ -e "$d/notif.dnd-setting" ] && exit 0
      printf '%s\n' '  Condition providers:' '    Allowed condition providers:'
      [ -s "$d/notif.dnd" ] && echo "      $(paste -sd: "$d/notif.dnd") (user: 0 isPrimary: true)"
      printf '%s\n' '      com.example.listener (user: 0 isPrimary: false)' '    Has user set:';;
    # `tasks` and `window_mode` (#2483): `activities.dump` beside the script is the task list (a
    # fullscreen task 12 of com.example.app, resumed, without it). A command that changes the
    # windowing state copies the file named for it over the dump when there is one:
    # `activities.mode<n>` for `am start --windowingMode <n>`, `activities.resized` for `am task
    # resize`, `activities.split` for the WM Shell's moveToSideStage (the module-prefixed form
    # only when `wmshell.prefixed` is there, else the bare one), `activities.pip` for Home.
    # `wm.refuse` makes `am start` print an error; `wm.log` lists the commands run.
    "dumpsys activity activities")
      if [ -e "$d/activities.dump" ]; then cat "$d/activities.dump"; else printf '%s\n' \
        'ACTIVITY MANAGER ACTIVITIES (dumpsys activity activities)' \
        'Display #0 (activities from top to bottom):' \
        '  * Task{4a1c2d3 #12 type=standard A=10164:com.example.app U=0 visible=true mode=fullscreen translucent=false sz=2}' \
        '    mBounds=Rect(0, 0 - 0, 0)' \
        '    bounds=[0,0][1080,2400]' \
        '    * Hist  #1: ActivityRecord{6d5b2c1 u0 com.example.app/.DetailActivity t12}' \
        '    * Hist  #0: ActivityRecord{9e8f7a6 u0 com.example.app/.MainActivity t12}' \
        '  * Task{b7e1a90 #3 type=home I=com.android.launcher3/.Launcher U=0 visible=false mode=fullscreen translucent=false sz=1}' \
        '    bounds=[0,0][1080,2400]' \
        '    * Hist  #0: ActivityRecord{1c2d3e4 u0 com.android.launcher3/.Launcher t3}' \
        'ActivityTaskSupervisor state:' \
        '  topResumedActivity=ActivityRecord{6d5b2c1 u0 com.example.app/.DetailActivity t12}'; fi;;
    "dumpsys activity service SystemUIService WMShell splitscreen moveToSideStage "*)
      echo "$2" >> "$d/wm.log"
      if [ -e "$d/wmshell.prefixed" ] && [ -e "$d/activities.split" ]; then cp "$d/activities.split" "$d/activities.dump"; fi; true;;
    "dumpsys activity service SystemUIService WMShell moveToSideStage "*)
      echo "$2" >> "$d/wm.log"
      if [ ! -e "$d/wmshell.prefixed" ] && [ -e "$d/activities.split" ]; then cp "$d/activities.split" "$d/activities.dump"; fi; true;;
    "dumpsys activity service SystemUIService WMShell "*) echo "$2" >> "$d/wm.log"; true;;
    "dumpsys power") printf 'POWER MANAGER (dumpsys power)\n\nPower Manager State:\n  mWakefulness=%s\n  mWakefulnessChanging=false\n' "$(cat "$d/wear.wake" 2>/dev/null || echo Awake)";;
    # The file `foreground.switch` beside the script (`<n> <package>`) puts that package in front
    # from the nth question on, and nothing else changes with time.
    "dumpsys activity activities | grep "*)
      n=$(( $(cat "$d/fg.n" 2>/dev/null || echo 0) + 1 )); echo $n > "$d/fg.n"
      pkg=com.example.app
      if [ -e "$d/foreground.switch" ]; then read at to < "$d/foreground.switch"; [ $n -ge $at ] && pkg=$to; fi
      echo "  topResumedActivity=ActivityRecord{6d5b2c1 u0 $pkg/.MainActivity t12}";;
    # The foreground app's frame report (#665's Tier B).
    "dumpsys gfxinfo com.example.app") printf 'Total frames rendered: 120\nJanky frames: 6 (5.00%%)\n95th percentile: 19ms\n';;
    # wait_idle's stock count (#2448): a still app, two processes.
    "dumpsys gfxinfo com.example.app | grep -F 'Total frames rendered:'; true") printf 'Total frames rendered: 120\n  Total frames rendered: 4\n';;
    "dumpsys gfxinfo com.example.other | grep -F 'Total frames rendered:'; true") printf 'Total frames rendered: 9\n';;
    # An app that hasn't drawn: no report until its third question.
    "dumpsys gfxinfo com.example.late | grep -F 'Total frames rendered:'; true")
      n=$(( $(cat "$d/late.n" 2>/dev/null || echo 0) + 1 )); echo $n > "$d/late.n"
      if [ $n -ge 3 ]; then printf 'Total frames rendered: 3\n'; fi;;
    # An app that isn't running: gfxinfo says "No process found", which the grep drops.
    "dumpsys gfxinfo com.example.gone | grep -F 'Total frames rendered:'; true") ;;
    # sim_android::malloc_debug: `setprop wrap.<pkg>` as root (`noroot` beside the script: no `su`),
    # the Android 12 fix's property (`zygote-loop`), `pidof` of every process, and the malloc_debug lines
    # of the log (`malloc.logcat`); `getprop wrap.` reads `wrap.stale` and fails with `wrap.unreadable`.
    *"setprop wrap."*)
      if [ -e "$d/noroot" ]; then echo "/system/bin/sh: su: inaccessible or not found" >&2; exit 127; fi
      case "$2" in *'""'*) rm -f "$d/wrap.stale";; esac;;
    # `/proc/<pid>/maps` as root: `malloc.maps` is what it holds, `maps.unreadable` fails the read.
    *"cat /proc/4321/maps")
      if [ -e "$d/noroot" ] || [ -e "$d/maps.unreadable" ]; then echo "cat: /proc/4321/maps: No such file or directory" >&2; exit 1; fi
      cat "$d/malloc.maps" 2>/dev/null || echo "7a1c000000-7a1c200000 r-xp 00000000 fd:05 1234  /apex/com.android.runtime/lib64/bionic/libc.so";;
    "dumpsys -t "*" meminfo "*) set -- $2; shift 2; dumpsys_meminfo "$@";;
    # `debuggerd -b <pid>` as root (#2972): `stacks.txt` beside the script is what it prints
    # (`stacks.unreadable`: it fails), else one thread waiting in its looper.
    *"debuggerd -b "*)
      if [ -e "$d/noroot" ] || [ -e "$d/stacks.unreadable" ]; then echo "debuggerd: failed to get process info: Permission denied" >&2; exit 1; fi
      cat "$d/stacks.txt" 2>/dev/null || printf '%s\n' '"main" sysTid=4321' '    #00 pc 00000000000b8658  /apex/com.android.runtime/lib64/bionic/libc.so (__epoll_pwait+8)';;
    "dumpsys audio") dumpsys_audio;;
    # The compat framework (#2589): the platform's change list, and the setters' words either way (`am compat` and `cmd activity compat`).
    "dumpsys platform_compat")
      printf '%s\n' 'ChangeId(135634846; name=DOWNSCALED; enableSinceTargetSdk=29)' \
        'ChangeId(300; name=LOCAL_NETWORK; enableSinceTargetSdk=37; packageOverrides={com.example.app=true})';;
    # sim_android::dhu: Android Auto's version is the text in `gearhead` beside the script (not
    # installed without it); `gearhead.server` makes the head unit server listen on 5277.
    "dumpsys package com.google.android.projection.gearhead")
      if [ -e "$d/gearhead" ]; then
        printf 'Packages:\n  Package [com.google.android.projection.gearhead] (1a2b3c):\n    versionCode=1 minSdk=26\n    versionName=%s\n' "$(cat "$d/gearhead")"
      else
        echo "Unable to find package: com.google.android.projection.gearhead"
      fi;;
    # sim_android::net's socket listing, as root (google_apis has su), and its traffic counters.
    *"echo @net:fd;"*)
      case "$2" in *"echo @net:ss;"*) ss=1;; *) ss=0;; esac
      net_sockets;;
    *"mAppUidStatsMap"*) net_traffic;;
    *) echo "fake adb: unhandled: $2" >&2; exit 2;;
esac
"#;

const ADB_SHELL_ECHO: &str = r#"d="${0%/*}"
here="$d"
serial=""
[ "$1" = "-s" ] && serial="$2" && shift 2
# Whether a remove script that checks the stores first would refuse: it is the last CA and the
# APEX stack has one of simee's mounts (`simee-ca`, or `$2` for an older simee's) under another.
ca_covered_first() {
  case "$1" in *'s/( ($R))+ $/ /'*) ;; *) return 1;; esac
  if [ -s "$d/ca.added" ] && grep -vqx "$3" "$d/ca.added"; then return 1; fi
  P=simee-ca; [ "$2" = tmpfs ] && P="simee-ca|tmpfs"
  L=" $(echo $(cat "$d/ca.apexmounts" 2>/dev/null)) "
  echo "$L" | sed -E "s/( ($P))+ \$/ /" | grep -Eq " ($P) "
}
# The PEM block in a CA install script (inside its `printf "%s" "..."`).
ca_pem() {
  sed -n '/-----BEGIN CERTIFICATE-----/,/-----END CERTIFICATE-----/p' |
    sed 's/^.*-----BEGIN CERTIFICATE-----/-----BEGIN CERTIFICATE-----/; s/-----END CERTIFICATE-----.*$/-----END CERTIFICATE-----/'
}
# The network listings' tables: an API 36 guest's /proc/net, fds, ps and pm (trimmed).
net_owners() {
  printf '%s\n' '@net:ps' '  PID   UID USER           NAME' '    1     0 root           init' \
'  612  1000 system         system_server' ' 4321 10086 u0_a86         com.example.app' \
'@net:packages' 'package:com.example.app uid:10086' 'package:android uid:1000' 'package:com.android.settings uid:1000'
}
net_sockets() {
  printf '%s\n' '@net:root' '@net:tcp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 0F02000A:A1B2 2E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18002 2 0000000000000000 20 4 30 10 -1' \
'@net:tcp6' \
'  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 00000000000000000000000000000000:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 18003 1 0000000000000000 100 0 0 10 0' \
'   1: 0000000000000000FFFF00000F02000A:B000 0000000000000000FFFF00002E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18004 2 0000000000000000 20 4 30 10 -1' \
'@net:udp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops' \
'  100: 00000000:14E9 00000000:0000 07 00000000:00000000 00:00000000 00000000  1021        0 18005 2 0000000000000000 0' \
'@net:udp6'
  # `ss -tine`'s part, only when the listing asked for it (the shell command has `echo @net:ss;`).
  if [ "$ss" = 1 ]; then
    printf '%s\n' '@net:ss' \
'ESTAB 0 0 10.0.2.15:41394 216.58.46.46:443 uid:10086 ino:18002 sk:1a cgroup:/ <->' \
'	 cubic rto:204 rtt:3.1/1.5 mss:1448 cwnd:10 bytes_sent:2000 bytes_acked:1901 bytes_received:51200 segs_out:20 segs_in:60'
  fi
  printf '%s\n' '@net:fd' '/proc/612/fd:' 'lrwx------ 1 system system 64 2026-11-28 10:00 300 -> socket:[18003]' '' \
'/proc/4321/fd:' 'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 57 -> socket:[18002]' \
'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 58 -> socket:[18004]'
  net_owners
}
net_traffic() {
  printf '%s\n' '@net:bpf' 'BPF map status:' '  mAppUidStatsMap: OK' '  mStatsMapA: OK' 'TrafficController:' '  mAppUidStatsMap:' '    uid rxBytes rxPackets txBytes txPackets' \
'    1000 4096 10 2048 8' '    10086 123456 100 23456 50' '  mStatsMapA:'
  net_owners
}
# One /proc/<pid>/stat line: pid, comm, ppid, utime and stime ticks.
stat() { echo "$1 ($2) S $3 1 1 0 -1 4194560 100 0 0 0 $4 $5 0 0 20 0 1 0 100 0 0"; }
case "$2" in
    "echo ok") echo ok;;
    "echo @self \$\$; cat /proc/uptime; getprop sys.boot_completed; cat /proc/[0-9]*/stat 2>/dev/null; true")
      n=$(cat "$d/settle.n" 2>/dev/null || echo 0); echo $((n + 1)) > "$d/settle.n"
      busy=$(( n == 0 ? 0 : 60 + (n - 1) * 2 ))
      echo "@self 7000"; echo "$n.00 1.00"; echo 1
      stat 1 init 0 10 20; stat 612 system_server 310 "$busy" 0; stat 900 ndroid.systemui 310 50 10
      stat 7000 sh 206 $((n * 100)) 0; stat 7001 cat 7000 $((n * 100)) 0;;
    # sim_android::malloc_debug: `setprop wrap.<pkg>` as root (`noroot` beside the script: no `su`),
    # the Android 12 fix's property (`zygote-loop`), `pidof` of every process, and the malloc_debug lines
    # of the log (`malloc.logcat`); `getprop wrap.` reads `wrap.stale` and fails with `wrap.unreadable`.
    *"setprop wrap."*)
      if [ -e "$d/noroot" ]; then echo "/system/bin/sh: su: inaccessible or not found" >&2; exit 127; fi
      case "$2" in *'""'*) rm -f "$d/wrap.stale";; esac;;
    # `/proc/<pid>/maps` as root: `malloc.maps` is what it holds, `maps.unreadable` fails the read.
    *"cat /proc/4321/maps")
      if [ -e "$d/noroot" ] || [ -e "$d/maps.unreadable" ]; then echo "cat: /proc/4321/maps: No such file or directory" >&2; exit 1; fi
      cat "$d/malloc.maps" 2>/dev/null || echo "7a1c000000-7a1c200000 r-xp 00000000 fd:05 1234  /apex/com.android.runtime/lib64/bionic/libc.so";;
    # Where API 34 and older keep the media index a mute replaced (sim_android::audio), ahead of
    # mem's `rm -f /data/local/tmp/simee-*`.
    "echo "*" > /data/local/tmp/simee-media-mute") n=${2#echo }; echo "${n%% *}" > "$here/media-mute";;
    # `debuggerd -b <pid>` as root (#2972): `stacks.txt` beside the script is what it prints
    # (`stacks.unreadable`: it fails), else one thread waiting in its looper.
    *"debuggerd -b "*)
      if [ -e "$d/noroot" ] || [ -e "$d/stacks.unreadable" ]; then echo "debuggerd: failed to get process info: Permission denied" >&2; exit 1; fi
      cat "$d/stacks.txt" 2>/dev/null || printf '%s\n' '"main" sysTid=4321' '    #00 pc 00000000000b8658  /apex/com.android.runtime/lib64/bionic/libc.so (__epoll_pwait+8)';;
    "echo @simee-ca:install "*|"echo @simee-ca:remove "*)
      cmd="$2"; fail=0; mark=${cmd%%;*}; mark=${mark#echo @simee-ca:}
      echo "@simee-ca:$mark"
      op=${mark%% *}; rest=${mark#* }; scope=${rest%% *}; name=${rest#* }
      if [ -e "$d/noroot" ]; then echo @simee-ca:noroot; else
        case "$op $scope" in
          "install system")
            bid=$(cat "$d/boot_id" 2>/dev/null || echo 5a1c0f3e-0000-4000-8000-000000000001)
            [ "$(cat "$d/ca.added.boot" 2>/dev/null)" = "$bid" ] || rm -f "$d/ca.added"
            [ -d "$d/ca.ovl" ] || rm -f "$d/ca.added"
            # An older simee's tmpfs (`ca.ovl.src` is `tmpfs`) with this boot's list is simee's to
            # a script that recognizes it: the CA joins it and its binds show `tmpfs`. Any other
            # script mounts a tmpfs of its own and starts a new list.
            legacy=0
            if [ "$(cat "$d/ca.ovl.src" 2>/dev/null)" = tmpfs ]; then
              case "$cmd" in *'R="simee-ca|tmpfs"'*) [ -s "$d/ca.added" ] && legacy=1;; esac
              [ $legacy = 1 ] || rm -f "$d/ca.added" "$d/ca.ovl.src"
            fi
            t="$d/ca.tmp"; rm -rf "$t"; mkdir -p "$t"
            for p in $(printf '%s\n' "$cmd" | sed -n 's/.*for D in \([^;]*\); do.*/\1/p' | head -n 1); do
              case "$p" in
                /system/*) src="$d/ca.img"; [ -d "$d/ca.ovl" ] && src="$d/ca.ovl";;
                /apex/*) src="$d/ca.apex";;
                *) continue;;
              esac
              [ -d "$src" ] && cp "$src/"* "$t/" 2>/dev/null
            done
            rm -rf "$d/ca.ovl"; mv "$t" "$d/ca.ovl"
            printf '%s\n' "$cmd" | ca_pem > "$d/ca.ovl/$name"
            grep -qx "$name" "$d/ca.added" 2>/dev/null || echo "$name" >> "$d/ca.added"
            echo "$bid" > "$d/ca.added.boot"
            # The APEX bind goes on top unless simee's is the top mount; a script that tests for
            # any mount there binds only over none.
            if [ ! -e "$d/noapex" ]; then
              top=$(tail -n 1 "$d/ca.apexmounts" 2>/dev/null)
              case "$cmd" in
                *'| tail -n 1 | grep -Eq \"^($R) \" || mount --bind'*)
                  b=simee-ca; [ $legacy = 1 ] && b=tmpfs
                  [ "$top" = simee-ca ] || [ "$top" = "$b" ] || echo "$b" >> "$d/ca.apexmounts";;
                *) [ -s "$d/ca.apexmounts" ] || echo simee-ca >> "$d/ca.apexmounts";;
              esac
            fi;;
          "remove system")
            bid=$(cat "$d/boot_id" 2>/dev/null || echo 5a1c0f3e-0000-4000-8000-000000000001)
            if [ -f "$d/ca.added" ] && [ "$(cat "$d/ca.added.boot" 2>/dev/null)" != "$bid" ]; then
              rm -f "$d/ca.added" "$d/ca.added.boot"
            else
              # `ca.sysmounts`: other tools' mounts over the system store, on top of `ca.ovl`.
              # `R`: what a script that recognizes an older simee's tmpfs takes as simee's.
              src=$(cat "$d/ca.ovl.src" 2>/dev/null || echo simee-ca); sys="$d/ca.sysmounts"; R=simee-ca; new=0
              case "$cmd" in *'R="simee-ca|tmpfs"'*)
                new=1
                [ ! -s "$sys" ] && [ -d "$d/ca.ovl" ] && [ "$src" = tmpfs ] && grep -qx "$name" "$d/ca.added" 2>/dev/null && R=tmpfs;;
              esac
              if [ $new = 1 ] && [ -s "$sys" ] && [ -d "$d/ca.ovl" ] && [ "$src" = simee-ca ]; then
                echo @simee-ca:covered; fail=1
              elif [ $new = 1 ] && [ -d "$d/ca.ovl" ] && [ "$src" = tmpfs ] && [ "$R" = simee-ca ] && [ -e "$d/ca.ovl/$name" ]; then
                echo @simee-ca:blocked; fail=1
              elif ca_covered_first "$cmd" "$R" "$name"; then
                # A script that checks every store before the first change (#1846) refuses a
                # last removal whose APEX stack has simee's bind under another, changing nothing.
                echo @simee-ca:covered; fail=1
              else
              [ -d "$d/ca.ovl" ] && [ ! -s "$sys" ] && rm -f "$d/ca.ovl/$name"
              if [ -f "$d/ca.added" ]; then grep -vx "$name" "$d/ca.added" > "$d/ca.added.n"; mv "$d/ca.added.n" "$d/ca.added"; fi
              if [ ! -s "$d/ca.added" ]; then
                rm -rf "$d/ca.ovl" "$d/ca.ovl.src" "$d/ca.added" "$d/ca.added.boot"
                # A script that unmounts only simee's pops the top while it is simee's and reports
                # what it left; one that unmounts every mount takes them all.
                m="$d/ca.apexmounts"
                case "$cmd" in
                  *'| tail -n 1 | grep -Eq \"^($R) \"; do umount'*)
                    while top=$(tail -n 1 "$m" 2>/dev/null) && [ -n "$top" ] && { [ "$top" = simee-ca ] || [ "$top" = "$R" ]; }; do
                      n=$(wc -l < "$m"); head -n $((n - 1)) "$m" > "$m.n"; mv "$m.n" "$m"
                    done
                    { grep -vqx simee-ca "$m" 2>/dev/null || [ -s "$sys" ]; } && echo @simee-ca:foreign
                    grep -qx simee-ca "$m" 2>/dev/null && echo @simee-ca:covered && fail=1;;
                  *) rm -f "$m";;
                esac
              fi
              fi
            fi;;
          "install user") mkdir -p "$d/ca.user"; printf '%s\n' "$cmd" | ca_pem > "$d/ca.user/$name";;
          "remove user") rm -f "$d/ca.user/$name";;
        esac
        [ "$fail" = 1 ] || echo @simee-ca:ok
      fi;;
    "echo @simee-ca:probe;"*)
      echo @simee-ca:probe
      if [ ! -e "$d/noapex" ]; then
        case "$2" in
          *'[ -n "$(ls /apex/com.android.conscrypt/cacerts 2>/dev/null)" ]'*)
            if [ ! -d "$d/ca.apex" ] || [ -n "$(ls "$d/ca.apex")" ]; then echo @simee-ca:apex; fi;;
          *) echo @simee-ca:apex;;
        esac
      fi
      echo "@simee-ca:opts $(cat "$d/extra-opts" 2>/dev/null)";;
    "echo @simee-ca:list;"*)
      echo @simee-ca:list
      bid=$(cat "$d/boot_id" 2>/dev/null || echo 5a1c0f3e-0000-4000-8000-000000000001)
      echo "@simee-ca:boot $bid"
      if [ -f "$d/ca.added" ] && [ "$(cat "$d/ca.added.boot" 2>/dev/null)" != "$bid" ]; then
        echo @simee-ca:stale; rm -f "$d/ca.added" "$d/ca.added.boot"
      fi
      if [ -d "$d/ca.ovl" ]; then s="$d/ca.ovl"; echo "@simee-ca:store 1 /system/etc/security/cacerts"
      else case "$2" in
        *"&& S=/apex/com.android.conscrypt/cacerts;"*)
          s="$d/ca.img"; [ -d "$d/ca.apex" ] && s="$d/ca.apex"; echo "@simee-ca:store 0 /apex/com.android.conscrypt/cacerts";;
        *) s="$d/ca.img"; echo "@simee-ca:store 0 /system/etc/security/cacerts";;
      esac; fi
      for f in "$s"/*; do [ -f "$f" ] && echo "@simee-ca:file system ${f##*/}" && base64 < "$f"; done
      [ -d "$d/ca.ovl" ] && [ -f "$d/ca.added" ] && sed 's/^/@simee-ca:added /' "$d/ca.added"
      if [ -e "$d/noroot" ]; then echo @simee-ca:noroot; else
        for f in "$d/ca.user"/*; do [ -f "$f" ] && echo "@simee-ca:file user ${f##*/}" && base64 < "$f"; done
        for f in "$d/ca.off"/*; do [ -f "$f" ] && echo "@simee-ca:disabled ${f##*/}"; done
      fi
      echo @simee-ca:ok;;
    # sim_android::net's socket listing, as root (google_apis has su), and its traffic counters.
    *"echo @net:fd;"*)
      case "$2" in *"echo @net:ss;"*) ss=1;; *) ss=0;; esac
      net_sockets;;
    # sim_android::net's listening ports: the same tables (8080 listens on IPv6).
    "echo @net:tcp; cat /proc/net/tcp; "*)
      # wear.gms.listen: Play services listens on 5601 (0x15E1), as `wear_direct` waits for.
      if [ -e "$d/wear.gms.listen.$serial" ]; then
        net_sockets | awk '{print} /^@net:tcp$/ {print "   9: 0100007F:15E1 00000000:0000 0A 00000000:00000000 00:00000000 00000000 10170        0 18009 1 0"}'
      else net_sockets; fi;;
    *"mAppUidStatsMap"*) net_traffic;;
    *) echo "fake adb: unhandled: $2" >&2; exit 2;;
esac
"#;

const ADB_SHELL_GETPROP: &str = r#"d="${0%/*}"
here="$d"
serial=""
[ "$1" = "-s" ] && serial="$2" && shift 2
# The network listings' tables: an API 36 guest's /proc/net, fds, ps and pm (trimmed).
net_owners() {
  printf '%s\n' '@net:ps' '  PID   UID USER           NAME' '    1     0 root           init' \
'  612  1000 system         system_server' ' 4321 10086 u0_a86         com.example.app' \
'@net:packages' 'package:com.example.app uid:10086' 'package:android uid:1000' 'package:com.android.settings uid:1000'
}
net_sockets() {
  printf '%s\n' '@net:root' '@net:tcp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 0F02000A:A1B2 2E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18002 2 0000000000000000 20 4 30 10 -1' \
'@net:tcp6' \
'  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 00000000000000000000000000000000:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 18003 1 0000000000000000 100 0 0 10 0' \
'   1: 0000000000000000FFFF00000F02000A:B000 0000000000000000FFFF00002E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18004 2 0000000000000000 20 4 30 10 -1' \
'@net:udp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops' \
'  100: 00000000:14E9 00000000:0000 07 00000000:00000000 00:00000000 00000000  1021        0 18005 2 0000000000000000 0' \
'@net:udp6'
  # `ss -tine`'s part, only when the listing asked for it (the shell command has `echo @net:ss;`).
  if [ "$ss" = 1 ]; then
    printf '%s\n' '@net:ss' \
'ESTAB 0 0 10.0.2.15:41394 216.58.46.46:443 uid:10086 ino:18002 sk:1a cgroup:/ <->' \
'	 cubic rto:204 rtt:3.1/1.5 mss:1448 cwnd:10 bytes_sent:2000 bytes_acked:1901 bytes_received:51200 segs_out:20 segs_in:60'
  fi
  printf '%s\n' '@net:fd' '/proc/612/fd:' 'lrwx------ 1 system system 64 2026-11-28 10:00 300 -> socket:[18003]' '' \
'/proc/4321/fd:' 'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 57 -> socket:[18002]' \
'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 58 -> socket:[18004]'
  net_owners
}
net_traffic() {
  printf '%s\n' '@net:bpf' 'BPF map status:' '  mAppUidStatsMap: OK' '  mStatsMapA: OK' 'TrafficController:' '  mAppUidStatsMap:' '    uid rxBytes rxPackets txBytes txPackets' \
'    1000 4096 10 2048 8' '    10086 123456 100 23456 50' '  mStatsMapA:'
  net_owners
}
case "$2" in
    # sim_android::physical: the one getprop shell of a phone, answered from `props.<serial>`
    # (API level, model and characteristics, a line each); a call with no such file fails.
    "getprop ro.build.version.sdk; getprop ro.product.model; getprop ro.build.characteristics")
      cat "${0%/*}/props.$serial" 2>/dev/null || { echo "error: device '$serial' not found" >&2; exit 1; };;
    "getprop ro.oem.companion_package") cat "$d/wear.prop.$serial" 2>/dev/null || echo;;
    "getprop ro.product.cpu.abilist") cat "$d/wear.abis.$serial" 2>/dev/null || echo arm64-v8a;;
    "getprop")
      t=userdebug; dbg=1; if [ -e "$d/noroot" ]; then t=user; dbg=0; fi
      printf '[dalvik.vm.heapsize]: [512m]\n[persist.sys.empty]: []\n[ro.build.type]: [%s]\n[ro.build.version.sdk]: [36]\n[ro.debuggable]: [%s]\n' "$t" "$dbg";;
    # sim_android::malloc_debug: `setprop wrap.<pkg>` as root (`noroot` beside the script: no `su`),
    # the Android 12 fix's property (`zygote-loop`), `pidof` of every process, and the malloc_debug lines
    # of the log (`malloc.logcat`); `getprop wrap.` reads `wrap.stale` and fails with `wrap.unreadable`.
    *"setprop wrap."*)
      if [ -e "$d/noroot" ]; then echo "/system/bin/sh: su: inaccessible or not found" >&2; exit 127; fi
      case "$2" in *'""'*) rm -f "$d/wrap.stale";; esac;;
    "getprop wrap."*)
      if [ -e "$d/wrap.unreadable" ]; then echo "getprop: service manager unavailable" >&2; exit 1; fi
      cat "$d/wrap.stale" 2>/dev/null; true;;
    "getprop dalvik.vm.force-java-zygote-fork-loop") if [ -e "$d/zygote-loop" ]; then echo true; fi;;
    # `/proc/<pid>/maps` as root: `malloc.maps` is what it holds, `maps.unreadable` fails the read.
    *"cat /proc/4321/maps")
      if [ -e "$d/noroot" ] || [ -e "$d/maps.unreadable" ]; then echo "cat: /proc/4321/maps: No such file or directory" >&2; exit 1; fi
      cat "$d/malloc.maps" 2>/dev/null || echo "7a1c000000-7a1c200000 r-xp 00000000 fd:05 1234  /apex/com.android.runtime/lib64/bionic/libc.so";;
    "getprop ro.debuggable") if [ -e "$d/noroot" ]; then echo 0; else echo 1; fi;;
    "getprop ro.build.type") if [ -e "$d/noroot" ]; then echo user; else echo userdebug; fi;;
    # `debuggerd -b <pid>` as root (#2972): `stacks.txt` beside the script is what it prints
    # (`stacks.unreadable`: it fails), else one thread waiting in its looper.
    *"debuggerd -b "*)
      if [ -e "$d/noroot" ] || [ -e "$d/stacks.unreadable" ]; then echo "debuggerd: failed to get process info: Permission denied" >&2; exit 1; fi
      cat "$d/stacks.txt" 2>/dev/null || printf '%s\n' '"main" sysTid=4321' '    #00 pc 00000000000b8658  /apex/com.android.runtime/lib64/bionic/libc.so (__epoll_pwait+8)';;
    "getprop ro.build.version.sdk") if [ -e "$here/sdk" ]; then cat "$here/sdk"; elif [ -e "$here/api34" ]; then echo 34; else echo 36; fi;;
    # sim_android::net's socket listing, as root (google_apis has su), and its traffic counters.
    *"echo @net:fd;"*)
      case "$2" in *"echo @net:ss;"*) ss=1;; *) ss=0;; esac
      net_sockets;;
    *"mAppUidStatsMap"*) net_traffic;;
    *) echo "fake adb: unhandled: $2" >&2; exit 2;;
esac
"#;

const ADB_SHELL_INPUT: &str = r#"d="${0%/*}"
here="$d"
serial=""
[ "$1" = "-s" ] && serial="$2" && shift 2
# The network listings' tables: an API 36 guest's /proc/net, fds, ps and pm (trimmed).
net_owners() {
  printf '%s\n' '@net:ps' '  PID   UID USER           NAME' '    1     0 root           init' \
'  612  1000 system         system_server' ' 4321 10086 u0_a86         com.example.app' \
'@net:packages' 'package:com.example.app uid:10086' 'package:android uid:1000' 'package:com.android.settings uid:1000'
}
net_sockets() {
  printf '%s\n' '@net:root' '@net:tcp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 0F02000A:A1B2 2E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18002 2 0000000000000000 20 4 30 10 -1' \
'@net:tcp6' \
'  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 00000000000000000000000000000000:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 18003 1 0000000000000000 100 0 0 10 0' \
'   1: 0000000000000000FFFF00000F02000A:B000 0000000000000000FFFF00002E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18004 2 0000000000000000 20 4 30 10 -1' \
'@net:udp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops' \
'  100: 00000000:14E9 00000000:0000 07 00000000:00000000 00:00000000 00000000  1021        0 18005 2 0000000000000000 0' \
'@net:udp6'
  # `ss -tine`'s part, only when the listing asked for it (the shell command has `echo @net:ss;`).
  if [ "$ss" = 1 ]; then
    printf '%s\n' '@net:ss' \
'ESTAB 0 0 10.0.2.15:41394 216.58.46.46:443 uid:10086 ino:18002 sk:1a cgroup:/ <->' \
'	 cubic rto:204 rtt:3.1/1.5 mss:1448 cwnd:10 bytes_sent:2000 bytes_acked:1901 bytes_received:51200 segs_out:20 segs_in:60'
  fi
  printf '%s\n' '@net:fd' '/proc/612/fd:' 'lrwx------ 1 system system 64 2026-11-28 10:00 300 -> socket:[18003]' '' \
'/proc/4321/fd:' 'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 57 -> socket:[18002]' \
'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 58 -> socket:[18004]'
  net_owners
}
net_traffic() {
  printf '%s\n' '@net:bpf' 'BPF map status:' '  mAppUidStatsMap: OK' '  mStatsMapA: OK' 'TrafficController:' '  mAppUidStatsMap:' '    uid rxBytes rxPackets txBytes txPackets' \
'    1000 4096 10 2048 8' '    10086 123456 100 23456 50' '  mStatsMapA:'
  net_owners
}
case "$2" in
    # `wear` (#2523): the power keys set the wakefulness `dumpsys power` reads (unless `wear.stuck`
    # is there), and the DEBUG_SURFACE broadcast answers result=1 (an add-tile with Index=[2]),
    # result=0 with `wear.old`, result=3 with `wear.refuse`. `wear.log` lists the commands run.
    "input keyevent KEYCODE_SLEEP"|"input keyevent KEYCODE_WAKEUP")
      echo "$2" >> "$d/wear.log"
      if [ ! -e "$d/wear.stuck" ]; then case "$2" in *SLEEP) echo Dozing > "$d/wear.wake";; *) echo Awake > "$d/wear.wake";; esac; fi;;
    "input keyevent KEYCODE_HOME") echo "$2" >> "$d/wm.log"; [ -e "$d/activities.pip" ] && cp "$d/activities.pip" "$d/activities.dump"; true;;
    # sim_android::malloc_debug: `setprop wrap.<pkg>` as root (`noroot` beside the script: no `su`),
    # the Android 12 fix's property (`zygote-loop`), `pidof` of every process, and the malloc_debug lines
    # of the log (`malloc.logcat`); `getprop wrap.` reads `wrap.stale` and fails with `wrap.unreadable`.
    *"setprop wrap."*)
      if [ -e "$d/noroot" ]; then echo "/system/bin/sh: su: inaccessible or not found" >&2; exit 127; fi
      case "$2" in *'""'*) rm -f "$d/wrap.stale";; esac;;
    # `/proc/<pid>/maps` as root: `malloc.maps` is what it holds, `maps.unreadable` fails the read.
    *"cat /proc/4321/maps")
      if [ -e "$d/noroot" ] || [ -e "$d/maps.unreadable" ]; then echo "cat: /proc/4321/maps: No such file or directory" >&2; exit 1; fi
      cat "$d/malloc.maps" 2>/dev/null || echo "7a1c000000-7a1c200000 r-xp 00000000 fd:05 1234  /apex/com.android.runtime/lib64/bionic/libc.so";;
    # `debuggerd -b <pid>` as root (#2972): `stacks.txt` beside the script is what it prints
    # (`stacks.unreadable`: it fails), else one thread waiting in its looper.
    *"debuggerd -b "*)
      if [ -e "$d/noroot" ] || [ -e "$d/stacks.unreadable" ]; then echo "debuggerd: failed to get process info: Permission denied" >&2; exit 1; fi
      cat "$d/stacks.txt" 2>/dev/null || printf '%s\n' '"main" sysTid=4321' '    #00 pc 00000000000b8658  /apex/com.android.runtime/lib64/bionic/libc.so (__epoll_pwait+8)';;
    # sim_android::net's socket listing, as root (google_apis has su), and its traffic counters.
    *"echo @net:fd;"*)
      case "$2" in *"echo @net:ss;"*) ss=1;; *) ss=0;; esac
      net_sockets;;
    *"mAppUidStatsMap"*) net_traffic;;
    # `type`'s Paste key: injected, answered with nothing (`input` prints nothing on success).
    "input keyevent "*) ;;
    # `key {android_keycode}`'s stock path (#2437).
    "input keycombination "*) ;;
    # `tap` and `swipe`'s stock path (#2452): silent, or what `input.error` beside the script holds
    # (`input` prints its failures and still exits 0).
    "input touchscreen "*) [ -e "$here/input.error" ] && cat "$here/input.error"; true;;
    *) echo "fake adb: unhandled: $2" >&2; exit 2;;
esac
"#;

const ADB_SHELL_MESSAGES_OFF: &str = r#"d="${0%/*}"
here="$d"
serial=""
[ "$1" = "-s" ] && serial="$2" && shift 2
# The network listings' tables: an API 36 guest's /proc/net, fds, ps and pm (trimmed).
net_owners() {
  printf '%s\n' '@net:ps' '  PID   UID USER           NAME' '    1     0 root           init' \
'  612  1000 system         system_server' ' 4321 10086 u0_a86         com.example.app' \
'@net:packages' 'package:com.example.app uid:10086' 'package:android uid:1000' 'package:com.android.settings uid:1000'
}
net_sockets() {
  printf '%s\n' '@net:root' '@net:tcp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 0F02000A:A1B2 2E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18002 2 0000000000000000 20 4 30 10 -1' \
'@net:tcp6' \
'  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 00000000000000000000000000000000:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 18003 1 0000000000000000 100 0 0 10 0' \
'   1: 0000000000000000FFFF00000F02000A:B000 0000000000000000FFFF00002E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18004 2 0000000000000000 20 4 30 10 -1' \
'@net:udp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops' \
'  100: 00000000:14E9 00000000:0000 07 00000000:00000000 00:00000000 00000000  1021        0 18005 2 0000000000000000 0' \
'@net:udp6'
  # `ss -tine`'s part, only when the listing asked for it (the shell command has `echo @net:ss;`).
  if [ "$ss" = 1 ]; then
    printf '%s\n' '@net:ss' \
'ESTAB 0 0 10.0.2.15:41394 216.58.46.46:443 uid:10086 ino:18002 sk:1a cgroup:/ <->' \
'	 cubic rto:204 rtt:3.1/1.5 mss:1448 cwnd:10 bytes_sent:2000 bytes_acked:1901 bytes_received:51200 segs_out:20 segs_in:60'
  fi
  printf '%s\n' '@net:fd' '/proc/612/fd:' 'lrwx------ 1 system system 64 2026-11-28 10:00 300 -> socket:[18003]' '' \
'/proc/4321/fd:' 'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 57 -> socket:[18002]' \
'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 58 -> socket:[18004]'
  net_owners
}
net_traffic() {
  printf '%s\n' '@net:bpf' 'BPF map status:' '  mAppUidStatsMap: OK' '  mStatsMapA: OK' 'TrafficController:' '  mAppUidStatsMap:' '    uid rxBytes rxPackets txBytes txPackets' \
'    1000 4096 10 2048 8' '    10086 123456 100 23456 50' '  mStatsMapA:'
  net_owners
}
case "$2" in
    # `sms`'s check before each SMS (controls::messages_on_line) runs on the host's sh, its guest
    # tools as functions over files beside the script: `pm enable` takes a package out of
    # `disabled`; `cmd role` reads and writes the SMS role's holder in `sms.role` (no file: none);
    # `getprop` reads the API level from `sdk` (36 without it); `/data/local/tmp/` is `guest-tmp/`
    # (FakeAdb::golden_messages_off leaves the golden's marker there). The wait for Messages'
    # process after the SMS answers at once.
    "m=/data/local/tmp/simee-messages-off; "*)
      pm() {
        [ "$1 $2 $3" = "enable --user 0" ] || { echo "fake pm: unhandled: $*" >&2; return 2; }
        touch "$d/disabled"; grep -vx "package:$4" "$d/disabled" > "$d/disabled.tmp"; mv "$d/disabled.tmp" "$d/disabled"
        echo "Package $4 new state: enabled"
      }
      getprop() { cat "$d/sdk" 2>/dev/null || echo 36; }
      cmd() {
        if [ "$(getprop)" -le 28 ]; then echo "cmd: Can't find service: $1" >&2; return 20; fi
        case "$1 $2 $3 $4 $5" in
          "role get-role-holders --user 0 android.app.role.SMS") cat "$d/sms.role" 2>/dev/null || true;;
          "role add-role-holder --user 0 android.app.role.SMS") echo "$6" > "$d/sms.role";;
          *) echo "fake cmd: unhandled: $*" >&2; return 2;;
        esac
      }
      mkdir -p "$d/guest-tmp"
      line=$(printf '%s' "$2" | sed "s#/data/local/tmp/#$d/guest-tmp/#g")
      ( eval "$line" ); exit $?;;
    # sim_android::malloc_debug: `setprop wrap.<pkg>` as root (`noroot` beside the script: no `su`),
    # the Android 12 fix's property (`zygote-loop`), `pidof` of every process, and the malloc_debug lines
    # of the log (`malloc.logcat`); `getprop wrap.` reads `wrap.stale` and fails with `wrap.unreadable`.
    *"setprop wrap."*)
      if [ -e "$d/noroot" ]; then echo "/system/bin/sh: su: inaccessible or not found" >&2; exit 127; fi
      case "$2" in *'""'*) rm -f "$d/wrap.stale";; esac;;
    # `/proc/<pid>/maps` as root: `malloc.maps` is what it holds, `maps.unreadable` fails the read.
    *"cat /proc/4321/maps")
      if [ -e "$d/noroot" ] || [ -e "$d/maps.unreadable" ]; then echo "cat: /proc/4321/maps: No such file or directory" >&2; exit 1; fi
      cat "$d/malloc.maps" 2>/dev/null || echo "7a1c000000-7a1c200000 r-xp 00000000 fd:05 1234  /apex/com.android.runtime/lib64/bionic/libc.so";;
    # `debuggerd -b <pid>` as root (#2972): `stacks.txt` beside the script is what it prints
    # (`stacks.unreadable`: it fails), else one thread waiting in its looper.
    *"debuggerd -b "*)
      if [ -e "$d/noroot" ] || [ -e "$d/stacks.unreadable" ]; then echo "debuggerd: failed to get process info: Permission denied" >&2; exit 1; fi
      cat "$d/stacks.txt" 2>/dev/null || printf '%s\n' '"main" sysTid=4321' '    #00 pc 00000000000b8658  /apex/com.android.runtime/lib64/bionic/libc.so (__epoll_pwait+8)';;
    # sim_android::net's socket listing, as root (google_apis has su), and its traffic counters.
    *"echo @net:fd;"*)
      case "$2" in *"echo @net:ss;"*) ss=1;; *) ss=0;; esac
      net_sockets;;
    *"mAppUidStatsMap"*) net_traffic;;
    *) echo "fake adb: unhandled: $2" >&2; exit 2;;
esac
"#;

const ADB_SHELL_PM: &str = r#"d="${0%/*}"
here="$d"
serial=""
[ "$1" = "-s" ] && serial="$2" && shift 2
# The network listings' tables: an API 36 guest's /proc/net, fds, ps and pm (trimmed).
net_owners() {
  printf '%s\n' '@net:ps' '  PID   UID USER           NAME' '    1     0 root           init' \
'  612  1000 system         system_server' ' 4321 10086 u0_a86         com.example.app' \
'@net:packages' 'package:com.example.app uid:10086' 'package:android uid:1000' 'package:com.android.settings uid:1000'
}
net_sockets() {
  printf '%s\n' '@net:root' '@net:tcp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 0F02000A:A1B2 2E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18002 2 0000000000000000 20 4 30 10 -1' \
'@net:tcp6' \
'  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 00000000000000000000000000000000:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 18003 1 0000000000000000 100 0 0 10 0' \
'   1: 0000000000000000FFFF00000F02000A:B000 0000000000000000FFFF00002E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18004 2 0000000000000000 20 4 30 10 -1' \
'@net:udp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops' \
'  100: 00000000:14E9 00000000:0000 07 00000000:00000000 00:00000000 00000000  1021        0 18005 2 0000000000000000 0' \
'@net:udp6'
  # `ss -tine`'s part, only when the listing asked for it (the shell command has `echo @net:ss;`).
  if [ "$ss" = 1 ]; then
    printf '%s\n' '@net:ss' \
'ESTAB 0 0 10.0.2.15:41394 216.58.46.46:443 uid:10086 ino:18002 sk:1a cgroup:/ <->' \
'	 cubic rto:204 rtt:3.1/1.5 mss:1448 cwnd:10 bytes_sent:2000 bytes_acked:1901 bytes_received:51200 segs_out:20 segs_in:60'
  fi
  printf '%s\n' '@net:fd' '/proc/612/fd:' 'lrwx------ 1 system system 64 2026-11-28 10:00 300 -> socket:[18003]' '' \
'/proc/4321/fd:' 'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 57 -> socket:[18002]' \
'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 58 -> socket:[18004]'
  net_owners
}
net_traffic() {
  printf '%s\n' '@net:bpf' 'BPF map status:' '  mAppUidStatsMap: OK' '  mStatsMapA: OK' 'TrafficController:' '  mAppUidStatsMap:' '    uid rxBytes rxPackets txBytes txPackets' \
'    1000 4096 10 2048 8' '    10086 123456 100 23456 50' '  mStatsMapA:'
  net_owners
}
installed() { printf 'package:android\npackage:com.android.systemui\npackage:com.google.android.apps.turbo\npackage:com.google.android.apps.wellbeing\npackage:com.google.android.partnersetup\n'; }
case "$2" in
    # sim_android::wear_direct: a rooted google_apis phone that serves a watch itself. The flag, the
    # server row and whether Play services listens are files beside the script (`wear.flag`,
    # `wear.row`, `wear.gms.listen`, per serial); the flag and the row make it listen once Play
    # services is nudged (the pairing-status broadcast) after a stop. Switches: `wear.noroot`,
    # `wear.nosqlite`, `wear.nomodule`, `wear.nodb` (no connection table until the first nudge with
    # the flag set), `wear.dump` (the WearableService dump).
    "pm path com.android.vending")
      if [ -e "$d/wear.pmfail.$serial" ]; then echo "Error: system server is busy" >&2; exit 1; fi
      if [ -e "$d/wear.stub.$serial" ]; then echo package:/product/app/LicenseChecker/LicenseChecker.apk
      else echo package:/product/priv-app/Phonesky/Phonesky.apk; fi;;
    "pm clear "*) echo Success;;
    "pm install-existing com.missing.app") echo "Error: java.lang.IllegalArgumentException: Unknown package: com.missing.app";;
    "pm install-existing "*) echo "Package ${2##* } installed for user: 0";;
    "pm uninstall com.missing.app") echo "Failure [DELETE_FAILED_INTERNAL_ERROR]";;
    "pm uninstall "*) echo "Success";;
    "pm list packages -3") printf 'package:com.example.app\npackage:com.example.zeta\n';;
    "pm list packages; echo @disabled; pm list packages -d") installed; echo @disabled; cat "$d/disabled" 2>/dev/null || true;;
    "pm disable-user "*|"pm enable "*)
      # The guest's flush suffix (profile::FLUSH) has semicolons of its own: it is cut off and
      # answered at the end, in order: `flush.stuck` beside the script (the file never changes:
      # @timeout), `noroot` (no su: @blind), else @flushed. The state is kept as the guest has it
      # when the flush runs, so a stop before it loses nothing here; the sequence is in adb.log.
      line=${2%%; f=/data/system/users/0/package-restrictions.xml*}
      echo "$line" | tr ';' '\n' | while read -r c; do
        p=${c##* }
        case "$c" in
          "pm disable-user --user 0 com.google.android.partnersetup")
            echo "Error: java.lang.IllegalArgumentException: Cannot disable a protected package: $p";;
          "pm disable-user --user 0 "*)
            grep -qx "package:$p" "$d/disabled" 2>/dev/null || echo "package:$p" >> "$d/disabled"
            echo "Package $p new state: disabled-user";;
          "pm enable --user 0 "*)
            grep -vx "package:$p" "$d/disabled" > "$d/disabled.tmp"; mv "$d/disabled.tmp" "$d/disabled"
            echo "Package $p new state: enabled";;
          "echo @disabled") echo @disabled;;
          "pm list packages -d") cat "$d/disabled" 2>/dev/null || true;;
        esac
      done
      if [ "$line" != "$2" ]; then
        if [ -e "$d/flush.stuck" ]; then echo @timeout
        elif [ -e "$d/noroot" ]; then echo @blind
        else echo @flushed; fi
      fi;;
    "pm list packages -3 -f") printf 'package:/data/app/~~Ab==/com.example.app-Cd==/base.apk=com.example.app\n';;
    "pm list packages") printf 'package:com.android.settings\npackage:com.example.zeta\npackage:android\npackage:com.example.app\n';;
    "pm path com.example.app") [ -e "$d/base.apk" ] && echo "package:/data/app/~~Ab==/com.example.app-Cd==/base.apk"; true;;
    "pm grant 'com.example.app' 'android.permission.POST_NOTIFICATIONS'")
      echo "$2" >> "$d/notif.log"; echo true > "$d/perm.post"; rm -f "$d/uidops.POST_NOTIFICATION";;
    "pm revoke 'com.example.app' 'android.permission.POST_NOTIFICATIONS'")
      echo "$2" >> "$d/notif.log"; echo false > "$d/perm.post"; echo ignore > "$d/uidops.POST_NOTIFICATION";;
    # `users` and `getprop` (#2474): `users.list` beside the script is `pm list users`' answer (user 0 and
    # a work profile without it), `users.current` the current user (0), `users.broken` makes `pm` print
    # an error on a zero exit and `users.nocurrent` makes `am` print its usage; `getprop` lists a few
    # properties, an `ro.build.type` of `user` with `noroot` beside the script.
    "pm list users")
      if [ -e "$d/users.broken" ]; then echo "Error: java.lang.IllegalStateException: system server is dead"; exit 0; fi
      if [ -e "$d/users.list" ]; then cat "$d/users.list"; else printf 'Users:\n\tUserInfo{0:Owner:c13} running\n\tUserInfo{10:Work:1030}\n'; fi;;
    # `app_links` (#2440): `applinks.state` holds example.com's state (`none` at first); a `set-app-links`
    # writes the code it was given, a verify makes it `verified` and a reset puts back `none`.
    "pm get-app-links "*"com.nope"*) echo "Error: unknown package: com.nope" >&2; exit 1;;
    "pm get-app-links "*)
      printf '%s\n' 'com.example.app:' '    ID: 01234567-89ab-cdef-0123-456789abcdef' '    Signatures: [1A:2B:3C]' '    Domain verification state:' "      example.com: $(cat "$d/applinks.state" 2>/dev/null || echo none)" '    User 0:' '      Verification link handling allowed: true' '      Selection state:' '        Enabled:' "          $(cat "$d/applinks.selected" 2>/dev/null || echo none.example)";;
    "pm set-app-links-user-selection "*) case "$2" in *" true "*) echo example.com > "$d/applinks.selected";; *) rm -f "$d/applinks.selected";; esac;;
    "pm set-app-links "*) set -- $2; echo "$5" > "$d/applinks.state";;
    "pm verify-app-links "*) echo verified > "$d/applinks.state";;
    "pm reset-app-links "*) rm -f "$d/applinks.state" "$d/applinks.selected";;
    # sim_android::malloc_debug: `setprop wrap.<pkg>` as root (`noroot` beside the script: no `su`),
    # the Android 12 fix's property (`zygote-loop`), `pidof` of every process, and the malloc_debug lines
    # of the log (`malloc.logcat`); `getprop wrap.` reads `wrap.stale` and fails with `wrap.unreadable`.
    *"setprop wrap."*)
      if [ -e "$d/noroot" ]; then echo "/system/bin/sh: su: inaccessible or not found" >&2; exit 127; fi
      case "$2" in *'""'*) rm -f "$d/wrap.stale";; esac;;
    # `/proc/<pid>/maps` as root: `malloc.maps` is what it holds, `maps.unreadable` fails the read.
    *"cat /proc/4321/maps")
      if [ -e "$d/noroot" ] || [ -e "$d/maps.unreadable" ]; then echo "cat: /proc/4321/maps: No such file or directory" >&2; exit 1; fi
      cat "$d/malloc.maps" 2>/dev/null || echo "7a1c000000-7a1c200000 r-xp 00000000 fd:05 1234  /apex/com.android.runtime/lib64/bionic/libc.so";;
    # `debuggerd -b <pid>` as root (#2972): `stacks.txt` beside the script is what it prints
    # (`stacks.unreadable`: it fails), else one thread waiting in its looper.
    *"debuggerd -b "*)
      if [ -e "$d/noroot" ] || [ -e "$d/stacks.unreadable" ]; then echo "debuggerd: failed to get process info: Permission denied" >&2; exit 1; fi
      cat "$d/stacks.txt" 2>/dev/null || printf '%s\n' '"main" sysTid=4321' '    #00 pc 00000000000b8658  /apex/com.android.runtime/lib64/bionic/libc.so (__epoll_pwait+8)';;
    # sim_android::net's socket listing, as root (google_apis has su), and its traffic counters.
    *"echo @net:fd;"*)
      case "$2" in *"echo @net:ss;"*) ss=1;; *) ss=0;; esac
      net_sockets;;
    *"mAppUidStatsMap"*) net_traffic;;
    *) echo "fake adb: unhandled: $2" >&2; exit 2;;
esac
"#;

const ADB_SHELL_PS: &str = r#"d="${0%/*}"
here="$d"
serial=""
[ "$1" = "-s" ] && serial="$2" && shift 2
ps_rows() {
  printf '%s\n' \
'  PID  PPID %CPU    RSS ELAPSED NAME                    CMDLINE' \
'    1     0  0.0  11304   15:02 init                    /system/bin/init second_stage' \
'    2     0  0.0      0   15:02 [kthreadd]              [kthreadd]' \
'  310     1  0.1   2620   14:58 zygote64                zygote64' \
'  311     1  0.0   2100   14:58 zygote                  zygote' \
'  612   310  3.2 301520   14:50 system_server           system_server' \
'  520     1  0.4  20480   14:58 surfaceflinger          /system/bin/surfaceflinger --flag' \
'  200     1  0.0   4012   15:00 servicemanager          /system/bin/servicemanager' \
'  201     1  0.0   4400   15:00 hwservicemanager        /system/system_ext/bin/hwservicemanager' \
'  202     1  0.0   3300   15:00 vndservicemanager       /vendor/bin/vndservicemanager /dev/vndbinder' \
'  203     1  0.0   9120   15:00 vold                    /system/bin/vold --blkid_context=u:r:blkid:s0' \
'  204     1  0.0   3010   15:00 lmkd                    /system/bin/lmkd' \
'  205     1  0.1   8200   15:00 logd                    /system/bin/logd' \
'  206     1  0.2   7300   15:00 adbd                    /apex/com.android.adbd/bin/adbd --root_seclabel=u:r:su:s0' \
'  207     1  0.0   9300   15:00 netd                    /system/bin/netd' \
'  208     1  0.0   9400   15:00 installd                /system/bin/installd' \
'  209     1  0.0   2200   15:01 ueventd                 /system/bin/ueventd' \
'  210     1  0.0   9500   15:00 keystore2               /system/bin/keystore2 /data/misc/keystore' \
'  211     1  0.0   9600   15:00 statsd                  /apex/com.android.os.statsd/bin/statsd' \
'  530     1  0.0  12000   14:58 cameraserver            /system/bin/cameraserver' \
'  900   310  1.5 180224   14:40 com.android.systemui    com.android.systemui' \
' 4321   310  7.9 120332   00:42 com.example.app         com.example.app' \
' 4400   310  7.9  60112   00:40 com.example.app:remote  com.example.app:remote' \
' 4500   310  0.0  50000   00:30 com.google.android.gms.persistent com.google.android.gms.persistent'
}
# The network listings' tables: an API 36 guest's /proc/net, fds, ps and pm (trimmed).
net_owners() {
  printf '%s\n' '@net:ps' '  PID   UID USER           NAME' '    1     0 root           init' \
'  612  1000 system         system_server' ' 4321 10086 u0_a86         com.example.app' \
'@net:packages' 'package:com.example.app uid:10086' 'package:android uid:1000' 'package:com.android.settings uid:1000'
}
net_sockets() {
  printf '%s\n' '@net:root' '@net:tcp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 0F02000A:A1B2 2E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18002 2 0000000000000000 20 4 30 10 -1' \
'@net:tcp6' \
'  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 00000000000000000000000000000000:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 18003 1 0000000000000000 100 0 0 10 0' \
'   1: 0000000000000000FFFF00000F02000A:B000 0000000000000000FFFF00002E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18004 2 0000000000000000 20 4 30 10 -1' \
'@net:udp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops' \
'  100: 00000000:14E9 00000000:0000 07 00000000:00000000 00:00000000 00000000  1021        0 18005 2 0000000000000000 0' \
'@net:udp6'
  # `ss -tine`'s part, only when the listing asked for it (the shell command has `echo @net:ss;`).
  if [ "$ss" = 1 ]; then
    printf '%s\n' '@net:ss' \
'ESTAB 0 0 10.0.2.15:41394 216.58.46.46:443 uid:10086 ino:18002 sk:1a cgroup:/ <->' \
'	 cubic rto:204 rtt:3.1/1.5 mss:1448 cwnd:10 bytes_sent:2000 bytes_acked:1901 bytes_received:51200 segs_out:20 segs_in:60'
  fi
  printf '%s\n' '@net:fd' '/proc/612/fd:' 'lrwx------ 1 system system 64 2026-11-28 10:00 300 -> socket:[18003]' '' \
'/proc/4321/fd:' 'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 57 -> socket:[18002]' \
'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 58 -> socket:[18004]'
  net_owners
}
net_traffic() {
  printf '%s\n' '@net:bpf' 'BPF map status:' '  mAppUidStatsMap: OK' '  mStatsMapA: OK' 'TrafficController:' '  mAppUidStatsMap:' '    uid rxBytes rxPackets txBytes txPackets' \
'    1000 4096 10 2048 8' '    10086 123456 100 23456 50' '  mStatsMapA:'
  net_owners
}
# One /proc/<pid>/stat line: pid, comm, ppid, utime and stime ticks.
stat() { echo "$1 ($2) S $3 1 1 0 -1 4194560 100 0 0 0 $4 $5 0 0 20 0 1 0 100 0 0"; }
case "$2" in
    # sim_android::malloc_debug: `setprop wrap.<pkg>` as root (`noroot` beside the script: no `su`),
    # the Android 12 fix's property (`zygote-loop`), `pidof` of every process, and the malloc_debug lines
    # of the log (`malloc.logcat`); `getprop wrap.` reads `wrap.stale` and fails with `wrap.unreadable`.
    *"setprop wrap."*)
      if [ -e "$d/noroot" ]; then echo "/system/bin/sh: su: inaccessible or not found" >&2; exit 127; fi
      case "$2" in *'""'*) rm -f "$d/wrap.stale";; esac;;
    # `/proc/<pid>/maps` as root: `malloc.maps` is what it holds, `maps.unreadable` fails the read.
    *"cat /proc/4321/maps")
      if [ -e "$d/noroot" ] || [ -e "$d/maps.unreadable" ]; then echo "cat: /proc/4321/maps: No such file or directory" >&2; exit 1; fi
      cat "$d/malloc.maps" 2>/dev/null || echo "7a1c000000-7a1c200000 r-xp 00000000 fd:05 1234  /apex/com.android.runtime/lib64/bionic/libc.so";;
    "ps -A -o PID,PPID,%CPU,RSS,ETIME,NAME,CMDLINE") ps_rows;;
    # sim_core::app_usage::COMMAND: the process table, then uptime and `stat|statm` per process.
    "ps -A -o PID,PPID,NAME; echo @stat;"*)
      printf '  PID  PPID NAME\n  310     1 zygote64\n 4321   310 com.example.app\n@stat\n500.50\n'
      printf '4321 (com.example.app) S 310 310 310 0 -1 0 0 0 0 0 90 30 0 0 20 0 30 0 1000 3000000000 30000 1|900000 30000 1 1 0 100 0\n';;
    "ps -A -o PID,PPID,%CPU,RSS,ETIME,NAME,CMDLINE; echo @packages; pm list packages")
      ps_rows; echo @packages; printf 'package:android\npackage:com.android.systemui\npackage:com.example.app\n';;
    # `debuggerd -b <pid>` as root (#2972): `stacks.txt` beside the script is what it prints
    # (`stacks.unreadable`: it fails), else one thread waiting in its looper.
    *"debuggerd -b "*)
      if [ -e "$d/noroot" ] || [ -e "$d/stacks.unreadable" ]; then echo "debuggerd: failed to get process info: Permission denied" >&2; exit 1; fi
      cat "$d/stacks.txt" 2>/dev/null || printf '%s\n' '"main" sysTid=4321' '    #00 pc 00000000000b8658  /apex/com.android.runtime/lib64/bionic/libc.so (__epoll_pwait+8)';;
    # sim_android::net's socket listing, as root (google_apis has su), and its traffic counters.
    *"echo @net:fd;"*)
      case "$2" in *"echo @net:ss;"*) ss=1;; *) ss=0;; esac
      net_sockets;;
    *"mAppUidStatsMap"*) net_traffic;;
    *) echo "fake adb: unhandled: $2" >&2; exit 2;;
esac
"#;

const ADB_SHELL_SETTINGS: &str = r#"d="${0%/*}"
here="$d"
serial=""
[ "$1" = "-s" ] && serial="$2" && shift 2
# The network listings' tables: an API 36 guest's /proc/net, fds, ps and pm (trimmed).
net_owners() {
  printf '%s\n' '@net:ps' '  PID   UID USER           NAME' '    1     0 root           init' \
'  612  1000 system         system_server' ' 4321 10086 u0_a86         com.example.app' \
'@net:packages' 'package:com.example.app uid:10086' 'package:android uid:1000' 'package:com.android.settings uid:1000'
}
net_sockets() {
  printf '%s\n' '@net:root' '@net:tcp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 0F02000A:A1B2 2E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18002 2 0000000000000000 20 4 30 10 -1' \
'@net:tcp6' \
'  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 00000000000000000000000000000000:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 18003 1 0000000000000000 100 0 0 10 0' \
'   1: 0000000000000000FFFF00000F02000A:B000 0000000000000000FFFF00002E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18004 2 0000000000000000 20 4 30 10 -1' \
'@net:udp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops' \
'  100: 00000000:14E9 00000000:0000 07 00000000:00000000 00:00000000 00000000  1021        0 18005 2 0000000000000000 0' \
'@net:udp6'
  # `ss -tine`'s part, only when the listing asked for it (the shell command has `echo @net:ss;`).
  if [ "$ss" = 1 ]; then
    printf '%s\n' '@net:ss' \
'ESTAB 0 0 10.0.2.15:41394 216.58.46.46:443 uid:10086 ino:18002 sk:1a cgroup:/ <->' \
'	 cubic rto:204 rtt:3.1/1.5 mss:1448 cwnd:10 bytes_sent:2000 bytes_acked:1901 bytes_received:51200 segs_out:20 segs_in:60'
  fi
  printf '%s\n' '@net:fd' '/proc/612/fd:' 'lrwx------ 1 system system 64 2026-11-28 10:00 300 -> socket:[18003]' '' \
'/proc/4321/fd:' 'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 57 -> socket:[18002]' \
'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 58 -> socket:[18004]'
  net_owners
}
net_traffic() {
  printf '%s\n' '@net:bpf' 'BPF map status:' '  mAppUidStatsMap: OK' '  mStatsMapA: OK' 'TrafficController:' '  mAppUidStatsMap:' '    uid rxBytes rxPackets txBytes txPackets' \
'    1000 4096 10 2048 8' '    10086 123456 100 23456 50' '  mStatsMapA:'
  net_owners
}
case "$2" in
    "settings get secure cw.oem_companion_package") cat "$d/wear.setting.$serial" 2>/dev/null || echo null;;
    "settings get secure 'enabled_notification_listeners'") if [ -s "$d/notif.listeners" ]; then paste -sd: "$d/notif.listeners"; else echo null; fi;;
    "settings get secure 'enabled_notification_policy_access_packages'")
      if [ -e "$d/notif.dnd-setting" ] && [ -s "$d/notif.dnd" ]; then paste -sd: "$d/notif.dnd"; else echo null; fi;;
    "settings get global enable_freeform_support"|"settings get global force_resizable_activities") cat "$d/wm.setting.${2##* }" 2>/dev/null || echo null;;
    "settings put global enable_freeform_support "*|"settings put global force_resizable_activities "*)
      k=${2#settings put global }; echo "$2" >> "$d/wm.log"; echo "${k#* }" > "$d/wm.setting.${k%% *}";;
    # sim_android::malloc_debug: `setprop wrap.<pkg>` as root (`noroot` beside the script: no `su`),
    # the Android 12 fix's property (`zygote-loop`), `pidof` of every process, and the malloc_debug lines
    # of the log (`malloc.logcat`); `getprop wrap.` reads `wrap.stale` and fails with `wrap.unreadable`.
    *"setprop wrap."*)
      if [ -e "$d/noroot" ]; then echo "/system/bin/sh: su: inaccessible or not found" >&2; exit 127; fi
      case "$2" in *'""'*) rm -f "$d/wrap.stale";; esac;;
    # `/proc/<pid>/maps` as root: `malloc.maps` is what it holds, `maps.unreadable` fails the read.
    *"cat /proc/4321/maps")
      if [ -e "$d/noroot" ] || [ -e "$d/maps.unreadable" ]; then echo "cat: /proc/4321/maps: No such file or directory" >&2; exit 1; fi
      cat "$d/malloc.maps" 2>/dev/null || echo "7a1c000000-7a1c200000 r-xp 00000000 fd:05 1234  /apex/com.android.runtime/lib64/bionic/libc.so";;
    # `debuggerd -b <pid>` as root (#2972): `stacks.txt` beside the script is what it prints
    # (`stacks.unreadable`: it fails), else one thread waiting in its looper.
    *"debuggerd -b "*)
      if [ -e "$d/noroot" ] || [ -e "$d/stacks.unreadable" ]; then echo "debuggerd: failed to get process info: Permission denied" >&2; exit 1; fi
      cat "$d/stacks.txt" 2>/dev/null || printf '%s\n' '"main" sysTid=4321' '    #00 pc 00000000000b8658  /apex/com.android.runtime/lib64/bionic/libc.so (__epoll_pwait+8)';;
    # sim_android::inspect and certs: the global HTTP proxy is `http_proxy` beside the script.
    # The CA stores are directories beside it: `ca.img` the image's system store, `ca.ovl` simee's
    # tmpfs over it (with `ca.added` listing what simee added), `ca.user` the user store and
    # `ca.off` the system CAs turned off in Settings (`noroot`: no su, as a google_play image).
    # The guest has the APEX store unless `noapex` is there: `ca.apex` when it exists, else
    # `ca.img` serves as both; `extra-opts` is `dalvik.vm.extra-opts`. An empty `ca.apex` is an
    # APEX directory with no files, which Conscrypt passes over (a probe that tests only `-d`
    # takes it for the store). Installing into the system store copies the stores into the tmpfs
    # in the order the script's `for D in <first> <last>;` names them, the later winning a name.
    # `ca.apexmounts` lists the mounts over the APEX store, bottom to top, by source (`simee-ca`
    # for simee's bind, anything else another tool's); `ca.ovl.src` is simee's tmpfs's source
    # (`simee-ca` unless an older simee mounted it as `tmpfs`), `ca.sysmounts` other tools' mounts
    # over the system store, on top of it.
    "settings put global http_proxy "*) echo "${2##* }" > "$d/http_proxy";;
    "settings delete global http_proxy") rm -f "$d/http_proxy";;
    "settings get global http_proxy") cat "$d/http_proxy" 2>/dev/null || echo null;;
    "settings get global airplane_mode_on") cat "${0%/*}/airplane" 2>/dev/null || echo 0;;
    "settings put global airplane_mode_on "*) echo "${2##* }" > "${0%/*}/airplane";;
    # After the airplane-mode arm above: case takes the first match.
    "settings put "*) ;;
    "settings get secure default_input_method"|"settings --user current get secure default_input_method") echo com.example.ime/.Service;;
    # sim_api's `system` reads keys no test set: no row.
    "settings get "*) echo null;;
    # sim_android::settings (#2444): any table lists two rows; a bad namespace is refused as the
    # guest refuses it (exit 255).
    "settings list bogus") echo "Invalid namespace 'bogus'"; exit 255;;
    "settings list "*|"settings --user "*" list "*) printf 'accelerometer_rotation=1\nfont_scale=1.0\n';;
    # sim_android::net's socket listing, as root (google_apis has su), and its traffic counters.
    *"echo @net:fd;"*)
      case "$2" in *"echo @net:ss;"*) ss=1;; *) ss=0;; esac
      net_sockets;;
    *"mAppUidStatsMap"*) net_traffic;;
    *) echo "fake adb: unhandled: $2" >&2; exit 2;;
esac
"#;

const ADB_SHELL_SH: &str = r#"d="${0%/*}"
here="$d"
serial=""
[ "$1" = "-s" ] && serial="$2" && shift 2
# The network listings' tables: an API 36 guest's /proc/net, fds, ps and pm (trimmed).
net_owners() {
  printf '%s\n' '@net:ps' '  PID   UID USER           NAME' '    1     0 root           init' \
'  612  1000 system         system_server' ' 4321 10086 u0_a86         com.example.app' \
'@net:packages' 'package:com.example.app uid:10086' 'package:android uid:1000' 'package:com.android.settings uid:1000'
}
net_sockets() {
  printf '%s\n' '@net:root' '@net:tcp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 0F02000A:A1B2 2E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18002 2 0000000000000000 20 4 30 10 -1' \
'@net:tcp6' \
'  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 00000000000000000000000000000000:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 18003 1 0000000000000000 100 0 0 10 0' \
'   1: 0000000000000000FFFF00000F02000A:B000 0000000000000000FFFF00002E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18004 2 0000000000000000 20 4 30 10 -1' \
'@net:udp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops' \
'  100: 00000000:14E9 00000000:0000 07 00000000:00000000 00:00000000 00000000  1021        0 18005 2 0000000000000000 0' \
'@net:udp6'
  # `ss -tine`'s part, only when the listing asked for it (the shell command has `echo @net:ss;`).
  if [ "$ss" = 1 ]; then
    printf '%s\n' '@net:ss' \
'ESTAB 0 0 10.0.2.15:41394 216.58.46.46:443 uid:10086 ino:18002 sk:1a cgroup:/ <->' \
'	 cubic rto:204 rtt:3.1/1.5 mss:1448 cwnd:10 bytes_sent:2000 bytes_acked:1901 bytes_received:51200 segs_out:20 segs_in:60'
  fi
  printf '%s\n' '@net:fd' '/proc/612/fd:' 'lrwx------ 1 system system 64 2026-11-28 10:00 300 -> socket:[18003]' '' \
'/proc/4321/fd:' 'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 57 -> socket:[18002]' \
'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 58 -> socket:[18004]'
  net_owners
}
net_traffic() {
  printf '%s\n' '@net:bpf' 'BPF map status:' '  mAppUidStatsMap: OK' '  mStatsMapA: OK' 'TrafficController:' '  mAppUidStatsMap:' '    uid rxBytes rxPackets txBytes txPackets' \
'    1000 4096 10 2048 8' '    10086 123456 100 23456 50' '  mStatsMapA:'
  net_owners
}
case "$2" in
    # sim_android::vm_profile: kallsyms read as root with kptr_restrict lowered for the read.
    "su 0 sh -c "*"/proc/kallsyms"*|"sh -c "*"/proc/kallsyms"*)
      printf '%s\n' 'ffffffc008000000 T _text' 'ffffffc008010000 T do_idle' 'ffffffc008011000 T _etext';;
    "sh -c 'am broadcast -a com.google.android.gms.phenotype.FLAG_OVERRIDE "*|"sh -c 'if [ -f "*"then /data/local/tmp/simee-sqlite3 "*)
      # Without root (adbd restarted by `root`), a Play phone can do neither.
      if [ ! -e "$d/wear.root.$serial" ]; then echo "Permission denied"; exit 1; fi
      case "$2" in
        *FLAG_OVERRIDE*) touch "$d/wear.flag.$serial"; echo "Broadcast completed: result=0";;
        *"count(*)"*) if [ -e "$d/wear.row.$serial" ]; then echo 1; else echo 0; fi;;
        *"insert into"*) touch "$d/wear.row.$serial";;
      esac;;
    # sim_android::malloc_debug: `setprop wrap.<pkg>` as root (`noroot` beside the script: no `su`),
    # the Android 12 fix's property (`zygote-loop`), `pidof` of every process, and the malloc_debug lines
    # of the log (`malloc.logcat`); `getprop wrap.` reads `wrap.stale` and fails with `wrap.unreadable`.
    *"setprop wrap."*)
      if [ -e "$d/noroot" ]; then echo "/system/bin/sh: su: inaccessible or not found" >&2; exit 127; fi
      case "$2" in *'""'*) rm -f "$d/wrap.stale";; esac;;
    # `/proc/<pid>/maps` as root: `malloc.maps` is what it holds, `maps.unreadable` fails the read.
    *"cat /proc/4321/maps")
      if [ -e "$d/noroot" ] || [ -e "$d/maps.unreadable" ]; then echo "cat: /proc/4321/maps: No such file or directory" >&2; exit 1; fi
      cat "$d/malloc.maps" 2>/dev/null || echo "7a1c000000-7a1c200000 r-xp 00000000 fd:05 1234  /apex/com.android.runtime/lib64/bionic/libc.so";;
    # `debuggerd -b <pid>` as root (#2972): `stacks.txt` beside the script is what it prints
    # (`stacks.unreadable`: it fails), else one thread waiting in its looper.
    *"debuggerd -b "*)
      if [ -e "$d/noroot" ] || [ -e "$d/stacks.unreadable" ]; then echo "debuggerd: failed to get process info: Permission denied" >&2; exit 1; fi
      cat "$d/stacks.txt" 2>/dev/null || printf '%s\n' '"main" sysTid=4321' '    #00 pc 00000000000b8658  /apex/com.android.runtime/lib64/bionic/libc.so (__epoll_pwait+8)';;
    # sim_android::net's socket listing, as root (google_apis has su), and its traffic counters.
    *"echo @net:fd;"*)
      case "$2" in *"echo @net:ss;"*) ss=1;; *) ss=0;; esac
      net_sockets;;
    *"mAppUidStatsMap"*) net_traffic;;
    *) echo "fake adb: unhandled: $2" >&2; exit 2;;
esac
"#;

const ADB_SHELL_SU: &str = r#"d="${0%/*}"
here="$d"
serial=""
[ "$1" = "-s" ] && serial="$2" && shift 2
# The media stream's volume index (0..25, 5 at first) and mute, kept beside the script.
music_volume() { cat "$here/music.volume" 2>/dev/null || echo 5; }
# What the guest's VolumeCtrl (`cmd media_session volume`, `media volume`) prints for --stream 3.
volume_ctrl() {
  printf '[V] will control stream=3\n'
  case "$1" in
    "--stream 3 --get") ;;
    "--stream 3 --set "*" --get")
      n=${1#--stream 3 --set }; n=${n% --get}
      if [ "$n" -gt 25 ] 2>/dev/null || [ "$n" -lt 0 ] 2>/dev/null; then
        printf '[V] will set volume\n[V] will get volume\n[V] Connecting to AudioService\n'
        echo "Error: invalid volume index $n for stream 3 (should be in [0..25])" >&2; return 0
      fi
      # API 34's AudioService refuses the shell's VolumeCtrl (it notes AUDIO_MEDIA_VOLUME for the
      # package com.android.server.media on uid 2000, which fails) and logs it; root's goes through.
      # An index of 0 mutes the stream and any other unmutes it, as AudioService does.
      if [ ! -e "$here/fixed-volume" ] && { [ ! -e "$here/api34" ] || [ "$root" = 1 ]; }; then
        echo "$n" > "$here/music.volume"
        if [ "$n" = 0 ]; then touch "$here/music.muted"; else rm -f "$here/music.muted"; fi
      fi
      printf '[V] will set volume\n';;
    *) echo "fake adb: unhandled volume: $1" >&2; return 2;;
  esac
  printf '[V] will get volume\n[V] Connecting to AudioService\n[V] volume is %s in range [0..25]\n' "$(music_volume)"
}
# The network listings' tables: an API 36 guest's /proc/net, fds, ps and pm (trimmed).
net_owners() {
  printf '%s\n' '@net:ps' '  PID   UID USER           NAME' '    1     0 root           init' \
'  612  1000 system         system_server' ' 4321 10086 u0_a86         com.example.app' \
'@net:packages' 'package:com.example.app uid:10086' 'package:android uid:1000' 'package:com.android.settings uid:1000'
}
net_sockets() {
  printf '%s\n' '@net:root' '@net:tcp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 0F02000A:A1B2 2E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18002 2 0000000000000000 20 4 30 10 -1' \
'@net:tcp6' \
'  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 00000000000000000000000000000000:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 18003 1 0000000000000000 100 0 0 10 0' \
'   1: 0000000000000000FFFF00000F02000A:B000 0000000000000000FFFF00002E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18004 2 0000000000000000 20 4 30 10 -1' \
'@net:udp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops' \
'  100: 00000000:14E9 00000000:0000 07 00000000:00000000 00:00000000 00000000  1021        0 18005 2 0000000000000000 0' \
'@net:udp6'
  # `ss -tine`'s part, only when the listing asked for it (the shell command has `echo @net:ss;`).
  if [ "$ss" = 1 ]; then
    printf '%s\n' '@net:ss' \
'ESTAB 0 0 10.0.2.15:41394 216.58.46.46:443 uid:10086 ino:18002 sk:1a cgroup:/ <->' \
'	 cubic rto:204 rtt:3.1/1.5 mss:1448 cwnd:10 bytes_sent:2000 bytes_acked:1901 bytes_received:51200 segs_out:20 segs_in:60'
  fi
  printf '%s\n' '@net:fd' '/proc/612/fd:' 'lrwx------ 1 system system 64 2026-11-28 10:00 300 -> socket:[18003]' '' \
'/proc/4321/fd:' 'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 57 -> socket:[18002]' \
'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 58 -> socket:[18004]'
  net_owners
}
net_traffic() {
  printf '%s\n' '@net:bpf' 'BPF map status:' '  mAppUidStatsMap: OK' '  mStatsMapA: OK' 'TrafficController:' '  mAppUidStatsMap:' '    uid rxBytes rxPackets txBytes txPackets' \
'    1000 4096 10 2048 8' '    10086 123456 100 23456 50' '  mStatsMapA:'
  net_owners
}
case "$2" in
    "su 0 id -u")
      if [ -e "$d/wear.noroot.$serial" ] || [ -e "$d/noroot" ]; then echo "/system/bin/sh: su: inaccessible or not found" >&2; exit 127; fi
      echo 0;;
    # sim_android::vm_profile: kallsyms read as root with kptr_restrict lowered for the read.
    "su 0 sh -c "*"/proc/kallsyms"*|"sh -c "*"/proc/kallsyms"*)
      printf '%s\n' 'ffffffc008000000 T _text' 'ffffffc008010000 T do_idle' 'ffffffc008011000 T _etext';;
    "su 0 sh -c 'am broadcast -a com.google.android.gms.phenotype.FLAG_OVERRIDE "*)
      # `wear.upgrade`: the first override on a fresh Play services starts a Phenotype upgrade that
      # a nudge finishes (`wear.upgrade.stuck`: never) and the override is lost with it.
      if [ -e "$d/wear.upgrade.$serial" ] && [ ! -e "$d/wear.flag.$serial" ] && [ ! -e "$d/wear.upgraded.$serial" ]; then
        touch "$d/wear.upgrading.$serial"
      else
        case "$2" in *"values false"*) rm -f "$d/wear.flag.$serial";; *) touch "$d/wear.flag.$serial";; esac
      fi
      printf 'Broadcasting: Intent { act=com.google.android.gms.phenotype.FLAG_OVERRIDE }\nBroadcast completed: result=0\n';;
    "su 0 sh -c 'if [ -f "*"then sqlite3 "*)
      case "$2" in *pragma_table_info*)
        if [ -e "$d/wear.upgrading.$serial" ]; then echo 0; else echo 1; fi; exit 0;;
      esac
      if [ -e "$d/wear.nodb.$serial" ]; then echo "Error: unable to open database file"; exit 0; fi
      case "$2" in
        *"count(*)"*) if [ -e "$d/wear.row.$serial" ]; then echo 1; else echo 0; fi;;
        *"insert into"*) touch "$d/wear.row.$serial";;
        *"delete from"*) rm -f "$d/wear.row.$serial" "$d/wear.gms.listen.$serial";;
      esac;;
    # sim_android::malloc_debug: `setprop wrap.<pkg>` as root (`noroot` beside the script: no `su`),
    # the Android 12 fix's property (`zygote-loop`), `pidof` of every process, and the malloc_debug lines
    # of the log (`malloc.logcat`); `getprop wrap.` reads `wrap.stale` and fails with `wrap.unreadable`.
    *"setprop wrap."*)
      if [ -e "$d/noroot" ]; then echo "/system/bin/sh: su: inaccessible or not found" >&2; exit 127; fi
      case "$2" in *'""'*) rm -f "$d/wrap.stale";; esac;;
    # `/proc/<pid>/maps` as root: `malloc.maps` is what it holds, `maps.unreadable` fails the read.
    *"cat /proc/4321/maps")
      if [ -e "$d/noroot" ] || [ -e "$d/maps.unreadable" ]; then echo "cat: /proc/4321/maps: No such file or directory" >&2; exit 1; fi
      cat "$d/malloc.maps" 2>/dev/null || echo "7a1c000000-7a1c200000 r-xp 00000000 fd:05 1234  /apex/com.android.runtime/lib64/bionic/libc.so";;
    "su 0 kill -9 520"|"su 0 kill -9 530") ;;
    "su 0 kill -15 530") echo "/system/bin/sh: su: inaccessible or not found" >&2; exit 127;;
    # `debuggerd -b <pid>` as root (#2972): `stacks.txt` beside the script is what it prints
    # (`stacks.unreadable`: it fails), else one thread waiting in its looper.
    *"debuggerd -b "*)
      if [ -e "$d/noroot" ] || [ -e "$d/stacks.unreadable" ]; then echo "debuggerd: failed to get process info: Permission denied" >&2; exit 1; fi
      cat "$d/stacks.txt" 2>/dev/null || printf '%s\n' '"main" sysTid=4321' '    #00 pc 00000000000b8658  /apex/com.android.runtime/lib64/bionic/libc.so (__epoll_pwait+8)';;
    "su 0 cmd media_session volume "*)
      if [ -e "$d/noroot" ]; then echo "/system/bin/sh: su: inaccessible or not found" >&2; exit 127; fi
      root=1 volume_ctrl "${2#su 0 cmd media_session volume }";;
    # sim_android::net's socket listing, as root (google_apis has su), and its traffic counters.
    *"echo @net:fd;"*)
      case "$2" in *"echo @net:ss;"*) ss=1;; *) ss=0;; esac
      net_sockets;;
    *"mAppUidStatsMap"*) net_traffic;;
    # `exec {root: true}` (#2474): the same line under `su 0 sh -c`, logged as `root.log` beside the
    # script (the stop line too), and run as the shell would run what `su` hands it.
    "su 0 sh -c "*"simee_start() "*)
      echo "$2" >> "${0%/*}/root.log"
      PATH="${0%/*}/shims:$PATH" /bin/sh -c "${2#su 0 }" & wait $!; exit $?;;
    *) echo "fake adb: unhandled: $2" >&2; exit 2;;
esac
"#;

const ADB_SHELL_MISC: &str = r#"d="${0%/*}"
here="$d"
serial=""
[ "$1" = "-s" ] && serial="$2" && shift 2
# The media stream's volume index (0..25, 5 at first) and mute, kept beside the script.
music_volume() { cat "$here/music.volume" 2>/dev/null || echo 5; }
# What the guest's VolumeCtrl (`cmd media_session volume`, `media volume`) prints for --stream 3.
volume_ctrl() {
  printf '[V] will control stream=3\n'
  case "$1" in
    "--stream 3 --get") ;;
    "--stream 3 --set "*" --get")
      n=${1#--stream 3 --set }; n=${n% --get}
      if [ "$n" -gt 25 ] 2>/dev/null || [ "$n" -lt 0 ] 2>/dev/null; then
        printf '[V] will set volume\n[V] will get volume\n[V] Connecting to AudioService\n'
        echo "Error: invalid volume index $n for stream 3 (should be in [0..25])" >&2; return 0
      fi
      # API 34's AudioService refuses the shell's VolumeCtrl (it notes AUDIO_MEDIA_VOLUME for the
      # package com.android.server.media on uid 2000, which fails) and logs it; root's goes through.
      # An index of 0 mutes the stream and any other unmutes it, as AudioService does.
      if [ ! -e "$here/fixed-volume" ] && { [ ! -e "$here/api34" ] || [ "$root" = 1 ]; }; then
        echo "$n" > "$here/music.volume"
        if [ "$n" = 0 ]; then touch "$here/music.muted"; else rm -f "$here/music.muted"; fi
      fi
      printf '[V] will set volume\n';;
    *) echo "fake adb: unhandled volume: $1" >&2; return 2;;
  esac
  printf '[V] will get volume\n[V] Connecting to AudioService\n[V] volume is %s in range [0..25]\n' "$(music_volume)"
}
# The network listings' tables: an API 36 guest's /proc/net, fds, ps and pm (trimmed).
net_owners() {
  printf '%s\n' '@net:ps' '  PID   UID USER           NAME' '    1     0 root           init' \
'  612  1000 system         system_server' ' 4321 10086 u0_a86         com.example.app' \
'@net:packages' 'package:com.example.app uid:10086' 'package:android uid:1000' 'package:com.android.settings uid:1000'
}
net_sockets() {
  printf '%s\n' '@net:root' '@net:tcp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 0F02000A:A1B2 2E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18002 2 0000000000000000 20 4 30 10 -1' \
'@net:tcp6' \
'  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode' \
'   0: 00000000000000000000000000000000:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 18003 1 0000000000000000 100 0 0 10 0' \
'   1: 0000000000000000FFFF00000F02000A:B000 0000000000000000FFFF00002E2E3AD8:01BB 01 00000000:00000000 02:000A7B2C 00000000 10086        0 18004 2 0000000000000000 20 4 30 10 -1' \
'@net:udp' \
'  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops' \
'  100: 00000000:14E9 00000000:0000 07 00000000:00000000 00:00000000 00000000  1021        0 18005 2 0000000000000000 0' \
'@net:udp6'
  # `ss -tine`'s part, only when the listing asked for it (the shell command has `echo @net:ss;`).
  if [ "$ss" = 1 ]; then
    printf '%s\n' '@net:ss' \
'ESTAB 0 0 10.0.2.15:41394 216.58.46.46:443 uid:10086 ino:18002 sk:1a cgroup:/ <->' \
'	 cubic rto:204 rtt:3.1/1.5 mss:1448 cwnd:10 bytes_sent:2000 bytes_acked:1901 bytes_received:51200 segs_out:20 segs_in:60'
  fi
  printf '%s\n' '@net:fd' '/proc/612/fd:' 'lrwx------ 1 system system 64 2026-11-28 10:00 300 -> socket:[18003]' '' \
'/proc/4321/fd:' 'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 57 -> socket:[18002]' \
'lrwx------ 1 u0_a86 u0_a86 64 2026-11-28 10:00 58 -> socket:[18004]'
  net_owners
}
net_traffic() {
  printf '%s\n' '@net:bpf' 'BPF map status:' '  mAppUidStatsMap: OK' '  mStatsMapA: OK' 'TrafficController:' '  mAppUidStatsMap:' '    uid rxBytes rxPackets txBytes txPackets' \
'    1000 4096 10 2048 8' '    10086 123456 100 23456 50' '  mStatsMapA:'
  net_owners
}
# One app's memory (`sim_android::mem`): a trimmed `smaps` of an app's process as root (with `noroot`
# beside the script there is no `su`) or through run-as (a second argument), `smaps_rollup`, and `dumpsys meminfo` as the documentation
# prints it (pid 4400, `com.example.app:remote`, is not debuggable: no `--unreachable` scan, no heap dump).
smaps_sample() {
  printf '%s\n' \
'12c00000-12e00000 rw-p 00000000 00:00 0                                  [anon:dalvik-main space (region space)]' \
'Size:               2048 kB' 'Rss:                1900 kB' 'Pss:                1900 kB' 'Shared_Clean:          0 kB' 'Shared_Dirty:          0 kB' \
'Private_Clean:         0 kB' 'Private_Dirty:      1900 kB' 'Swap:                  0 kB' \
'7a00000000-7a00100000 rw-p 00000000 00:00 0                              [anon:scudo:primary]' \
'Size:               1024 kB' 'Rss:                 800 kB' 'Pss:                 800 kB' 'Shared_Dirty:          0 kB' \
'Private_Clean:         0 kB' 'Private_Dirty:       800 kB' 'Swap:                 12 kB' \
'7b00000000-7b00200000 r-xp 00000000 fd:05 1234                           /system/lib64/libc.so' \
'Size:               2048 kB' 'Rss:                 600 kB' 'Pss:                 100 kB' 'Shared_Dirty:          0 kB' \
'Private_Clean:       100 kB' 'Private_Dirty:         0 kB' 'Swap:                  0 kB' \
'7c00000000-7c00004000 r--p 00000000 fd:06 99                             /data/app/~~x/com.example.app-y/base.apk' \
'Size:                 16 kB' 'Rss:                  16 kB' 'Pss:                  16 kB' 'Shared_Dirty:          0 kB' \
'Private_Clean:        16 kB' 'Private_Dirty:         0 kB' 'Swap:                  0 kB'
}
rollup_sample() {
  printf '%s\n' '7a00000000-7c00004000 ---p 00000000 00:00 0                          [rollup]' 'Rss:                3316 kB' 'Pss:                 2816 kB' 'Pss_Anon:            2700 kB' 'Pss_File:             116 kB' 'Pss_Shmem:              0 kB' 'SwapPss:               12 kB'
}
proc_memory() {
  p=${1#f=/proc/}; p=${p%%;*}
  if [ -z "$2" ] && [ -e "$d/noroot" ]; then echo "/system/bin/sh: su: inaccessible or not found" >&2; exit 127; fi
  case "$p" in 4321|4400|612) ;; *) echo "cat: /proc/$p/smaps: No such file or directory" >&2; exit 1;; esac
  smaps_sample; echo @rollup; rollup_sample
}
# One /proc/<pid>/stat line: pid, comm, ppid, utime and stime ticks.
stat() { echo "$1 ($2) S $3 1 1 0 -1 4194560 100 0 0 0 $4 $5 0 0 20 0 1 0 100 0 0"; }
installed() { printf 'package:android\npackage:com.android.systemui\npackage:com.google.android.apps.turbo\npackage:com.google.android.apps.wellbeing\npackage:com.google.android.partnersetup\n'; }
case "$2" in
    "command -v sqlite3") if [ -e "$d/wear.nosqlite.$serial" ]; then exit 1; fi; echo /system/bin/sqlite3;;
    "id -u") if [ -e "$d/wear.root.$serial" ]; then echo 0; else echo 2000; fi;;
    "chmod 755 /data/local/tmp/simee-sqlite3"|"rm -f /data/local/tmp/simee-sqlite3; sync") ;;
    "n=0; while [ \$n -lt 30 ]; do pidof com.google.android.apps.messaging"*) echo @up;;
    # sim_android::malloc_debug: `setprop wrap.<pkg>` as root (`noroot` beside the script: no `su`),
    # the Android 12 fix's property (`zygote-loop`), `pidof` of every process, and the malloc_debug lines
    # of the log (`malloc.logcat`); `getprop wrap.` reads `wrap.stale` and fails with `wrap.unreadable`.
    *"setprop wrap."*)
      if [ -e "$d/noroot" ]; then echo "/system/bin/sh: su: inaccessible or not found" >&2; exit 127; fi
      case "$2" in *'""'*) rm -f "$d/wrap.stale";; esac;;
    "pidof com.example.app") echo 4321;;
    # `/proc/<pid>/maps` as root: `malloc.maps` is what it holds, `maps.unreadable` fails the read.
    *"cat /proc/4321/maps")
      if [ -e "$d/noroot" ] || [ -e "$d/maps.unreadable" ]; then echo "cat: /proc/4321/maps: No such file or directory" >&2; exit 1; fi
      cat "$d/malloc.maps" 2>/dev/null || echo "7a1c000000-7a1c200000 r-xp 00000000 fd:05 1234  /apex/com.android.runtime/lib64/bionic/libc.so";;
    "logcat -d -v threadtime -s malloc_debug:I") cat "$d/malloc.logcat" 2>/dev/null; true;;
    "pidof -s com.example.app") echo "4321";;
    "pidof -s com.example.late")
      probes="${0%/*}/late.probes"
      echo x >> "$probes"
      [ $(wc -l < "$probes") -ge 3 ] && echo "7777" || exit 1;;
    "pidof -s "*) exit 1;;
    "kill -"*" 520"|"kill -"*" 530") echo "/system/bin/sh: kill: ${2##* }: Operation not permitted" >&2; exit 1;;
    "rm -f /data/local/tmp/simee-media-mute") rm -f "$here/media-mute";;
    # sim_android::mem: smaps as root, dumpsys meminfo, `am dumpheap` (to a "device" directory beside
    # the script, `hprof.sample` as its content; `-n`: `nativeheap.sample`) and its removal.
    "f=/proc/"*) proc_memory "$2";;
    # The same read as the app's uid (#1815): `notdebuggable` beside the script makes run-as refuse.
    "run-as "*" sh -c 'f=/proc/"*)
      pkg=${2#run-as }; pkg=${pkg%% *}
      if [ -e "$d/notdebuggable" ]; then echo "run-as: package not debuggable: $pkg" >&2; exit 1; fi
      proc_memory "f=/proc/${2#*f=/proc/}" runas;;
    # What a timed-out scan or native dump left on the guest, stopped (#2972): nothing is left here.
    "pkill -f 'meminfo --unreachable "*|"pkill -f 'dumpheap -n "*) ;;
    # `debuggerd -b <pid>` as root (#2972): `stacks.txt` beside the script is what it prints
    # (`stacks.unreadable`: it fails), else one thread waiting in its looper.
    *"debuggerd -b "*)
      if [ -e "$d/noroot" ] || [ -e "$d/stacks.unreadable" ]; then echo "debuggerd: failed to get process info: Permission denied" >&2; exit 1; fi
      cat "$d/stacks.txt" 2>/dev/null || printf '%s\n' '"main" sysTid=4321' '    #00 pc 00000000000b8658  /apex/com.android.runtime/lib64/bionic/libc.so (__epoll_pwait+8)';;
    # `am dumpheap`'s file, as mem polls it: its size and the nine bytes ending at it, run on the "device"
    # directory by the host's sh with the path moved into it, and `wc -c <` for the size (`stat -c` is GNU's; this script has a `stat` of its own).
    "s=\$(stat -c %s /data/local/tmp/simee-"*)
      f=${2#*stat -c %s }; f=${f%%)*}
      if [ -e "$d/device$f" ]; then eval "$(printf '%s' "$2" | sed "s#/data/local/tmp#$d/device/data/local/tmp#g; s#stat -c %s#wc -c <#")"
      else echo "stat: '$f': No such file or directory" >&2; exit 1; fi;;
    "rm -f /data/local/tmp/simee-"*) rm -f "$d/device${2#rm -f }";;
    "media volume "*)
      if [ ! -e "$here/old-media" ]; then echo "/system/bin/sh: media: inaccessible or not found" >&2; exit 127; fi
      root=0 volume_ctrl "${2#media volume }";;
    # Every other signal succeeds, and is only logged: the fake never signals a host process.
    "kill -"*) ;;
    # The manual path (no root): the certificate left in Download is `ca.offered`.
    "printf '%s' '-----BEGIN CERTIFICATE-----"*"> /sdcard/Download/simee-inspection-ca.crt && echo @simee-ca:ok")
      touch "$d/ca.offered"; echo @simee-ca:ok;;
    "rm -f /sdcard/Download/simee-inspection-ca.crt") rm -f "$d/ca.offered";;
    "ls /system/etc/security/cacerts/"*)
      n=${2#ls /system/etc/security/cacerts/}; n=${n%% *}
      if [ -d "$d/ca.ovl" ]; then [ -e "$d/ca.ovl/$n" ] && echo "$n"; else [ -e "$d/ca.img/$n" ] && echo "$n"; fi; true;;
    # sim_api's `ime` (#2438): one installed, enabled and default method; `settings get secure
    # default_input_method` below says the same.
    "ime 'list' '-s'"|"ime 'list' '-a' '-s'") echo com.example.ime/.Service;;
    "ime 'set' 'com.example.ime/.Service'"|"ime 'enable' 'com.example.ime/.Service'") echo "Input method com.example.ime/.Service: done";;
    "if [ \"\$(id -u)\" = 0 ]; then am broadcast -n "*)
      if [ -e "$d/noroot" ]; then echo "/system/bin/sh: su: inaccessible or not found" >&2; exit 127; fi
      printf 'Broadcasting: Intent { act=com.google.android.c2dm.intent.RECEIVE flg=0x400000 cmp=com.example.app/com.google.firebase.iid.FirebaseInstanceIdReceiver (has extras) }\nBroadcast completed: result=-1\n';;
    # sim_android::net's socket listing, as root (google_apis has su), and its traffic counters.
    *"echo @net:fd;"*)
      case "$2" in *"echo @net:ss;"*) ss=1;; *) ss=0;; esac
      net_sockets;;
    *"mAppUidStatsMap"*) net_traffic;;
    # exec's argv line runs on the host's sh, as the guest's would run it, in a child that outlives
    # this adb (as adbd's shell outlives an adb client that is stopped). With `exec.slow` beside the
    # script, adb takes a second to reach the device first.
    "r='simee_start() "*)
      [ -e "${0%/*}/exec.slow" ] && sleep 1
      PATH="${0%/*}/shims:$PATH" /bin/sh -c "$2" & wait $!; exit $?;;
    # exec's stop runs on the host's sh too: it signals only the group of the process exec started.
    "simee_start() "*) PATH="${0%/*}/shims:$PATH" exec /bin/sh -c "$2";;
    # What a no-Ctrl `clear` reads the field back from (a window dump, then the input method's
    # EditorInfo): `ui.dump` beside the script, else what uiautomator prints when it can't dump.
    "uiautomator dump "*" @simee:ime; "*)
      if [ -e "$here/ui.dump" ]; then cat "$here/ui.dump"; else echo "ERROR: null root node returned by UiTestAutomationBridge."; fi;;
    *) echo "fake adb: unhandled: $2" >&2; exit 2;;
esac
"#;

const ADB_CMD: &str = r#"d="${0%/*}"
here="$d"
serial=""
[ "$1" = "-s" ] && serial="$2" && shift 2
# One /proc/<pid>/stat line: pid, comm, ppid, utime and stime ticks.
stat() { echo "$1 ($2) S $3 1 1 0 -1 4194560 100 0 0 0 $4 $5 0 0 20 0 1 0 100 0 0"; }
case "$1" in
# `exec-out uiautomator dump ...` (sim_android::a11y): the file `uiautomator.xml` beside the script, else one TextView.
# `exec-out screencap -p` (screenshot's stock path): `screencap.png` beside the script.
exec-out)
  case "$2" in
    screencap) cat "$d/screencap.png";;
    # `app_info`'s signing block reads (#2443): run on `base.apk` beside the script.
    "tail -c "*"/data/app/"*) sh -c "$(printf '%s' "$2" | sed "s#'/data/app/[^']*/base.apk'#'$d/base.apk'#g")";;
    "uiautomator dump "*) if [ -e "$d/uiautomator.xml" ]; then cat "$d/uiautomator.xml"; else printf '%s\n' '<?xml version="1.0" encoding="UTF-8" standalone="yes" ?><hierarchy rotation="0"><node index="0" text="Hello" resource-id="" class="android.widget.TextView" package="com.example.app" content-desc="" clickable="false" enabled="true" bounds="[0,0][100,50]" /></hierarchy>' 'UI hierarchy dumped to: /dev/tty'; fi;;
    *) echo "fake adb: unhandled: $*" >&2; exit 2;;
  esac;;
# sim_android::wear's `logcat -T 1`: prints a buffer divider and a primer line at once (as `-T 1`
# prints the last line), then, once the companion's activity has been started (`wear.logcat.go.<serial>`, which
# only a start after this reader began creates: a start before it would have lost the lines), the
# lines in `wear.logcat.<serial>`, then stays open (or ends, with `wear.logcat.exit.<serial>`).
# `logcat -v threadtime ...` (`Adb::logcat_stream`, the API's `logs {stream}`): the device's own
# log, `logcat.<serial>` beside the script (FakeAdb::logcat), printed from its start and then followed
# as lines are added; the process's pid goes to `logcat.pid.<serial>`.
logcat)
  case "$*" in
    *"-v threadtime"*)
      f="$d/logcat.$serial"
      touch "$f"
      echo $$ > "$d/logcat.pid.$serial"
      exec tail -n +1 -f "$f";;
  esac
  touch "$d/wear.logcat.listening.$serial"
  echo "--------- beginning of main"
  cat "$d/wear.primer.$serial" 2>/dev/null || echo "11-28 10:00:00.000     1     1 I primer: the last line"
  i=0
  while [ ! -e "$d/wear.logcat.go.$serial" ] && [ $i -lt 500 ]; do sleep 0.02; i=$((i + 1)); done
  cat "$d/wear.logcat.$serial" 2>/dev/null
  # `wear.logcat.exit.<serial>`: the reader ends here, as one does when the device goes away.
  [ -e "$d/wear.logcat.exit.$serial" ] && exit 0
  exec sleep 30;;
# `pull <device path> <host path>`: from the "device" directory beside the script (see `am dumpheap`).
pull)
  if [ -e "$d/device$2" ]; then
    cp "$d/device$2" "$3"
    # `slowpull`: the file is there and the transfer hangs (adb is killed at its deadline). The
    # sleep doesn't hold the capture's pipes, which would make it wait out its grace too.
    [ -e "$d/slowpull" ] && sleep 10 >/dev/null 2>&1
    echo "$2: 1 file pulled, 0 skipped."
  else echo "adb: error: failed to stat remote object '$2': No such file or directory" >&2; exit 1; fi;;
# sim_android::wear_debug on a debug-booted Play phone: `root` restarts adbd as root (`wear.root`
# beside the script; `wear.noroot` refuses, as a user build does), `push` copies nothing.
root)
  if [ -e "$d/wear.noroot.$serial" ]; then echo "adbd cannot run as root in production builds"; exit 0; fi
  touch "$d/wear.root.$serial"; echo "restarting adbd as root";;
wait-for-device) ;;
push) touch "$d/wear.pushed.$serial"; echo "$2: 1 file pushed, 0 skipped.";;
install)
  case "$*" in
    *broken.apk*) echo "Performing Streamed Install" >&2; echo "adb: failed to install broken.apk: Failure [INSTALL_PARSE_FAILED_NOT_APK: Failed to parse /data/app/vmdl1.tmp/base.apk]" >&2; exit 1;;
    *downgrade.apk*) echo "Performing Streamed Install" >&2; echo "adb: failed to install downgrade.apk: Failure [INSTALL_FAILED_VERSION_DOWNGRADE]" >&2; exit 1;;
  esac
  echo "Performing Streamed Install"
  echo "Success";;
install-multiple)
  echo "Performing Streamed Install"
  echo "Success";;
# `devices -l` answers the `devices` file beside the script (adb's own header first), as the server's
# list does; no file: no device.
devices)
  echo "List of devices attached"
  cat "${0%/*}/devices" 2>/dev/null; true;;
*) echo "fake adb: unhandled: $*" >&2; exit 2;;
esac
"#;

const ADB_FORWARD: &str = r#"d="${0%/*}"
here="$d"
serial=""
[ "$1" = "-s" ] && serial="$2" && shift 2
case "$1" in
# `forward [--no-rebind] tcp:<host> tcp:<device>`, `forward --remove tcp:<host>` and `forward --list`
# (sim_android::dhu) on one table for every serial, `forwards` beside the script, as adb's server
# keeps it: `--no-rebind` refuses a host port already forwarded, and while `forward.busy` holds a
# count above 0 that many more forwards are refused as taken by another program. `forward tcp:0
# tcp:<device>` (net-forward links) allocates the next host port from 41001 (`forward.next`) and
# prints it, as adb does; while `forward.fixed` holds a port, every one picks that port.
forward)
  shift
  f="$d/forwards"
  touch "$f"
  case "$1" in
    --list) cat "$f";;
    --remove)
      grep -q " $2 " "$f" || { echo "adb: error: listener '$2' not found" >&2; exit 1; }
      grep -v " $2 " "$f" > "$f.$$"; mv "$f.$$" "$f";;
    tcp:0)
      if [ -f "$d/forward.fixed" ]; then n=$(cat "$d/forward.fixed"); else
      n=$(( $(cat "$d/forward.next" 2>/dev/null || echo 41001) ))
      echo $(( n + 1 )) > "$d/forward.next"; fi
      echo "$serial tcp:$n $2" >> "$f"; echo "$n";;
    *)
      norebind=""
      [ "$1" = "--no-rebind" ] && norebind=1 && shift
      if [ -n "$norebind" ] && grep -q " $1 " "$f"; then echo "adb: error: cannot rebind existing socket" >&2; exit 1; fi
      # `forward.bound`: `<first> <last>` host port ranges something else (an emulator's console and
      # adb sockets) holds: adb can't bind them.
      if [ -f "$d/forward.bound" ]; then
        h=${1#tcp:}
        while read -r lo hi; do
          if [ "$h" -ge "$lo" ] && [ "$h" -le "$hi" ]; then echo "adb: error: cannot bind listener: Address already in use" >&2; exit 1; fi
        done < "$d/forward.bound"
      fi
      busy="$(cat "$d/forward.busy" 2>/dev/null || echo 0)"
      if [ "$busy" -gt 0 ]; then
        echo $((busy - 1)) > "$d/forward.busy"
        echo "adb: error: cannot bind listener: Address already in use" >&2; exit 1
      fi
      grep -v " $1 " "$f" > "$f.$$"; echo "$serial $1 $2" >> "$f.$$"; mv "$f.$$" "$f";;
  esac;;
# `reverse <remote> <local>`, `reverse --remove <remote>`, `reverse --list` on a table of
# `<serial> <remote> <local>` lines, `reverses` beside the script: a reverse belongs to one device,
# and `--list` shows a device its own as `UsbFfs <remote> <local>`. While `reverse.fail` is beside
# the script a new reverse fails as adb's does when the device closes the stream.
reverse)
  shift
  f="$d/reverses"
  touch "$f"
  case "$1" in
    --list) grep "^$serial " "$f" | while read -r _ a b; do echo "UsbFfs $a $b"; done;;
    --remove)
      grep -q "^$serial $2 " "$f" || { echo "adb: error: listener '$2' not found" >&2; exit 1; }
      grep -v "^$serial $2 " "$f" > "$f.$$"; mv "$f.$$" "$f";;
    *)
      if [ -e "$d/reverse.fail" ]; then echo "adb: error: closed" >&2; exit 1; fi
      grep -v "^$serial $1 " "$f" > "$f.$$"; echo "$serial $1 $2" >> "$f.$$"; mv "$f.$$" "$f";;
  esac;;
esac
exit
"#;

/// Every script the fake adb runs beside `adb` itself, by file name.
const FAKE_ADB_PARTS: &[(&str, &str)] = &[
    ("adb-shell-content", ADB_SHELL_CONTENT),
    ("adb-shell-am", ADB_SHELL_AM),
    ("adb-shell-appops", ADB_SHELL_APPOPS),
    ("adb-shell-cat", ADB_SHELL_CAT),
    ("adb-shell-cmd", ADB_SHELL_CMD),
    ("adb-shell-dumpsys", ADB_SHELL_DUMPSYS),
    ("adb-shell-echo", ADB_SHELL_ECHO),
    ("adb-shell-getprop", ADB_SHELL_GETPROP),
    ("adb-shell-input", ADB_SHELL_INPUT),
    ("adb-shell-messages-off", ADB_SHELL_MESSAGES_OFF),
    ("adb-shell-pm", ADB_SHELL_PM),
    ("adb-shell-ps", ADB_SHELL_PS),
    ("adb-shell-settings", ADB_SHELL_SETTINGS),
    ("adb-shell-sh", ADB_SHELL_SH),
    ("adb-shell-su", ADB_SHELL_SU),
    ("adb-shell-misc", ADB_SHELL_MISC),
    ("adb-cmd", ADB_CMD),
    ("adb-forward", ADB_FORWARD),
];

/// A fake adb for `ui_updates`' Compose trace source (`crate::compose_trace`), which answers from
/// files beside the script: `pidof` from `pid` (no file: not running), the `getprop`s from
/// `debuggable` and `sdk`, `dumpsys package` from `dumpsys`, each `am broadcast` from the file
/// named for its action's last word (`START`, `ENABLE_TRACING`, ...; "result=0", as from a missing
/// receiver, without one), `exec-out ... perfetto` with the file `trace`, `exec-out tail` with
/// `in-process`, and the n-th `stat` with the file `stat-<n>`. Calls are logged to `adb.log`.
pub const FAKE_COMPOSE_ADB: &str = r#"d="$(dirname "$0")"
echo "$*" >> "$d/adb.log"
[ "$1" = "-s" ] && shift 2
answer() { if [ -e "$d/$1" ]; then cat "$d/$1"; else echo "Broadcast completed: result=0"; fi; }
case "$1 $2" in
  "shell pidof -s "*) [ -e "$d/pid" ] && cat "$d/pid" || exit 1;;
  "shell getprop ro.debuggable") cat "$d/debuggable";;
  "shell getprop ro.build.version.sdk") cat "$d/sdk";;
  "shell getprop ro.product.cpu.abi") echo arm64-v8a;;
  "shell dumpsys package "*) cat "$d/dumpsys";;
  "shell am broadcast -a "*) [ -e "$d/slow" ] && sleep "$(cat "$d/slow")"; a=${2#shell am broadcast -a }; a=${2#am broadcast -a }; a=${a%% *}; answer "${a##*.}";;
  "exec-out echo "*perfetto*) [ -e "$d/trace" ] && cat "$d/trace";;
  "exec-out tail -c "*) [ -e "$d/in-process" ] && cat "$d/in-process";;
  "shell stat -c "*) echo x >> "$d/stats"; n=$(wc -l < "$d/stats" | tr -d ' '); [ -e "$d/stat-$n" ] && cat "$d/stat-$n";;
  "shell cat /data/local/tmp/simee-compose-trace-"*) [ -e "$d/perfetto.log" ] && cat "$d/perfetto.log";;
  "shell rm -rf "*|"shell mkdir -p "*) ;;
  "push "*) [ -e "$d/push-fails" ] && { echo "adb: error: failed to copy" >&2; exit 1; }; echo "1 file pushed";;
  *) echo "fake adb: unhandled: $*" >&2; exit 2;;
esac
"#;

/// A fake adb for `method_trace` (`crate::method_trace`) that answers from files beside it: `pidof` from `pid`, `am profile start` with the
/// text of `start-said`, and `exec-out cat` with the file `trace`. Calls go to `adb.log`.
pub const FAKE_METHOD_TRACE_ADB: &str = r#"d="$(dirname "$0")"
echo "$*" >> "$d/adb.log"
[ "$1" = "-s" ] && shift 2
case "$1 $2" in
  "shell pidof -s "*) [ -e "$d/pid" ] && cat "$d/pid" || exit 1;;
  "shell am profile start "*) if [ -e "$d/start-said" ]; then cat "$d/start-said"; fi;;
  "shell am profile stop "*) ;;
  "exec-out cat "*) [ -e "$d/trace" ] && cat "$d/trace" || { echo "cat: No such file or directory" >&2; exit 1; };;
  "shell rm -f "*) ;;
  *) echo "fake adb: unhandled: $*" >&2; exit 2;;
esac
"#;

/// A guest with CtrlProxy's APK to put on and take off ([`FAKE_CTRLPROXY_ADB`]): `install -r` and
/// `pm uninstall` of its package, `pm list packages -3`, `pm clear`, `settings get|put|delete|list` on the two accessibility rows, and
/// the package and accessibility dumps, in the layout the Android 16 images print. State is files beside
/// the script: `installed` (the version name), `services`, `a11y`, and the flags `unbound` (the system
/// never binds the service) and `broken` (`install` refuses). `forward` is accepted and logged.
pub const FAKE_CTRLPROXY_ADB: &str = r#"d="$(dirname "$0")"
echo "$*" >> "$d/adb.log"
[ "$1" = "-s" ] && shift 2
P=dev.jasonpearson.automobile.ctrlproxy
S=$P/$P.CtrlProxy
case "$1" in
  install)
    if [ -e "$d/broken" ]; then echo "Failure [INSTALL_FAILED_OLDER_SDK]"; exit 1; fi
    echo 0.0.1 > "$d/installed"; echo "Performing Streamed Install"; echo "Success"; exit 0;;
  forward) exit 0;;
  shell) ;;
  *) echo "fake adb: unhandled: $*" >&2; exit 2;;
esac
set -- $(echo "$2" | tr -d "'")
case "$1 $2 $3 $4" in
  "settings get secure enabled_accessibility_services") cat "$d/services" 2>/dev/null || echo null;;
  "settings get secure accessibility_enabled") cat "$d/a11y" 2>/dev/null || echo null;;
  "settings list secure ")
    echo "user_setup_complete=1"
    if [ -e "$d/services" ]; then echo "enabled_accessibility_services=$(cat "$d/services")"; fi
    if [ -e "$d/a11y" ]; then echo "accessibility_enabled=$(cat "$d/a11y")"; fi;;
  "settings list system ") echo "font_scale=1.0";;
  "settings list global ") echo "airplane_mode_on=0";;
  "pm list packages -3") if [ -e "$d/installed" ]; then echo "package:$P"; fi;;
  "pm clear $P ") echo Success;;
  "settings put secure enabled_accessibility_services") echo "$5" > "$d/services";;
  "settings put secure accessibility_enabled") echo "$5" > "$d/a11y";;
  "settings delete secure enabled_accessibility_services") rm -f "$d/services"; echo "Deleted 1 rows";;
  "dumpsys package $P ")
    if [ -e "$d/installed" ]; then
      printf 'Packages:\n  Package [%s] (1f3c9a7):\n    userId=10152\n    versionCode=1 minSdk=26 targetSdk=35\n    versionName=%s\n    User 0: ceDataInode=164233 installed=true hidden=false\n\nShared users:\n' "$P" "$(cat "$d/installed")"
    fi;;
  "dumpsys accessibility  ")
    bound="{}"
    if [ -e "$d/installed" ] && [ ! -e "$d/unbound" ] && grep -q "$S" "$d/services" 2>/dev/null; then bound="{Service[label=CtrlProxy, id=$S]}"; fi
    printf 'ACCESSIBILITY MANAGER (dumpsys accessibility)\n\nUser state[attributes:{id=0, currentUser=true}\n         services:{{%s=Service[label=CtrlProxy]}}\n         Bound services:%s\n         Enabled services:{{%s}}\n         Binding services:{}\n' "$S" "$bound" "$(cat "$d/services" 2>/dev/null)";;
  "pm uninstall $P ") if [ -e "$d/installed" ]; then rm -f "$d/installed"; echo Success; else echo "Failure [DELETE_FAILED_INTERNAL_ERROR]"; fi;;
  *) echo "fake adb: unhandled shell: $*" >&2; exit 2;;
esac
"#;

const COMPOSE_START: &str =
    "simee-compose-inspector 1\nstatus ok\nruntime Landroidx/compose/runtime/ComposerImpl;\nenv full\nlambdas by_class\nend\n";
const COMPOSE_STOP: &str = "simee-compose-inspector 1\nstatus ok\nruntime Landroidx/compose/runtime/ComposerImpl;\nenv full\nlambdas by_class\nwindow_ns 2000000000\nevents 7\ncallback_ns 9000\ndropped 0\nlambda_unresolved 0\nnode fn 5 2 12 Lcom/example/MainKt; Counter (ILandroidx/compose/runtime/Composer;I)V Main.kt\nend\n";

/// The script behind [`compose_guest`]: `ps`, the probe, `push`, and an app whose "agent" writes
/// the files beside the script that `start` and `stop` name.
const COMPOSE_GUEST: &str = r#"here="$(dirname "$0")"
echo "$*" >> "$here/adb.log"
[ "$1" = "-s" ] && shift 2
flag() { [ -e "$here/$1" ]; }
case "$1 $2" in
  "push "*) echo "1 file pushed"; exit 0;;
  "shell ps -A -o PID,USER,NAME")
printf '  PID USER NAME\n    1 root init\n 4321 u0_a190 com.example.app\n 4400 u0_a190 com.example.app:remote\n 4500 u0_a191 com.example.application\n  800 system com.android.settings\n'; exit 0;;
  "shell echo abi "*)
echo "abi $(cat "$here/abi" 2>/dev/null || echo arm64-v8a)"
if flag user; then echo "debuggable 0"; else echo "debuggable 1"; fi
if flag closed; then echo "threads 4321 0"; echo "threads 4400 0"; else echo "threads 4321 1"; echo "threads 4400 1"; fi
flag norunas || echo "runas /data/user/0/com.example.app"
echo "data dataDir=/data/user/0/com.example.app"
if flag pushed; then echo "pushed /data/local/tmp/$(cat "$here/pushed")"; else echo "pushed /data/local/tmp/simee-compose-inspector-*.so"; fi
exit 0;;
  "shell "*"attach-agent"*"=start,"*)
if flag nocompose; then
  printf 'simee-compose-inspector 1\nstatus error no Compose runtime found\nend\n' > "$here/start-4321"
else
  cp "$here/start.txt" "$here/start-4321"
fi
flag silent || cp "$here/start-4321" "$here/start-4400"
flag unplaced || echo placed
exit 0;;
  "shell "*"attach-agent"*"=stop,"*)
cp "$here/stop.txt" "$here/stop-4321"
case "$2" in *"for p in 4321 4400;"*) cp "$here/stop.txt" "$here/stop-4400";; esac
echo "Total frames rendered: 120"; echo "Total frames rendered: 3"; exit 0;;
  "shell "*"cat start-"*) for p in 4321 4400; do case "$2" in *" $p"*) echo "== $p"; cat "$here/start-$p" 2>/dev/null;; esac; done; exit 0;;
  "shell "*"cat stop-"*) for p in 4321 4400; do case "$2" in *" $p"*) echo "== $p"; cat "$here/stop-$p" 2>/dev/null;; esac; done; exit 0;;
  "shell rm -f /data/local/tmp/"*) exit 0;;
  "shell "*"rm -f "*) exit 0;;
esac
echo "fake guest: unhandled: $*" >&2
exit 2
"#;

/// Makes the `adb` in `platform_tools` a guest for the Compose inspector: an app
/// `com.example.app` with a second process, whose "agent" answers `start` with [`COMPOSE_START`]
/// and `stop` with a report of one composable, `Counter`, with 5 starts and 2 skips in each
/// process. `flags` change what the guest is: `closed` (no process allows an agent),
/// `norunas` (the app isn't debuggable), `user` (not a userdebug image), `pushed` (the agent is
/// already in /data/local/tmp), `nocompose` (start answers an error), `silent` (the second
/// process never answers), `unplaced` (the copy into the app fails). Calls are logged to
/// `adb.log` beside it, as [`fake_adb`]'s are.
pub fn compose_guest(platform_tools: &std::path::Path, flags: &[&str]) {
    std::fs::create_dir_all(platform_tools).expect("platform-tools");
    write_script(&platform_tools.join("adb"), COMPOSE_GUEST);
    std::fs::write(platform_tools.join("start.txt"), COMPOSE_START).expect("start");
    std::fs::write(platform_tools.join("stop.txt"), COMPOSE_STOP).expect("stop");
    for flag in flags {
        let body =
            if *flag == "pushed" { crate::compose_inspector::agent_name(crate::compose_inspector::Abi::Arm64) } else { String::new() };
        std::fs::write(platform_tools.join(flag), body).expect("flag");
    }
}

/// A fake settings agent's tables: (user, namespace, key) to value.
pub type SettingsRows = std::collections::BTreeMap<(i64, String, String), String>;

/// The settings agent's side of its socket (`settings_agent`, `native/SimeeSettings.java`) on a host
/// port, over one in-memory settings table per (user, namespace): what the host reaches through
/// [`FakeAdb::forward_to`]. It answers as the agent does, refusing a request of another
/// version, and keeps every request line it got. Its `svc` op (#2472) runs the service command or
/// dump as the stock shell line on a fake adb's guest ([`FakeSettingsAgent::shell_through`]), so
/// both paths act on one fake device; its `clock` op and the alarm service's `set-time` (#2661)
/// read and move that guest's clock, and `set_dnd` with no guest sets its own `zen_mode`.
pub struct FakeSettingsAgent {
    pub port: u16,
    pub requests: Arc<Mutex<Vec<serde_json::Value>>>,
    pub rows: Arc<Mutex<SettingsRows>>,
    guest: Arc<Mutex<Option<std::path::PathBuf>>>,
}

impl FakeSettingsAgent {
    pub fn start() -> FakeSettingsAgent {
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let requests: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
        let rows: Arc<Mutex<SettingsRows>> = Arc::default();
        let guest: Arc<Mutex<Option<std::path::PathBuf>>> = Arc::default();
        let (log, table, shell) = (requests.clone(), rows.clone(), guest.clone());
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut conn) = conn else { continue };
                let mut line = String::new();
                if BufReader::new(&conn).read_line(&mut line).is_err() {
                    continue;
                }
                let req: serde_json::Value = serde_json::from_str(line.trim_end()).unwrap_or_default();
                log.lock().expect("requests").push(req.clone());
                let current = req["v"].as_str() == Some(crate::settings_agent::version().as_str());
                let guest = shell.lock().expect("guest").clone();
                let set_dnd = req["service"] == "notification" && req["args"][0] == "set_dnd";
                let reply = if current && req["op"] == "svc" && set_dnd && guest.is_none() {
                    Self::set_dnd(&req, &mut table.lock().expect("rows"))
                } else if current && req["op"] == "svc" {
                    Self::svc(&req, guest.as_deref())
                } else if current && req["op"] == "clock" {
                    Self::clock(guest.as_deref())
                } else if let (true, "get", Some(adb)) = (current, req["op"].as_str().unwrap_or_default(), guest.as_deref()) {
                    Self::guest_get(&req, adb)
                } else {
                    Self::answer(&req, &mut table.lock().expect("rows"))
                };
                let _ = conn.write_all(format!("{reply}\n").as_bytes());
            }
        });
        FakeSettingsAgent { port, requests, rows, guest }
    }

    /// Runs every later `svc` request's command, and every settings `get`, on the guest of the
    /// fake adb at `adb` (the `adb` in a session's platform-tools), as serial `agent`.
    pub fn shell_through(&self, adb: &std::path::Path) {
        *self.guest.lock().expect("guest") = Some(adb.to_owned());
    }

    /// Back to answering settings from the agent's own tables, with no guest for `svc`.
    pub fn shell_off(&self) {
        *self.guest.lock().expect("guest") = None;
    }

    /// `cmd notification set_dnd <mode>` (#2661) on the agent's own tables: the global
    /// `zen_mode` it leaves, as NotificationManagerService writes it; an unknown mode is refused
    /// on a nonzero result, as the service's shell command refuses it.
    fn set_dnd(req: &serde_json::Value, rows: &mut SettingsRows) -> serde_json::Value {
        let mode = req["args"][1].as_str().unwrap_or_default();
        let zen = match mode {
            "off" => "0",
            "priority" | "on" => "1",
            "none" => "2",
            "alarms" => "3",
            _ => return serde_json::json!({"ok": true, "output": format!("Unknown dnd mode {mode}\n"), "code": 1}),
        };
        rows.insert((0, "global".into(), "zen_mode".into()), zen.into());
        serde_json::json!({"ok": true, "output": "", "code": 0})
    }

    /// The `clock` op (#2661): the guest's clock as the fake guest's `date` reads it (the host's
    /// plus the offset `cmd alarm set-time` left), no zone (the fake guest has no `getprop`), and
    /// the offset its `date +%z` prints. With no guest, the host's clock in UTC.
    fn clock(adb: Option<&std::path::Path>) -> serde_json::Value {
        use serde_json::json;
        let Some(adb) = adb else {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
            return json!({"ok": true, "epoch_ms": now, "time_zone": null, "utc_offset_s": 0});
        };
        let date = |arg: &str| {
            let out = std::process::Command::new(adb.with_file_name("shims").join("date")).arg(arg).output().expect("fake date");
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        let epoch_s: i64 = date("+%s").parse().expect("epoch");
        let offset = sim_core::device_system::parse_utc_offset(&date("+%z"));
        json!({"ok": true, "epoch_ms": epoch_s * 1000, "time_zone": null, "utc_offset_s": offset})
    }

    /// A settings `get` as `settings get <ns> '<key>'` on the guest: its line, or null for `null`.
    fn guest_get(req: &serde_json::Value, adb: &std::path::Path) -> serde_json::Value {
        let (ns, key) = (req["ns"].as_str().unwrap_or_default(), req["key"].as_str().unwrap_or_default());
        let line = format!("settings get {ns} {}", sim_core::intent::quote(key));
        let out = std::process::Command::new(adb).args(["-s", "agent", "shell", &line]).output().expect("fake adb");
        let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        serde_json::json!({"ok": true, "value": if text == "null" { None } else { Some(text) }})
    }

    /// The `svc` op (#2472): the service's shell command or dump, as the stock command line it is
    /// (`appops get 'pkg' 'OP'`, `cmd notification allow_dnd 'pkg'`, `pm grant 'pkg' 'perm'`,
    /// `dumpsys notification --noredact`), run on the guest. A shell command's exit status is its
    /// result code; a dump that fails is the agent's error, as the binder lookup's would be.
    /// Anything about `com.example.guarded` is refused with a SecurityException, as a service that
    /// lets stock's caller through but not the agent's.
    fn svc(req: &serde_json::Value, adb: Option<&std::path::Path>) -> serde_json::Value {
        use serde_json::json;
        let (call, service) = (req["call"].as_str().unwrap_or_default(), req["service"].as_str().unwrap_or_default());
        let args: Vec<&str> = req["args"].as_array().map(|a| a.iter().filter_map(|v| v.as_str()).collect()).unwrap_or_default();
        let label = format!("{} {service} {}", if call == "dump" { "dumpsys" } else { "cmd" }, args.first().copied().unwrap_or_default());
        if args.contains(&"com.example.guarded") {
            return json!({"ok": false, "code": "failed", "error": format!("{label}: java.lang.SecurityException: Permission Denial: shell")});
        }
        let Some(adb) = adb else {
            return json!({"ok": false, "code": "failed", "error": format!("{label}: no guest (shell_through)")});
        };
        let quoted = |words: &[&str]| words.iter().map(|w| sim_core::intent::quote(w)).collect::<Vec<_>>().join(" ");
        let line = match (call, service, args.as_slice()) {
            ("shell", "appops", [verb, rest @ ..]) => format!("appops {verb} {}", quoted(rest)),
            ("shell", "notification", [verb, rest @ ..]) => format!("cmd notification {verb} {}", quoted(rest)),
            ("shell", "package", [verb, rest @ ..]) => format!("pm {verb} {}", quoted(rest)),
            ("shell", "alarm", ["set-time", ms]) => format!("cmd alarm set-time {ms}"),
            ("dump", "notification", args) => format!("dumpsys notification {}", args.join(" ")),
            ("dump", "package", args) => format!("dumpsys package {}", quoted(args)),
            _ => return json!({"ok": false, "code": "bad", "error": format!("this agent doesn't serve `{label}`")}),
        };
        // The alarm service's `set-time` (#2661) moves the fake guest's clock, as its `cmd` shim does.
        let out = if service == "alarm" {
            std::process::Command::new(adb.with_file_name("shims").join("cmd")).args(["alarm"]).args(&args).output().expect("fake cmd")
        } else {
            std::process::Command::new(adb).args(["-s", "agent", "shell", &line]).output().expect("fake adb")
        };
        let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
        match (call, out.status.code()) {
            ("dump", Some(0)) => json!({"ok": true, "output": text, "code": null}),
            ("dump", _) => {
                json!({"ok": false, "code": "failed", "error": format!("{label}: java.lang.IllegalStateException: {}", text.trim())})
            }
            (_, code) => json!({"ok": true, "output": text, "code": code}),
        }
    }

    fn answer(req: &serde_json::Value, rows: &mut SettingsRows) -> serde_json::Value {
        use serde_json::json;
        let op = req["op"].as_str().unwrap_or_default();
        if op == "ping" || op == "quit" {
            return json!({"ok": true, "version": crate::settings_agent::version(), "pid": 4242, "api": 36});
        }
        if req["v"].as_str() != Some(crate::settings_agent::version().as_str()) {
            return json!({"ok": false, "code": "version", "error": "another version"});
        }
        let (user, ns) = (req["user"].as_i64().unwrap_or(0), req["ns"].as_str().unwrap_or_default().to_owned());
        let user = if user == -2 { 0 } else { user };
        let row = |key: &serde_json::Value| (user, ns.clone(), key.as_str().unwrap_or_default().to_owned());
        match op {
            "get" => json!({"ok": true, "value": rows.get(&row(&req["key"]))}),
            "put" => {
                rows.insert(row(&req["key"]), req["value"].as_str().unwrap_or_default().to_owned());
                json!({"ok": true})
            }
            "delete" => json!({"ok": true, "deleted": u8::from(rows.remove(&row(&req["key"])).is_some())}),
            "list" => {
                let listed: Vec<String> =
                    rows.iter().filter(|((u, n, _), _)| *u == user && *n == ns).map(|((_, _, k), v)| format!("{k}={v}")).collect();
                json!({"ok": true, "rows": listed})
            }
            "intent" => Self::intent(req),
            "links" => Self::links(req),
            "content" => Self::content(req, rows, user),
            "ime" => Self::ime(req, rows, user),
            // `users`' native path (#2474): the same two users the fake adb's `pm list users` lists.
            "users" => json!({"ok": true, "current": 0, "users": [
                {"id": 0, "name": "Owner", "flags": 0xc13, "running": true},
                {"id": 10, "name": "Work", "flags": 0x1030, "running": false}]}),
            other => json!({"ok": false, "code": "bad", "error": format!("op {other}")}),
        }
    }

    /// `content`'s native path (#2775) over the same tables, for `content://settings/<namespace>`:
    /// a query's `name` and `value` columns (a `where` of `name='k'` picks one row), an insert or
    /// update of `name` and `value`, a delete by the same `where`, and a call that answers null.
    /// `content://guarded/...` refuses every action with a SecurityException, as a provider that
    /// lets root (stock `content` under a root adbd) through but not the agent's shell identity.
    /// Any other authority is a provider that isn't there.
    fn content(req: &serde_json::Value, rows: &mut SettingsRows, user: i64) -> serde_json::Value {
        use serde_json::json;
        let uri = req["uri"].as_str().unwrap_or_default();
        if uri.starts_with("content://guarded/") {
            let action = req["action"].as_str().unwrap_or_default();
            let why = format!("{action}: java.lang.SecurityException: Permission Denial: writing {uri} requires root");
            return json!({"ok": false, "code": "failed", "error": why});
        }
        let Some(ns) = uri.strip_prefix("content://settings/").map(str::to_owned) else {
            return json!({"ok": false, "code": "failed", "error": format!("query: Could not find provider: {uri}")});
        };
        let picked = req["where"].as_str().and_then(|w| w.strip_prefix("name='")).and_then(|w| w.strip_suffix('\'')).map(str::to_owned);
        let keep = |k: &str| picked.as_deref().is_none_or(|p| p == k);
        let value = |name: &str| {
            req["values"].as_array().and_then(|v| v.iter().find(|e| e["key"] == name)).map(|e| match &e["value"] {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            })
        };
        match req["action"].as_str().unwrap_or_default() {
            "query" => {
                let listed: Vec<serde_json::Value> =
                    rows.iter().filter(|((u, n, k), _)| *u == user && *n == ns && keep(k)).map(|((_, _, k), v)| json!([k, v])).collect();
                json!({"ok": true, "columns": ["name", "value"], "rows": listed})
            }
            "insert" => {
                let name = value("name").unwrap_or_default();
                rows.insert((user, ns.clone(), name.clone()), value("value").unwrap_or_default());
                json!({"ok": true, "uri": format!("{uri}/{name}")})
            }
            "update" => {
                let new = value("value").unwrap_or_default();
                let mut count = 0;
                for ((u, n, k), v) in rows.iter_mut() {
                    if *u == user && *n == ns && keep(k) {
                        *v = new.clone();
                        count += 1;
                    }
                }
                json!({"ok": true, "count": count})
            }
            "delete" => {
                let before = rows.len();
                rows.retain(|(u, n, k), _| !(*u == user && *n == ns && keep(k)));
                json!({"ok": true, "count": before - rows.len()})
            }
            _ => json!({"ok": true, "result": null}),
        }
    }

    /// `ime`'s native path (#2770) over the same tables: two installed methods (`LATIN` and
    /// `CUSTOM`), the enabled set in the secure table's `enabled_input_methods` (colon-separated;
    /// only `LATIN` when unset) and the default in `default_input_method`. enable, disable and set
    /// answer as the service's shell command does (an unknown id prints `Unknown input method`
    /// and changes nothing; a set of a disabled one still sets, as `ime set` does), reset puts
    /// back `LATIN` alone, and `com.example.guarded/.Ime` is refused with a SecurityException.
    fn ime(req: &serde_json::Value, rows: &mut SettingsRows, user: i64) -> serde_json::Value {
        use serde_json::json;
        const LATIN: &str = "com.google.android.inputmethod.latin/com.android.inputmethod.latin.LatinIME";
        const CUSTOM: &str = "com.example.ime/.Service";
        let installed = [LATIN, CUSTOM];
        let action = req["action"].as_str().unwrap_or_default();
        let id = req["id"].as_str().unwrap_or_default();
        if id == "com.example.guarded/.Ime" {
            let why = format!("{action}: java.lang.SecurityException: Permission Denial: {id} is managed");
            return json!({"ok": false, "code": "failed", "error": why});
        }
        let enabled_key = (user, "secure".to_owned(), "enabled_input_methods".to_owned());
        let default_key = (user, "secure".to_owned(), "default_input_method".to_owned());
        let enabled_now = |rows: &SettingsRows| -> Vec<String> {
            rows.get(&enabled_key)
                .map_or_else(|| vec![LATIN.to_owned()], |v| v.split(':').filter(|e| !e.is_empty()).map(str::to_owned).collect())
        };
        let before = rows.get(&default_key).cloned();
        let mut output = String::new();
        let mut code = serde_json::Value::Null;
        if matches!(action, "enable" | "disable" | "set" | "reset") {
            code = json!(0);
            let mut enabled = enabled_now(rows);
            if action == "reset" {
                rows.insert(enabled_key.clone(), LATIN.to_owned());
                rows.insert(default_key.clone(), LATIN.to_owned());
            } else if !installed.contains(&id) {
                output = format!("Unknown input method {id}\n");
            } else {
                match action {
                    "enable" if !enabled.iter().any(|e| e == id) => enabled.push(id.to_owned()),
                    "disable" => enabled.retain(|e| e != id),
                    "set" => {
                        rows.insert(default_key.clone(), id.to_owned());
                    }
                    _ => {}
                }
                rows.insert(enabled_key.clone(), enabled.join(":"));
                output = format!("Input method {id}: done\n");
            }
        }
        let mut reply = json!({
            "ok": true, "before": before, "output": output, "code": code,
            "enabled": enabled_now(rows), "current": rows.get(&default_key),
        });
        if action == "list" {
            reply["installed"] = json!(installed);
        }
        reply
    }

    /// An intent as the agent answers it (#2617): echoed as `Intent { act=.. cmp=.. }`; a
    /// broadcast's result 0 (a `com.example.FAIL` action is refused as a protected broadcast); a
    /// start's code 0 (a component whose class ends in `Gone` doesn't exist, -92); a service's
    /// component (none for one ending in `Gone`).
    fn intent(req: &serde_json::Value) -> serde_json::Value {
        use serde_json::json;
        let mut parts = Vec::new();
        if let Some(a) = req["action"].as_str() {
            parts.push(format!("act={a}"));
        }
        if let Some(d) = req["data"].as_str() {
            parts.push(format!("dat={d}"));
        }
        let kind = req["kind"].as_str().unwrap_or_default();
        if kind == "broadcast" {
            parts.push("flg=0x400000".into());
        }
        let cmp = req["component"].as_str();
        if let Some(c) = cmp {
            parts.push(format!("cmp={c}"));
        }
        let intent = format!("Intent {{ {} }}", parts.join(" "));
        let gone = cmp.is_some_and(|c| c.ends_with("Gone"));
        match kind {
            "broadcast" if req["action"] == "com.example.FAIL" => json!({"ok": false, "code": "failed",
                "error": "broadcast: java.lang.SecurityException: Permission Denial: not allowed to send broadcast com.example.FAIL"}),
            "broadcast" => json!({"ok": true, "intent": intent, "sent": intent, "result": 0, "resultFrom": "enqueue"}),
            "start" => {
                let mut r = json!({"ok": true, "intent": intent, "sent": intent, "code": if gone { -92 } else { 0 }, "cmp": cmp.map(|c| format!("{{{c}}}"))});
                if req["wait"] == true {
                    r["wait"] = json!({"timeout": false, "activity": cmp, "total_time": 812, "launch_state": 1});
                }
                r
            }
            _ => {
                let component = cmp.filter(|_| !gone).and_then(|c| c.split_once('/')).map(|(p, c)| json!([p, c]));
                json!({"ok": true, "intent": intent, "sent": intent, "component": component})
            }
        }
    }

    /// `com.example.app`'s app links as the agent reads them (#2617): `example.com` verified,
    /// `none.example` declared but not autoVerify; any other package is unknown.
    fn links(req: &serde_json::Value) -> serde_json::Value {
        use serde_json::json;
        if req["package"] != "com.example.app" {
            return json!({"ok": false, "code": "failed", "error": format!("unknown package {}", req["package"].as_str().unwrap_or_default())});
        }
        let mut r = json!({"ok": true, "id": "01234567-89ab-cdef-0123-456789abcdef", "signatures": ["1A:2B"], "system": false,
            "info": [["example.com", 1]],
            "user": {"user": req["user"].as_i64().unwrap_or(0), "asked": !req["user"].is_null(), "allowed": true,
                "hosts": [["example.com", 2], ["none.example", 0]]}});
        if req["call"] == "status" {
            r["set"] = json!(0);
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::listing::Host as _;

    /// #284: a reader thread starved for longer than the old 5 s limit still delivers; a line
    /// that never comes ends the wait at its limit with what there is.
    #[test]
    fn wait_for_waits_on_the_lines_not_on_a_short_deadline() {
        assert!(WAIT_FOR_LIMIT >= Duration::from_secs(30), "a loaded host can starve the fake for seconds");
        let lines = Arc::new(Mutex::new(vec!["a".to_owned()]));
        let late = lines.clone();
        let writer = std::thread::spawn(move || {
            sleep(Duration::from_millis(300));
            late.lock().expect("lines").push("b".to_owned());
        });
        assert_eq!(wait_for_within(&lines, 2, Duration::from_secs(30)), ["a", "b"], "returned once the second line was there");
        writer.join().expect("writer");
        let started = Instant::now();
        assert_eq!(wait_for_within(&lines, 3, Duration::from_millis(100)), ["a", "b"], "gives up with what it has");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    /// A shell that execs another before running the script (macOS's `/bin/sh` is such a shim:
    /// it execs the shell `/private/var/select/sh` names) has the qemu's command line before that
    /// exec too; a lookup in the exec's window reads none, and the device reads as not running
    /// (#1578). So the stand-in is ready only once the final shell runs its script: this shim
    /// waits to exec until the stand-in has been asked for, and the command line read after
    /// `stand_in_under` returns is the final shell's, not the shim's.
    #[test]
    fn a_stock_stand_in_is_ready_only_once_its_final_shell_runs_the_script() {
        let dir = std::env::temp_dir().join(format!("sa-standin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let (waiting, go, shim) = (dir.join("waiting"), dir.join("go"), dir.join("sh-shim"));
        write_script(
            &shim,
            &format!("touch '{}'\nwhile [ ! -e '{}' ]; do :; done\nexec /bin/sh \"$@\"\n", waiting.display(), go.display()),
        );
        // Lets the shim exec a while after it starts waiting. The pause only holds the window open
        // long enough that a stand-in returning on the shim's command line is caught; one that
        // waits for its script passes whatever the timing.
        let opener = std::thread::spawn(move || {
            while !waiting.exists() {
                std::thread::yield_now();
            }
            sleep(Duration::from_millis(200));
            std::fs::write(go, "").expect("go");
        });
        let pid = stand_in_under(&shim, "standin");
        let args = crate::host::Native.args(i32::try_from(pid).expect("pid")).expect("its command line");
        opener.join().expect("opener");
        assert!(!args.contains("sh-shim"), "returned while the shim still ran, before its exec: {args}");
        assert!(emu_avd::qemu_args_run_avd(&args, "standin"), "{args}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
