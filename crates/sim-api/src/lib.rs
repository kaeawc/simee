//! The simee socket API: a Unix socket, or a named pipe on Windows (`transport.rs`).
//!
//! One request per line, one response per line, JSON:
//!
//! ```text
//! → {"id": 1, "method": "tap", "params": {"device": "booted", "x": 600, "y": 1300}}
//! ← {"id": 1, "ok": true, "result": null}
//! ← {"id": 2, "ok": false, "error": "no device matches `nope`"}
//! ```
//!
//! A request with `"binary": true` takes a result's bytes (`screenshot`'s PNG) raw instead of as
//! base64: the response line says `"binary": <len>` and exactly that many bytes follow it
//! ([`Client::call_binary`], docs/api.md).
//!
//! `{"method": "help"}` lists every method with its parameters. Each connection gets its own
//! thread (one a closed connection left waiting, when there is one) and its own service
//! connection. Device methods need the iOS backend, which exists on
//! macOS hosts; elsewhere they fail with a clear reason.

mod a11y;
mod android;
mod android_car;
mod android_clipboard;
mod android_controls;
mod android_crash;
mod android_fault;
mod android_files;
mod android_locale;
mod android_logs;
mod android_media;
mod android_mem;
mod android_method_trace;
mod android_net;
mod android_notify;
mod android_settings;
mod android_state;
mod android_ui_updates;
mod android_vm_profile;
mod app_bundle;
mod camera;
// Only the iOS backend injects it; the injection is tested on every host.
#[cfg_attr(not(unix), allow(dead_code))]
mod camera_device;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod carplay_shim;
pub mod catalog;
mod certs;
mod contrast;
mod db;
#[cfg(target_os = "macos")]
mod duo;
mod environment;
pub use environment::Store as EnvironmentStore;
pub use finish::Store as FinishStore;
mod farm;
mod finish;
mod forward;
pub mod frames;
mod inspect;
#[cfg(target_os = "macos")]
mod ios;
#[cfg(not(target_os = "macos"))]
#[path = "ios_unavailable.rs"]
mod ios;
// Which iOS methods connect to the simulator service: test lists every host checks (#1612).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod ios_logs;
// Reads the main thread through macOS's libproc; its watcher and its tests build on every host.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod ios_hang;
#[cfg(test)]
mod ios_service;
mod launchd_env;
mod links;
mod mem_artifacts;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod memtools;
mod methods;
mod observe;
mod outputs;
mod params;
// The ledgers are written and read by the iOS backend only: elsewhere only the check remains.
mod app_series;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod park;
mod perf;
pub mod prefs;
mod procgroup;
mod progress;
mod record;
mod route;
pub mod scene;
mod scene_play;
mod scene_view;
mod schema;
pub mod settle;
mod shrink;
pub mod shutdown;
mod sizer;
mod startup;
mod storage;
mod stream;
mod thumbnail;
mod tooling;
mod transcode;
mod transport;
// Only the iOS backend measures; the files and the runner are tested on every host.
mod ios_memory;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod ui_symbols;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod ui_trace;
mod usage;
pub mod video;
// Only the iOS backend measures; the files and the runner are tested on every host.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod xctrace;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use transport::{Listener, Stream};

pub use camera::{source_device, stop_feeds};
pub use camera_device::source_kind;
pub use forward::{DESKTOP_APP, HANDSHAKE_TIMEOUT, IN_CALLER, forwards, identity, set_app};
pub use ios::{flush_input, track_input};
#[cfg(target_os = "macos")]
pub use ios::{shutdown_device, upright_turn};
pub use params::{app_param, use_device_set};
pub use park::sweep_parked;
pub use perf::{StoreSink, use_perf_dir};
pub use record::{
    Codec, FfmpegPipe, LogFormat, LogSource, LogSources, RecordingDecoder, VideoStream, as_source, host_codec, note_input, open_recording,
    set_log_sources,
};
pub use sim_camera::device::DeviceKind;

/// A parameter any call may carry (`true`) to never unpark a device (#653): a read the host
/// answers still answers, with `parked: true`, and a method that needs a parked device running
/// is refused, saying it is parked. Taken off before the method sees its parameters. The MCP
/// server's resource reads and subscriptions send it: they run without the agent asking.
pub const PASSIVE: &str = "_passive";

/// simee's state directory: the folder [`use_state_dir`] gave this process, else
/// `$SIMEE_STATE_DIR`, else `~/Library/Application Support/simee` on macOS,
/// `%LOCALAPPDATA%\simee` on Windows and `$XDG_STATE_HOME/simee` (or `~/.local/state/simee`)
/// elsewhere. Parked devices' ledgers live
/// here (`parked/`), saved finishes and environments, and the MCP server's token, certificate and
/// audit log.
pub fn state_dir() -> Option<PathBuf> {
    sim_core::state_dir::state_dir()
}

/// The user's state directory, as `$SIMEE_STATE_DIR` and the home directory say, whatever this
/// process was given instead ([`state_dir`] is the one to use).
pub fn user_state_dir() -> Option<PathBuf> {
    sim_core::state_dir::user_state_dir()
}

/// Makes `dir` this process's state directory, ahead of `$SIMEE_STATE_DIR` and the home
/// directory, for a run that must not read or write the user's state (a headless desktop run,
/// the desktop's tests; #1565, #1566). Every method resolves it through [`state_dir`]. The first
/// call wins; a later one naming another directory is an error naming the one in use.
pub fn use_state_dir(dir: PathBuf) -> Result<(), PathBuf> {
    sim_core::state_dir::use_state_dir(dir)
}

/// What every private state directory's name starts with: `simee-state-<tag>-<pid>-<random>`.
const PRIVATE_PREFIX: &str = "simee-state-";

/// A state directory of one process's own ([`private_state_dir`]): removed when dropped.
#[derive(Debug)]
pub struct PrivateStateDir(PathBuf);

impl PrivateStateDir {
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for PrivateStateDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A new, empty folder only this user can open (0700), under the host's temp directory and named
/// for `tag`, the process and random bytes: a state directory nothing else has written. It goes
/// when the guard drops; one a process left behind (it ended without dropping it: an `_exit`, a
/// crash, a static) goes when a later call finds its process gone.
pub fn private_state_dir(tag: &str) -> std::io::Result<PrivateStateDir> {
    let temp = std::env::temp_dir();
    reap_private_state_dirs(&temp, emu_avd::pid_alive);
    let dir = temp.join(format!("{PRIVATE_PREFIX}{tag}-{}-{}", std::process::id(), sim_core::entropy::hex(6)?));
    // `create`, not `create_all`: a folder already there (planted or not) is an error.
    #[cfg(not(windows))]
    {
        use sim_core::hostfs::DirBuilderExt as _;
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    }
    // Windows: 0700 as an access list of its own, since the temp directory may be shared.
    #[cfg(windows)]
    sim_winpipe::create_dir_with_sddl(&dir, sim_core::hostfs::PRIVATE_DIR_SDDL)?;
    Ok(PrivateStateDir(dir))
}

/// The process a private state directory's name says made it.
fn private_owner(name: &str) -> Option<i32> {
    let rest = name.strip_prefix(PRIVATE_PREFIX)?;
    let mut parts = rest.rsplitn(3, '-');
    let (random, pid, tag) = (parts.next()?, parts.next()?, parts.next()?);
    if tag.is_empty() || random.is_empty() || !random.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    pid.parse().ok()
}

/// Removes the private state directories in `temp` whose process `alive` says is gone (never
/// this process's). Another user's can't be removed (0700 in a sticky temp directory) and stay.
fn reap_private_state_dirs(temp: &Path, alive: impl Fn(i32) -> bool) {
    let Ok(entries) = std::fs::read_dir(temp) else { return };
    let me = i32::try_from(std::process::id()).unwrap_or(-1);
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(private_owner) else { continue };
        if pid != me && !alive(pid) && entry.file_type().is_ok_and(|t| t.is_dir()) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Gives this test process a private state directory and, in it, a private performance store,
/// once, and returns the state directory: a test that drives methods writing either (tooling
/// plans, perf records, finishes) then never touches the user's, and runs on a host with no
/// `HOME` (#1580). A static is never dropped: the next process that makes a private directory
/// removes this one once this process is gone.
#[cfg(test)]
pub(crate) fn isolate_for_tests() -> PathBuf {
    static ISOLATED: std::sync::OnceLock<PrivateStateDir> = std::sync::OnceLock::new();
    let dir = ISOLATED.get_or_init(|| {
        let dir = private_state_dir("sim-api-tests").expect("a private state dir for the tests");
        use_state_dir(dir.path().to_owned()).expect("the tests' state dir is the first");
        perf::use_perf_dir(dir.path().join("perf")).expect("the tests' perf store is the first");
        dir
    });
    dir.path().to_owned()
}

/// The iOS device set a call naming none uses now: the process's ([`use_device_set`]), else
/// `$SIMEE_IOS_DEVICE_SET`, else `None` (the default set).
pub fn default_device_set() -> Result<Option<String>, String> {
    params::device_set(&serde_json::Value::Null)
}
pub use inspect::reveals_secrets;
pub use methods::{METHODS, Session, call as call_method, deprecation, platforms};
pub use outputs::output_schema;
pub use progress::{CallHooks, Progress, call_canceled, call_progress, call_step, with_call_hooks};
pub use schema::input_schema;
pub use shrink::{AGENT_MAX_SIDE, shrink_png_base64};
pub use sim_core::frame::encode_png;
pub use storage::executes as reclaim_executes;
pub use tooling::cleanup::{device_names as cleanup_devices, executes as cleanup_executes};
pub use tooling::{download_decision, pin_loosens, policy_loosens, update_hint};

/// What a `tooling_setup` call with `args` does, for the person confirming it: the Xcode, runtimes
/// and `xcode-select` asked for, and from the plan saved under its token the step count and every
/// license it accepts (#1357).
pub fn setup_consent(args: &serde_json::Value) -> String {
    tooling::setup::consent(state_dir().as_deref(), args)
}

/// The default socket path: `$SIMEE_SOCKET`, else `$TMPDIR/simee.sock`. On Windows the API is a
/// named pipe: `$SIMEE_SOCKET` is `\\.\pipe\<name>` or a bare `<name>`, and the default is
/// `\\.\pipe\simee-<sid>`, named for the account's SID ([`sim_core::pipe`]).
pub fn default_socket() -> PathBuf {
    if let Some(p) = std::env::var_os("SIMEE_SOCKET") {
        return PathBuf::from(p);
    }
    #[cfg(windows)]
    return PathBuf::from(sim_core::pipe::default_endpoint(
        sim_winpipe::current_user_sid().ok().as_deref(),
        std::env::var("USERNAME").ok().as_deref(),
    ));
    #[cfg(not(windows))]
    std::env::temp_dir().join("simee.sock")
}

/// Where the desktop window serves the API: `$TMPDIR/simee-desktop.sock`, or on a host where that
/// is too long for a Unix socket (#1206) `/tmp/simee-desktop-<hash of $TMPDIR>.sock`, so every
/// process with the same `$TMPDIR` still agrees on it.
pub fn desktop_socket() -> PathBuf {
    fit_socket(&std::env::temp_dir(), "simee-desktop", Path::new("/tmp"))
}

/// `dir/<name>.sock`, or when that is over the socket path limit `short_dir/<name>-<hash>.sock`,
/// the hash (FNV-1a, stable across releases) of `dir` so different directories keep different
/// sockets. Windows pipes have no such limit.
fn fit_socket(dir: &Path, name: &str, short_dir: &Path) -> PathBuf {
    let path = dir.join(format!("{name}.sock"));
    #[cfg(unix)]
    if transport::check_socket_path(&path).is_err() {
        let hash = dir
            .as_os_str()
            .as_encoded_bytes()
            .iter()
            .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3));
        return short_dir.join(format!("{name}-{hash:08x}.sock"));
    }
    let _ = short_dir;
    path
}

/// Whether process `pid` is running: how the CLI's auto-start (`SIMEE_AUTOSTART`) tells a
/// recorded `simee serve` from a stale record.
pub fn process_alive(pid: u32) -> bool {
    i32::try_from(pid).is_ok_and(emu_avd::pid_alive)
}

/// What [`no_server_error`] starts with.
pub const NO_SERVER: &str = "no simee server at";

/// Where a socket path came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    Env,
    Default,
    Flag,
}

fn socket_origin(path: &Path, env: Option<&std::ffi::OsStr>, default: &Path) -> Origin {
    match (env, path) {
        (Some(set), p) if set == p.as_os_str() => Origin::Env,
        (_, p) if p == default => Origin::Default,
        _ => Origin::Flag,
    }
}

/// The text for a failed connection to `path`: [`no_server_error`] when nothing serves it, else
/// `path: error`.
pub fn connect_error(path: &Path, error: &std::io::Error) -> String {
    no_server_error(path, error).unwrap_or_else(|| format!("{}: {error}", path.display()))
}

/// For `NotFound` (nothing there) and `ConnectionRefused` (a stale socket file): which path was
/// tried, where it came from, and the command that starts a server on that very path. `None` for
/// any other error.
pub fn no_server_error(path: &Path, error: &std::io::Error) -> Option<String> {
    let origin = socket_origin(path, std::env::var_os("SIMEE_SOCKET").as_deref(), &default_socket());
    no_server_message(path, error, origin)
}

fn no_server_message(path: &Path, error: &std::io::Error, origin: Origin) -> Option<String> {
    use std::io::ErrorKind::{ConnectionRefused, NotFound};
    let why = match error.kind() {
        NotFound if cfg!(windows) => "no pipe of that name exists",
        NotFound => "the socket file does not exist",
        ConnectionRefused => "a socket file is there but nothing listens on it (a server that died leaves one)",
        _ => return None,
    };
    let shown = path.display();
    let (from, start) = match origin {
        Origin::Env => ("from SIMEE_SOCKET", format!("SIMEE_SOCKET={shown} simee serve")),
        Origin::Default => ("the default socket", "simee serve".to_owned()),
        Origin::Flag => ("given on the command line", format!("simee serve --socket {shown}")),
    };
    Some(format!("{NO_SERVER} {shown} ({from}): {why}. Start one with `{start}`"))
}

#[derive(Deserialize)]
struct Request {
    #[serde(default)]
    id: Value,
    method: String,
    #[serde(default)]
    params: Value,
    /// The client takes a result's bytes raw, after the response line (docs/api.md, "Binary
    /// replies"); otherwise they are base64 in the line. Only `true` asks: any other value is
    /// ignored, as the key was before binary replies existed.
    #[serde(default)]
    binary: Value,
}

/// A response line, serialized straight from the method's result (no copy into a new `Value`).
/// Fields in the order `json!` wrote them (sorted), so the bytes on the wire are unchanged.
#[derive(Serialize)]
struct Response<'a> {
    /// How many raw bytes follow the line (a binary reply); absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    binary: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
    id: &'a Value,
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<&'a Value>,
    /// A deprecation notice for the method that answered (docs/api.md, "Deprecated methods").
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<&'static str>,
}

/// Appends one method's response line (with its newline) to `out`, saying that `binary` raw bytes
/// follow it when there are some.
fn respond(id: &Value, outcome: &Result<Value, String>, binary: Option<usize>, out: &mut Vec<u8>) {
    respond_warning(id, outcome, binary, None, out);
}

/// [`respond`], with the deprecation notice of the method that answered.
fn respond_warning(id: &Value, outcome: &Result<Value, String>, binary: Option<usize>, warning: Option<&'static str>, out: &mut Vec<u8>) {
    let response = match outcome {
        Ok(result) => Response { binary, error: None, id, ok: true, result: Some(result), warning },
        Err(error) => Response { binary: None, error: Some(error), id, ok: false, result: None, warning },
    };
    // Serializing a `Value` and plain fields into memory cannot fail.
    serde_json::to_writer(&mut *out, &response).ok();
    out.push(b'\n');
}

/// Answers one request line with `call`, appending the response line to `out`; returns the raw
/// bytes to send after it, when the request asked for them (and `binary` allows it) and the
/// result has some.
fn reply(line: &str, binary: bool, out: &mut Vec<u8>, call: impl FnOnce(&str, &Value) -> Result<Value, String>) -> Option<Vec<u8>> {
    let req = match serde_json::from_str::<Request>(line) {
        Ok(req) => req,
        Err(e) => {
            respond(&Value::Null, &Err(format!("bad request: {e}")), None, out);
            return None;
        }
    };
    let (outcome, bytes) = match req.binary == Value::Bool(true) && binary {
        true => params::taking_bytes(|| call(&req.method, &req.params)),
        false => (call(&req.method, &req.params), None),
    };
    let bytes = bytes.filter(|_| outcome.is_ok());
    respond_warning(&req.id, &outcome, bytes.as_ref().map(Vec::len), methods::deprecation(&req.method), out);
    bytes
}

/// Handles one request line, appending its whole reply to `out`: the response line (newline
/// included) and, for a binary reply, its raw bytes.
pub fn handle_line_into(session: &mut methods::Session, line: &str, out: &mut Vec<u8>) {
    if let Some(bytes) = reply(line, true, out, |m, p| methods::call(session, m, p)) {
        out.extend_from_slice(&bytes);
    }
}

/// Handles one request line; always returns one response line (bytes as base64, whatever the
/// request asks).
pub fn handle_line(session: &mut methods::Session, line: &str) -> String {
    let mut out = Vec::new();
    reply(line, false, &mut out, |m, p| methods::call(session, m, p));
    out.pop();
    String::from_utf8(out).unwrap_or_default()
}

/// Calls `method` in this process taking a result's bytes raw: the result, with its bytes field
/// (`screenshot`'s `png`) holding `{"binary": <len>}`, and those bytes; `None` when it has none.
pub fn call_method_binary(session: &mut methods::Session, method: &str, params: &Value) -> Result<(Value, Option<Vec<u8>>), String> {
    let (outcome, bytes) = params::taking_bytes(|| methods::call(session, method, params));
    outcome.map(|result| (result, bytes))
}

/// Requests are read through a buffer this large, and responses read back through one too.
const IO_BUFFER: usize = 64 * 1024;

fn serve_connection(stream: Stream, make: &(dyn Fn() -> methods::Session + Send + Sync)) {
    let mut session = make();
    serve_stream(stream, |m, p| methods::call(&mut session, m, p));
}

/// Answers the requests on `stream` with `call`, one at a time, until it closes.
fn serve_stream(stream: Stream, mut call: impl FnMut(&str, &Value) -> Result<Value, String>) {
    let Ok(reader) = stream.try_clone() else { return };
    let mut writer = stream;
    let mut out = Vec::new();
    for line in BufReader::with_capacity(IO_BUFFER, reader).lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        out.clear();
        // Counted while it runs and its reply goes out, so a shutdown waits for both.
        let Some(_running) = shutdown::enter() else {
            reply(&line, false, &mut out, |_, _| Err(shutdown::SHUTTING_DOWN.to_owned()));
            let _ = writer.write_all(&out);
            break;
        };
        let bytes = reply(&line, true, &mut out, |m, p| shutdown::outcome(call(m, p)));
        // The bytes go out from the result's own buffer, not copied after the line.
        if writer.write_all(&out).and_then(|()| bytes.map_or(Ok(()), |b| writer.write_all(&b))).is_err() {
            break;
        }
        // Don't hold a multi-megabyte screenshot's buffer between requests.
        if out.capacity() > IO_BUFFER {
            out = Vec::new();
        }
    }
}

/// Makes each connection's session.
type MakeSession = Arc<dyn Fn() -> methods::Session + Send + Sync>;

/// Connection threads whose connection closed, waiting a while for the next one: handing a new
/// connection to one costs less than starting a thread for it. Each connection still gets a
/// session of its own, made for it, and a thread of its own while it is open.
struct Threads {
    make: MakeSession,
    /// Idle threads, newest last, by id.
    idle: Mutex<Vec<(u64, Sender<Stream>)>>,
    next_id: AtomicU64,
    /// At most this many threads wait for connections; more than that end with theirs.
    max_idle: usize,
    /// How long an idle thread waits for a connection before it ends.
    idle_for: Duration,
}

impl Threads {
    fn new(make: MakeSession) -> Arc<Threads> {
        Threads::with_limits(make, 8, Duration::from_secs(30))
    }

    fn with_limits(make: MakeSession, max_idle: usize, idle_for: Duration) -> Arc<Threads> {
        Arc::new(Threads { make, idle: Mutex::default(), next_id: AtomicU64::new(0), max_idle, idle_for })
    }

    fn idle(&self) -> std::sync::MutexGuard<'_, Vec<(u64, Sender<Stream>)>> {
        self.idle.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Serves `stream` on an idle thread, or on a new one when none waits.
    fn serve(self: &Arc<Threads>, stream: Stream) -> std::io::Result<()> {
        let mut stream = stream;
        {
            // Sent under the lock, so a thread that finds itself no longer listed knows a
            // connection is in its channel ([`Threads::run`]).
            let mut idle = self.idle();
            while let Some((_, thread)) = idle.pop() {
                match thread.send(stream) {
                    Ok(()) => return Ok(()),
                    Err(std::sync::mpsc::SendError(back)) => stream = back,
                }
            }
        }
        let threads = self.clone();
        std::thread::Builder::new().name("simee-api".into()).spawn(move || threads.run(stream)).map(drop)
    }

    /// A connection thread: serves `stream`, then the connections handed to it while it waits.
    fn run(&self, stream: Stream) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = channel();
        let mut stream = stream;
        loop {
            serve_connection(stream, &*self.make);
            {
                let mut idle = self.idle();
                if idle.len() >= self.max_idle {
                    return;
                }
                idle.push((id, tx.clone()));
            }
            stream = match rx.recv_timeout(self.idle_for) {
                Ok(next) => next,
                Err(_) => {
                    let mut idle = self.idle();
                    match idle.iter().position(|(other, _)| *other == id) {
                        Some(i) => {
                            idle.remove(i);
                            return;
                        }
                        // Taken off the list as the wait ended: its connection is in the channel.
                        None => match rx.try_recv() {
                            Ok(next) => next,
                            Err(_) => return,
                        },
                    }
                }
            };
        }
    }
}

/// The startup scan of a long-lived front end (`simee serve`, the desktop): recordings waiting for
/// the transcode (`segments`, or `transcoding` from a crash; never `transcode_off`) get a worker
/// thread when no process holds the host's `recordings/transcode.lock`. Doesn't wait.
pub fn record_startup_scan() {
    record::startup_scan();
}

/// Gives a line this process saw (`track`: `events`) to whoever records `device`: this process's
/// recorders, or the owner's in another process (`record_feed`, through a bounded queue that never
/// makes the caller wait; a full one drops its oldest line and the recording says `gap:<track>`).
/// `line` is the line's object without `t`; `mono_ns` is when it happened on the host's monotonic
/// clock (`sim_hostclock::mono_ns`), which each recording maps to its own time. Whether anyone
/// records the device.
pub fn feed_recording(device: &str, track: &str, mono_ns: u64, line: Value) -> bool {
    record::feed_line(device, track, mono_ns, line)
}

/// `simee transcode-worker` (hidden): drains the host's transcode queue in this process.
pub fn run_transcode_worker() -> Result<i32, String> {
    record::run_transcode_worker()
}

/// Starts `exe transcode-worker` detached, at background priority, when recordings wait and no
/// worker holds the lock: what the foreground `simee record start` does after it stops its take.
/// Whether a worker was started.
pub fn spawn_transcode_worker(exe: &std::path::Path) -> std::io::Result<bool> {
    record::spawn_transcode_worker(exe)
}

/// Stops every running stream, each sending its WHIP DELETE, every recording, finishing its
/// files, and every iOS device's kept log stream (`logs {stream: true}`), and in a shutdown waits
/// for the transcode worker to requeue its job: call it before the process exits.
pub fn stop_streams() {
    stream::stop_all();
    record::stop_all();
    ios::stop_log_streams();
    // A shutdown's: the transcode worker kills its ffmpeg and requeues the job before the exit.
    if shutdown::shutting_down() {
        transcode::wait_for_shutdown();
    }
}

/// How long a shutdown gives the calls in flight to finish, or to stop at a safe point, before it
/// stops the streams and exits anyway. On every host (callers outside this crate size their own
/// drain by it), though only unix has the signals that start one.
pub const DRAIN: Duration = Duration::from_secs(10);

/// Listens on `path` (replacing a stale socket) and serves connections until SIGINT or SIGTERM
/// (#388). Then it shuts down in order: calls in flight get up to 10 s (each stops at its next
/// safe point, answering `canceled: server shutting down`), and every call from then on, on a
/// connection already open or one made during the shutdown, is answered so without running. It
/// stops every stream with its WHIP DELETE, removes its socket (listening on it until then, so no
/// other server takes the path meanwhile), and returns the exit code: 130 for SIGINT, 143 for
/// SIGTERM. A second signal exits at once ([`shutdown::watch`]).
///
/// Once a signal arrives, [`call_canceled`] is true for every call in this process, as a watched
/// caller's cancel is for its own call.
#[cfg(unix)]
pub fn serve(path: &Path) -> std::io::Result<i32> {
    // Only `simee serve` looks for tool updates: a test's server or an embedded one never does (#860).
    tooling::check::start_daily();
    perf::start_sampler();
    record::startup_scan();
    serve_until_signal(path, Arc::new(methods::Session::default), DRAIN, || ())
}

/// Listens on the named pipe `path` names (`transport.rs`) and serves connections until the
/// process is stopped. Windows has no signals, and its console events aren't watched yet (#245),
/// so there is no orderly shutdown here: a Ctrl-C ends the process, the pipe goes with it, and a
/// call in flight is cut off.
#[cfg(not(unix))]
pub fn serve(path: &Path) -> std::io::Result<i32> {
    tooling::check::start_daily();
    perf::start_sampler();
    let listener = bind(path)?;
    let threads = Threads::new(Arc::new(methods::Session::default));
    let mut said = false;
    loop {
        match listener.accept() {
            Ok((stream, _)) => threads.serve(stream)?,
            // Out of handles, say: keep serving, without spinning, and say so once.
            Err(e) => {
                if !std::mem::replace(&mut said, true) {
                    eprintln!("simee: accepting a connection failed ({e}); still serving");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

/// Rebuilds the bridges of saved pairs whose devices run, on a thread of its own: it asks adb, which
/// the server's first connection shouldn't wait for.
#[cfg(unix)]
fn reconcile_pairs(make: &MakeSession) {
    let make = Arc::clone(make);
    std::thread::spawn(move || links::reconcile(&mut make()));
}

/// [`serve`]'s loop and shutdown, with each connection's session made by `make` and `drain` for
/// how long the calls in flight get; `ready` is called once the socket is bound and the signals
/// are watched.
#[cfg(unix)]
fn serve_until_signal(path: &Path, make: MakeSession, drain: Duration, ready: impl FnOnce()) -> std::io::Result<i32> {
    let listener = bind(path)?;
    // Held until the shutdown has removed the file: a socket still bound keeps its inode.
    shutdown::remove_on_exit(path);
    listener.set_nonblocking(true)?;
    // The shutdown runs on a thread of its own while this one goes on accepting, and says it is
    // done on a socket of the server's own: nothing depends on the socket file still being there.
    let (done, says_done) = Stream::pair()?;
    shutdown::watch(move |_| {
        shut_down(drain);
        let _ = (&says_done).write_all(&[1]);
    })?;
    // The saved Wear OS pairs whose devices still run after a restart get their bridges back.
    reconcile_pairs(&make);
    let threads = Threads::new(make);
    ready();
    let served = accept_until_done(&listener, &done, &threads);
    if served.is_err() {
        shut_down(drain);
    }
    drop(listener);
    served.map(|()| shutdown::signal().map_or(0, shutdown::exit_code))
}

/// [`serve`]'s shutdown: the calls in flight get `drain`, then the streams (WHIP streams,
/// recordings and iOS log streams) stop and the sockets are removed.
#[cfg(unix)]
fn shut_down(drain: Duration) {
    if !shutdown::drain(drain) {
        shutdown::say!("simee: calls still running after {} s: stopping anyway", drain.as_secs());
    }
    stop_streams();
    shutdown::remove_sockets();
}

/// Serves the connections `listener` (non-blocking) accepts until `done` is readable.
#[cfg(unix)]
fn accept_until_done(listener: &Listener, done: &Stream, threads: &Arc<Threads>) -> std::io::Result<()> {
    use rustix::event::{PollFd, PollFlags, poll};
    loop {
        let mut fds = [PollFd::new(listener, PollFlags::IN), PollFd::new(done, PollFlags::IN)];
        match poll(&mut fds, None) {
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(e) => return Err(e.into()),
        }
        if !fds[1].revents().is_empty() {
            return Ok(());
        }
        match listener.accept() {
            // An accepted socket inherits the listener's O_NONBLOCK on macOS.
            Ok((stream, _)) => {
                if stream.set_nonblocking(false).is_ok() {
                    threads.serve(stream)?;
                }
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted) => {}
            // Out of descriptors, say: keep serving, as a blocking accept did, without spinning.
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

/// Serves on a background thread; returns once the socket is bound.
pub fn serve_in_background(path: PathBuf) -> std::io::Result<()> {
    serve_in_background_with(path, methods::Session::default)
}

/// [`serve_in_background`] with each connection's session made by `make` (a test's own SDK and
/// AVD home, say).
pub fn serve_in_background_with(path: PathBuf, make: impl Fn() -> methods::Session + Send + Sync + 'static) -> std::io::Result<()> {
    let listener = bind(&path)?;
    let threads = Threads::new(Arc::new(make));
    std::thread::Builder::new().name("simee-api-accept".into()).spawn(move || {
        for stream in listener.incoming().flatten() {
            let _ = threads.serve(stream);
        }
    })?;
    Ok(())
}

/// Whether this process serves the API, and so outlives each call: state one call leaves for the
/// next (a pointer button held by `pointer`'s `down`) only means something then.
static SERVING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn serving() -> bool {
    SERVING.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether this process runs calls in process and outlives each one (an MCP server's backend),
/// though it serves no socket: what one call holds for the next (a pinch held by `vision`, a
/// pointer button held by `pointer`) means something here too. Set by [`set_long_lived`].
static LONG_LIVED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Says this process outlives each call it runs in process (an MCP server), so a held pinch or
/// pointer button may wait for the next call, as on a server.
pub fn set_long_lived() {
    LONG_LIVED.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Whether input one call holds (a pinch, a pointer button) can be let go by a later call: a
/// server, or a long-lived in-process caller ([`set_long_lived`]).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn holds_across_calls() -> bool {
    serving() || LONG_LIVED.load(std::sync::atomic::Ordering::Relaxed)
}

fn bind(path: &Path) -> std::io::Result<Listener> {
    // A path no socket can have is refused before anything starts, saying why (#725).
    transport::check_socket_path(path)?;
    // Fix this server's identity now, before its executable can be rebuilt under it.
    identity();
    forward::note_own_socket(path);
    SERVING.store(true, std::sync::atomic::Ordering::Relaxed);
    // Devices parked before this server started (by a CLI command, or a server before it) are
    // swept from now on.
    park::start_sweeper();
    // The host sampler is not started here: it starts at the first read (`host`, `devices_usage`,
    // an admission check) and parks again a minute after the last (`sim_host::LINGER`).
    // A socket file nobody listens on is stale. A pipe has no file: it goes with its server.
    #[cfg(unix)]
    if path.exists() && Stream::connect(path).is_err() {
        std::fs::remove_file(path)?;
    }
    Listener::bind(path)
}

/// Sends one request and waits for its response.
pub fn call(path: &Path, method: &str, params: Value) -> Result<Value, String> {
    Client::connect(path).map_err(|e| connect_error(path, &e))?.call(method, &params)
}

/// A connection to a running server: one request at a time, each answered before the next.
pub struct Client {
    stream: BufReader<Stream>,
    next_id: u64,
    line: Vec<u8>,
}

#[derive(Serialize)]
struct Outgoing<'a> {
    id: u64,
    method: &'a str,
    params: &'a Value,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    binary: bool,
}

impl Client {
    /// Connects to the server on `path`. A missing or stale socket (nothing listening) fails at
    /// once rather than waiting; a path too long for a socket says so, as the server does.
    pub fn connect(path: &Path) -> std::io::Result<Client> {
        transport::check_socket_path(path)?;
        Ok(Client::from_stream(Stream::connect(path)?))
    }

    fn from_stream(stream: Stream) -> Client {
        Client { stream: BufReader::with_capacity(IO_BUFFER, stream), next_id: 1, line: Vec::new() }
    }

    /// Calls one method; its result, or the server's error. Bytes in the result are base64.
    pub fn call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        self.exchange(method, params, false).map(|(result, _)| result)
    }

    /// Calls one method taking a result's bytes raw (a binary reply, docs/api.md): the result,
    /// with its bytes field (`screenshot`'s `png`) holding `{"binary": <len>}`, and those bytes.
    /// A method with no bytes field answers as [`Client::call`] does, with `None`; so does a server
    /// from before binary replies, which leaves the bytes base64 in the result.
    pub fn call_binary(&mut self, method: &str, params: &Value) -> Result<(Value, Option<Vec<u8>>), String> {
        self.exchange(method, params, true)
    }

    fn exchange(&mut self, method: &str, params: &Value, binary: bool) -> Result<(Value, Option<Vec<u8>>), String> {
        let mut request = serde_json::to_vec(&Outgoing { id: self.next_id, method, params, binary }).map_err(|e| e.to_string())?;
        self.next_id += 1;
        request.push(b'\n');
        self.stream.get_mut().write_all(&request).map_err(|e| e.to_string())?;
        self.line.clear();
        self.stream.read_until(b'\n', &mut self.line).map_err(|e| e.to_string())?;
        let mut value: Value = serde_json::from_slice(&self.line).map_err(|e| format!("bad response: {e}"))?;
        if self.line.capacity() > IO_BUFFER {
            self.line = Vec::new();
        }
        // Read a binary reply's bytes whatever the outcome, so the next reply starts in place.
        let bytes = match value.get("binary").and_then(Value::as_u64) {
            Some(len) => Some(self.read_bytes(len)?),
            None => None,
        };
        match value["ok"] == true {
            true => Ok((value["result"].take(), bytes)),
            false => Err(value["error"].as_str().unwrap_or("error").to_owned()),
        }
    }

    /// The `len` raw bytes after a binary reply's line; an error if the stream ends first.
    fn read_bytes(&mut self, len: u64) -> Result<Vec<u8>, String> {
        use std::io::Read as _;
        // Grown as the bytes arrive past 64 MB, rather than allocated to whatever a reply names.
        let mut bytes = Vec::with_capacity(len.min(64 << 20) as usize);
        (&mut self.stream).take(len).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        if (bytes.len() as u64) < len {
            return Err(format!("the reply ended after {} of {len} bytes", bytes.len()));
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A private state directory is new, empty, the user's alone and never another's, and goes
    /// when its guard drops (#1566).
    #[test]
    fn a_private_state_dir_is_new_empty_owner_only_and_removed_on_drop() {
        let a = private_state_dir("test").expect("made");
        let b = private_state_dir("test").expect("made");
        assert_ne!(a.path(), b.path());
        assert!(a.path().starts_with(std::env::temp_dir()), "{}", a.path().display());
        assert_eq!(std::fs::read_dir(a.path()).expect("listed").count(), 0);
        #[cfg(unix)]
        {
            use sim_core::hostfs::PermissionsExt as _;
            assert_eq!(std::fs::metadata(a.path()).expect("stat").permissions().mode() & 0o777, 0o700);
        }
        // Windows: its own access list, not the temp directory's (`C:\Windows\Temp` for SYSTEM).
        #[cfg(windows)]
        {
            let dacl = sim_winpipe::path_dacl(a.path()).expect("dacl");
            assert!(dacl.protected, "{dacl:?}");
            let sids: Vec<String> = dacl.entries.expect("a list").into_iter().map(|e| e.sid).collect();
            assert_eq!(sids, ["S-1-5-18", "S-1-5-32-544", "S-1-3-4"], "SYSTEM, Administrators, its owner");
        }
        let path = a.path().to_owned();
        std::fs::write(path.join("saved.json"), "{}").expect("a file in it");
        drop(a);
        assert!(!path.exists(), "dropped: removed with what was in it");
        assert!(b.path().exists(), "the other stays");
    }

    /// Whatever `HOME`, `SIMEE_STATE_DIR` and `SIMEE_PERF_DIR` say (or that they are unset), an
    /// isolated test process resolves its own state directory and performance store (#1580).
    #[test]
    fn an_isolated_test_process_never_resolves_the_users_state_or_perf_store() {
        let dir = isolate_for_tests();
        assert_eq!(isolate_for_tests(), dir, "once per process");
        assert_eq!(state_dir(), Some(dir.clone()));
        assert_ne!(state_dir(), user_state_dir(), "the user's");
        assert!(dir.starts_with(std::env::temp_dir()), "{}", dir.display());
        assert_eq!(perf::host_store().expect("a perf store").root(), dir.join("perf"));
        assert_eq!(perf::use_perf_dir(dir.join("perf")), Ok(()), "the same again");
        assert_eq!(perf::use_perf_dir(dir.join("other")), Err(dir.join("perf")), "another names the one in use");
    }

    /// A private state directory a process left behind goes once that process is gone; a live
    /// process's, this process's and anything not named like one stay.
    #[test]
    fn private_state_dirs_of_gone_processes_are_reaped() {
        assert_eq!(private_owner("simee-state-desktop-headless-123-0a1b2c3d4e5f"), Some(123));
        assert_eq!(private_owner("simee-state-tests-77-ff"), Some(77));
        for other in ["simee-state-123-0a1b", "simee-state-x-y-0a1b", "simee-state-x-12-zz", "simee-desktop-12-ab", "simee-state-x-12-"] {
            assert_eq!(private_owner(other), None, "{other}");
        }
        let temp = std::env::temp_dir().join(format!("simee-reap-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp);
        let me = std::process::id();
        let names = [
            "simee-state-t-1001-ab".to_owned(),
            "simee-state-t-1002-ab".to_owned(),
            format!("simee-state-t-{me}-ab"),
            "simee-other-1001-ab".to_owned(),
        ];
        for n in &names {
            std::fs::create_dir_all(temp.join(n).join("environment")).expect("dir");
        }
        reap_private_state_dirs(&temp, |pid| pid == 1002);
        let left: Vec<bool> = names.iter().map(|n| temp.join(n).exists()).collect();
        assert_eq!(left, [false, true, true, true], "only the gone process's own goes");
        let _ = std::fs::remove_dir_all(&temp);
    }

    #[cfg(unix)]
    #[test]
    fn a_long_state_dir_gets_a_short_desktop_socket_keyed_by_the_dir() {
        let long = Path::new(
            "/var/folders/zz/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/T/a-very-long-sandbox-name/more/and/more/and/more/and/more",
        );
        let short = fit_socket(long, "simee-desktop", Path::new("/tmp"));
        assert!(transport::check_socket_path(&short).is_ok(), "{}", short.display());
        assert!(short.starts_with("/tmp"), "{}", short.display());
        assert_eq!(short, fit_socket(long, "simee-desktop", Path::new("/tmp")), "every process agrees");
        let other = fit_socket(&long.join("x"), "simee-desktop", Path::new("/tmp"));
        assert_ne!(short, other, "another dir, another socket");
        // Neighbor: a path that fits is left alone.
        assert_eq!(fit_socket(Path::new("/tmp/t"), "simee-desktop", Path::new("/tmp")), Path::new("/tmp/t/simee-desktop.sock"));
    }

    #[test]
    fn help_and_errors_need_no_device() {
        let mut s = methods::Session::default();
        let help: Value = serde_json::from_str(&handle_line(&mut s, r#"{"id":7,"method":"help"}"#)).expect("json");
        assert_eq!(help["id"], 7);
        assert!(help["result"].as_array().is_some_and(|m| m.len() > 40));
        let bad: Value = serde_json::from_str(&handle_line(&mut s, "not json")).expect("json");
        assert_eq!(bad["ok"], false);
        let unknown: Value = serde_json::from_str(&handle_line(&mut s, r#"{"method":"nope"}"#)).expect("json");
        assert!(unknown["error"].as_str().is_some_and(|e| e.contains("unknown method")));
        let missing: Value = serde_json::from_str(&handle_line(&mut s, r#"{"method":"ca_debug","params":{"device":"x"}}"#)).expect("json");
        assert_eq!(missing["ok"], false);
    }

    #[test]
    fn serves_over_a_socket() {
        let path = transport::test_endpoint(&format!("simee-api-test-{}.sock", std::process::id()));
        serve_in_background(path.clone()).expect("bind");
        let result = call(&path, "help", Value::Null).expect("help");
        assert!(result.as_array().is_some_and(|m| m.iter().any(|x| x["method"] == "tap")));
        std::fs::remove_file(path).ok();
    }

    /// #725: a socket path too long for a `sockaddr_un` is refused up front, by the server (the
    /// desktop, `simee serve`) and by every client (`simee call`, the CLI's handshake) with the
    /// same message: its length, the limit and a shorter path to use.
    #[cfg(unix)]
    #[test]
    fn an_over_long_socket_path_says_why_everywhere() {
        let path = PathBuf::from(format!("/tmp/{}/simee.sock", "d".repeat(120)));
        let (len, max) = (path.as_os_str().len(), if cfg!(any(target_os = "linux", target_os = "android")) { 107 } else { 103 });
        let why = format!(
            "the socket path is {len} bytes, longer than the {max} a Unix socket's path can have on this host: \
             set SIMEE_SOCKET (or --socket) to a shorter path, such as /tmp/simee.sock"
        );
        let served = serve_in_background(path.clone()).expect_err("no socket can have this path");
        assert_eq!((served.kind(), served.to_string()), (std::io::ErrorKind::InvalidInput, why.clone()));
        assert_eq!(Client::connect(&path).err().map(|e| e.to_string()), Some(why.clone()));
        assert_eq!(call(&path, "help", Value::Null), Err(format!("{}: {why}", path.display())));
        assert_eq!(Client::handshake(&path, HANDSHAKE_TIMEOUT).err(), Some(why));
    }

    /// The longest path a socket can have still binds and serves; one byte more is refused.
    #[cfg(unix)]
    #[test]
    fn a_socket_path_at_the_limit_is_served() {
        let name = format!("simee-api-limit-{}-", std::process::id());
        let pad = transport::MAX_SOCKET_PATH - format!("/tmp/{name}.sock").len();
        let path = PathBuf::from(format!("/tmp/{name}{}.sock", "x".repeat(pad)));
        assert_eq!(path.as_os_str().len(), transport::MAX_SOCKET_PATH);
        std::fs::remove_file(&path).ok();
        serve_in_background(path.clone()).expect("the longest path binds");
        assert!(call(&path, "help", Value::Null).is_ok());
        std::fs::remove_file(&path).ok();
        let over = PathBuf::from(format!("{}x", path.display()));
        assert_eq!(transport::check_socket_path(&over).map_err(|e| e.kind()), Err(std::io::ErrorKind::InvalidInput));
    }

    /// The response line as it was built before: a `json!` object, then a string.
    fn old_response(id: &Value, outcome: &Result<Value, String>) -> String {
        match outcome {
            Ok(result) => serde_json::json!({"id": id, "ok": true, "result": result}),
            Err(error) => serde_json::json!({"id": id, "ok": false, "error": error}),
        }
        .to_string()
    }

    #[test]
    fn responses_are_the_same_bytes_as_before() {
        let cases = [
            (json!(7), Ok(Value::Null)),
            (Value::Null, Ok(json!({"width": 1206, "height": 2622.5, "png": "iVBOR\"\\\u{1}é"}))),
            (json!("abc"), Ok(json!([1, "two", {"z": 1, "a": [true, null]}]))),
            (json!({"k": 1}), Err("no device matches `nope`\n\"quoted\"".to_owned())),
            (Value::Null, Err(String::new())),
        ];
        for (id, outcome) in &cases {
            let mut out = Vec::new();
            respond(id, outcome, None, &mut out);
            assert_eq!(String::from_utf8(out).expect("utf-8"), old_response(id, outcome) + "\n");
        }
        let mut s = methods::Session::default();
        assert_eq!(handle_line(&mut s, "not json"), old_response(&Value::Null, &Err(bad_request("not json"))));
    }

    fn bad_request(line: &str) -> String {
        format!("bad request: {}", serde_json::from_str::<Request>(line).err().expect("bad"))
    }

    /// A server answering every request with `result` (or `error` for method `fail`), with the
    /// old or the new response path.
    fn fixed_server(tag: &str, result: Value, old: bool) -> PathBuf {
        fixed_server_stoppable(tag, result, old).0
    }

    /// [`fixed_server`], and a function that stops it: the accept loop ends and its listener is
    /// dropped, so the endpoint serves no more (a socket file stays behind; a pipe goes). It
    /// returns once the loop has ended; connections already open are theirs to close.
    fn fixed_server_stoppable(tag: &str, result: Value, old: bool) -> (PathBuf, impl FnOnce()) {
        let path = transport::test_endpoint(&format!("simee-api-{tag}-{}.sock", std::process::id()));
        let listener = bind(&path).expect("bind");
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopping = stopped.clone();
        let accepting = std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if stopping.load(Ordering::SeqCst) {
                    break;
                }
                let result = result.clone();
                std::thread::spawn(move || {
                    let mut writer = stream.try_clone().expect("clone");
                    let mut out = Vec::new();
                    for line in BufReader::new(stream).lines() {
                        let req: Request = serde_json::from_str(&line.expect("line")).expect("request");
                        let outcome = if req.method == "fail" { Err("it failed".to_owned()) } else { Ok(result.clone()) };
                        if old {
                            let mut line = old_response(&req.id, &outcome);
                            line.push('\n');
                            writer.write_all(line.as_bytes()).expect("write");
                        } else {
                            out.clear();
                            respond(&req.id, &outcome, None, &mut out);
                            writer.write_all(&out).expect("write");
                        }
                    }
                });
            }
        });
        let at = path.clone();
        let stop = move || {
            stopped.store(true, Ordering::SeqCst);
            // The loop is waiting for a connection: this is the one that ends it.
            drop(Stream::connect(&at));
            accepting.join().expect("the accept loop ends");
        };
        (path, stop)
    }

    /// The client as it was: a new connection, `read_line`, then the result cloned out.
    fn old_call(path: &Path, method: &str, params: Value) -> Result<Value, String> {
        let mut stream = Stream::connect(path).map_err(|e| e.to_string())?;
        let mut line = json!({"id": 1, "method": method, "params": params}).to_string();
        line.push('\n');
        stream.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
        let mut response = String::new();
        BufReader::new(stream).read_line(&mut response).map_err(|e| e.to_string())?;
        let value: Value = serde_json::from_str(&response).map_err(|e| format!("bad response: {e}"))?;
        if value["ok"] == true { Ok(value["result"].clone()) } else { Err(value["error"].as_str().unwrap_or("error").to_owned()) }
    }

    #[test]
    fn a_client_keeps_its_connection_across_calls() {
        let shot = json!({"width": 2, "height": 1, "png": "x".repeat(200_000)});
        let (path, stop) = fixed_server_stoppable("client", shot.clone(), false);
        let mut client = Client::connect(&path).expect("connect");
        for _ in 0..3 {
            assert_eq!(client.call("screenshot", &json!({"device": "booted"})), Ok(shot.clone()));
            assert_eq!(client.call("fail", &Value::Null), Err("it failed".to_owned()));
        }
        assert_eq!(call(&path, "screenshot", Value::Null), old_call(&path, "screenshot", Value::Null));
        // Stop the server: nothing listens any more. A socket file is left behind (and removed, as
        // a server's shutdown does); a pipe is gone once the last connection to it has closed, so
        // that one is waited for.
        drop(client);
        stop();
        std::fs::remove_file(&path).ok();
        let until = std::time::Instant::now() + Duration::from_secs(10);
        let gone = loop {
            let gone = Client::connect(&path).err().expect("nothing listening");
            if gone.kind() == std::io::ErrorKind::NotFound || std::time::Instant::now() > until {
                break gone;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(gone.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn a_missing_server_says_where_and_how_to_start_one() {
        use std::io::{Error, ErrorKind};
        let path = Path::new("/tmp/nope.sock");
        let msg = |kind, origin| no_server_message(path, &Error::from(kind), origin);
        let gone = msg(ErrorKind::NotFound, Origin::Env).expect("not found");
        assert!(gone.starts_with("no simee server at /tmp/nope.sock (from SIMEE_SOCKET): "), "{gone}");
        assert!(gone.ends_with("`SIMEE_SOCKET=/tmp/nope.sock simee serve`"), "{gone}");
        let stale = msg(ErrorKind::ConnectionRefused, Origin::Default).expect("refused");
        assert!(stale.contains("(the default socket)") && stale.contains("nothing listens"), "{stale}");
        assert!(stale.ends_with("Start one with `simee serve`"), "{stale}");
        // The hint names the path the user gave, so retrying it reaches the new server.
        let flag = msg(ErrorKind::NotFound, Origin::Flag).expect("not found");
        assert!(flag.contains("(given on the command line)") && flag.ends_with("`simee serve --socket /tmp/nope.sock`"), "{flag}");
        // The error ends a command: no suggestion that it could run in this process.
        assert!(!flag.contains("in this process"), "{flag}");
        // Anything else keeps its own text, with the path once.
        let denied = Error::new(ErrorKind::PermissionDenied, "denied");
        assert_eq!(no_server_message(path, &denied, Origin::Env), None);
        assert_eq!(connect_error(path, &denied), "/tmp/nope.sock: denied");
    }

    #[test]
    fn a_socket_path_says_where_it_came_from() {
        let (a, b) = (Path::new("/a.sock"), Path::new("/b.sock"));
        let set = Some(std::ffi::OsStr::new("/a.sock"));
        assert_eq!(socket_origin(a, set, b), Origin::Env);
        assert_eq!(socket_origin(b, None, b), Origin::Default);
        assert_eq!(socket_origin(Path::new("/c.sock"), set, b), Origin::Flag);
    }

    #[test]
    fn calling_a_missing_socket_explains_it() {
        let path = transport::test_endpoint(&format!("simee-api-missing-{}.sock", std::process::id()));
        let err = call(&path, "identity", Value::Null).expect_err("nothing listens");
        assert!(err.starts_with(NO_SERVER) && err.contains(&path.display().to_string()) && err.contains("simee serve"), "{err}");
    }

    #[test]
    fn a_stale_socket_fails_at_once() {
        let path = transport::test_endpoint(&format!("simee-api-stale-{}.sock", std::process::id()));
        drop(Listener::bind(&path).expect("bind"));
        let start = std::time::Instant::now();
        assert!(Client::connect(&path).is_err(), "the listener is gone");
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
        std::fs::remove_file(&path).ok();
    }

    /// PNG-like bytes with every byte a JSON line could trip on: newlines, quotes, invalid UTF-8.
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\"\\\xff\xfe binary \n bytes\n";

    /// A method table for tests: `screenshot` returns `PNG` through the real result builder,
    /// `screen` a result with no bytes field, anything else an error.
    fn fake_method(method: &str, p: &Value) -> Result<Value, String> {
        match method {
            "screenshot" => params::png_result(2, 1, PNG, p),
            "screen" => Ok(json!({"width": 2, "height": 1})),
            _ => Err("it failed".to_owned()),
        }
    }

    /// A client on one end of a socket pair whose other end the real serve loop answers with
    /// `fake_method`.
    fn fake_pair() -> Client {
        let (ours, theirs) = transport::pair();
        std::thread::spawn(move || serve_stream(theirs, fake_method));
        Client::from_stream(ours)
    }

    #[test]
    fn a_binary_reply_reads_back_byte_identical() {
        use base64::Engine as _;
        let mut client = fake_pair();
        for _ in 0..2 {
            let (result, bytes) = client.call_binary("screenshot", &json!({"device": "booted"})).expect("binary");
            assert_eq!(result, json!({"width": 2, "height": 1, "png": {"binary": PNG.len()}}));
            assert_eq!(bytes.as_deref(), Some(PNG));
            // An old-style request on the same connection: base64 in the line, as before.
            let old = client.call("screenshot", &json!({})).expect("base64");
            assert_eq!(old["png"], base64::engine::general_purpose::STANDARD.encode(PNG));
            // Binary asked of a method with no bytes field, or one that fails: the normal reply.
            assert_eq!(client.call_binary("screen", &json!({})), Ok((json!({"width": 2, "height": 1}), None)));
            assert_eq!(client.call_binary("fail", &Value::Null), Err("it failed".to_owned()));
        }
    }

    #[test]
    fn a_binary_reply_is_the_json_line_then_exactly_its_bytes() {
        use base64::Engine as _;
        let (mut ours, theirs) = transport::pair();
        std::thread::spawn(move || serve_stream(theirs, fake_method));
        ours.write_all(b"{\"id\":1,\"method\":\"screenshot\",\"binary\":true}\n{\"id\":2,\"method\":\"screenshot\"}\n").expect("write");
        ours.write_all(b"{\"id\":3,\"method\":\"screen\",\"binary\":true}\n").expect("write");
        let n = PNG.len();
        let mut expected =
            format!(r#"{{"binary":{n},"id":1,"ok":true,"result":{{"height":1,"png":{{"binary":{n}}},"width":2}}}}"#).into_bytes();
        expected.push(b'\n');
        expected.extend(PNG);
        let base64 = json!({"width": 2, "height": 1, "png": base64::engine::general_purpose::STANDARD.encode(PNG)});
        expected.extend((old_response(&json!(2), &Ok(base64)) + "\n").as_bytes());
        expected.extend((old_response(&json!(3), &Ok(json!({"width": 2, "height": 1}))) + "\n").as_bytes());
        // Exactly these bytes, read as they arrive: a stream with no half-close (a pipe) can't say
        // where the replies end any other way.
        let mut wire = vec![0; expected.len()];
        std::io::Read::read_exact(&mut ours, &mut wire).expect("read");
        assert_eq!(String::from_utf8_lossy(&wire), String::from_utf8_lossy(&expected));
        assert_eq!(wire, expected);
        // And nothing after them, where the stream can say where it ends.
        #[cfg(unix)]
        {
            half_close(&ours);
            let mut rest = Vec::new();
            std::io::Read::read_to_end(&mut ours, &mut rest).expect("read");
            assert!(rest.is_empty(), "stray bytes after the last reply: {rest:?}");
        }
    }

    /// Half-close our write side. macOS answers `ENOTCONN` when the serve loop has already finished
    /// and dropped its end; the peer being gone is what the caller wants, so only that is fine.
    #[cfg(unix)]
    fn half_close(stream: &transport::Stream) {
        match stream.shutdown(std::net::Shutdown::Write) {
            Err(e) if e.kind() == std::io::ErrorKind::NotConnected => {}
            r => r.expect("shutdown"),
        }
    }

    /// Everything the serve loop sends back for `input`, once the client stops writing (a socket
    /// can half-close; a pipe can't).
    #[cfg(unix)]
    fn served(input: &[u8]) -> Vec<u8> {
        let (mut ours, theirs) = transport::pair();
        std::thread::spawn(move || serve_stream(theirs, |m, _| if m == "fail" { Err("it failed".into()) } else { Ok(json!(m)) }));
        ours.write_all(input).expect("write");
        half_close(&ours);
        let mut wire = Vec::new();
        std::io::Read::read_to_end(&mut ours, &mut wire).expect("read");
        wire
    }

    #[cfg(unix)]
    #[test]
    fn the_serve_loop_reads_lines_as_it_always_has() {
        // `\n` and `\r\n` endings, blank and whitespace-only lines skipped, a bad line answered, and
        // a last line with no newline answered at the end of the stream.
        let wire =
            served(b"{\"id\":1,\"method\":\"a\"}\r\n\n \t\r\n{\"id\":2,\"method\":\"fail\"}\nnot json\r\n{\"id\":3,\"method\":\"c\"}");
        let expected = [
            old_response(&json!(1), &Ok(json!("a"))),
            old_response(&json!(2), &Err("it failed".into())),
            old_response(&Value::Null, &Err(bad_request("not json"))),
            old_response(&json!(3), &Ok(json!("c"))),
        ]
        .map(|line| line + "\n")
        .concat();
        assert_eq!(String::from_utf8_lossy(&wire), expected);
        // A line that isn't UTF-8 ends the connection: nothing after it is answered.
        let wire = served(b"{\"id\":1,\"method\":\"a\"}\n\xff\xfe\n{\"id\":2,\"method\":\"b\"}\n");
        assert_eq!(String::from_utf8_lossy(&wire), old_response(&json!(1), &Ok(json!("a"))) + "\n");
    }

    #[test]
    fn served_replies_are_the_bytes_handle_line_gives() {
        let path = transport::test_endpoint(&format!("simee-api-same-{}.sock", std::process::id()));
        serve_in_background(path.clone()).expect("bind");
        let mut s = methods::Session::default();
        for _ in 0..2 {
            let mut stream = BufReader::new(Stream::connect(&path).expect("connect"));
            for line in [
                r#"{"id":1,"method":"identity"}"#,
                r#"{"id":"two","method":"help","params":null}"#,
                r#"{"id":3,"method":"form_factors","params":{"platform":"android"}}"#,
                r#"{"id":4,"method":"form_factors","params":{"platform":"plan9"}}"#,
                r#"{"id":5,"method":"nope"}"#,
                r#"{"method":"identity","binary":true}"#,
                "{",
            ] {
                stream.get_mut().write_all(format!("{line}\n").as_bytes()).expect("write");
                let mut reply = String::new();
                stream.read_line(&mut reply).expect("read");
                assert_eq!(reply, handle_line(&mut s, line) + "\n", "{line}");
            }
        }
        std::fs::remove_file(path).ok();
    }

    /// A session maker that records which thread made each session.
    fn recording() -> (MakeSession, Arc<Mutex<Vec<std::thread::ThreadId>>>) {
        let made = Arc::new(Mutex::new(Vec::new()));
        let log = made.clone();
        let make: MakeSession = Arc::new(move || {
            log.lock().expect("log").push(std::thread::current().id());
            methods::Session::default()
        });
        (make, made)
    }

    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let start = std::time::Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(10), "{what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// A client whose connection `threads` serves.
    fn connect_to(threads: &Arc<Threads>) -> Client {
        let (ours, theirs) = transport::pair();
        threads.serve(theirs).expect("serve");
        Client::from_stream(ours)
    }

    #[test]
    fn a_connection_thread_serves_the_next_connection_with_a_new_session() {
        let (make, made) = recording();
        let threads = Threads::new(make);
        for n in 1..=3 {
            let mut client = connect_to(&threads);
            assert_eq!(client.call("identity", &Value::Null).as_ref(), Ok(identity()));
            drop(client);
            wait_until("the thread waits for the next connection", || threads.idle().len() == 1);
            assert_eq!(made.lock().expect("made").len(), n, "a session of its own for each connection");
        }
        let made = made.lock().expect("made");
        assert!(made.iter().all(|id| *id == made[0]), "one thread served all three in turn: {made:?}");
    }

    #[test]
    fn open_connections_have_threads_of_their_own_and_idle_threads_are_bounded() {
        let (make, made) = recording();
        let threads = Threads::with_limits(make, 2, Duration::from_millis(300));
        let mut clients: Vec<Client> = (0..4).map(|_| connect_to(&threads)).collect();
        for client in &mut clients {
            assert_eq!(client.call("identity", &Value::Null).as_ref(), Ok(identity()));
        }
        let ids = made.lock().expect("made").clone();
        assert_eq!(ids.len(), 4);
        assert!(ids.iter().enumerate().all(|(i, a)| !ids[..i].contains(a)), "four threads at once: {ids:?}");
        drop(clients);
        // Two wait for the next connection (the other two ended), then those end too.
        wait_until("two threads wait", || threads.idle().len() == 2);
        wait_until("idle threads end after a while", || threads.idle().is_empty());
        // A connection after that is served on a new thread.
        let mut client = connect_to(&threads);
        assert_eq!(client.call("identity", &Value::Null).as_ref(), Ok(identity()));
        assert!(!ids.contains(made.lock().expect("made").last().expect("made")));
    }

    #[test]
    fn a_truncated_binary_reply_is_an_error_not_a_hang() {
        let (ours, theirs) = transport::pair();
        std::thread::spawn(move || {
            let mut writer = theirs.try_clone().expect("clone");
            let mut line = String::new();
            BufReader::new(theirs).read_line(&mut line).expect("request");
            // Ten bytes promised, four sent, then the connection closes.
            writer.write_all(b"{\"binary\":10,\"id\":1,\"ok\":true,\"result\":{\"png\":{\"binary\":10}}}\n\x89PNG").expect("write");
        });
        // A guard only: a hang fails the test with a timeout error instead of stalling the run.
        transport::set_timeouts(&ours, Some(std::time::Duration::from_secs(10))).expect("timeout");
        let start = std::time::Instant::now();
        let err = Client::from_stream(ours).call_binary("screenshot", &Value::Null).expect_err("truncated");
        assert_eq!(err, "the reply ended after 4 of 10 bytes");
        assert!(start.elapsed() < std::time::Duration::from_secs(1), "{:?}", start.elapsed());
    }

    #[test]
    fn binary_is_asked_per_request_and_other_servers_answer_as_before() {
        // A server from before binary replies ignores the field: base64 comes back, no bytes.
        let shot = json!({"width": 2, "height": 1, "png": "iVBOR"});
        let path = fixed_server("binary-old", shot.clone(), true);
        let mut client = Client::connect(&path).expect("connect");
        assert_eq!(client.call_binary("screenshot", &Value::Null), Ok((shot, None)));
        std::fs::remove_file(&path).ok();
        // The real server, a method with no bytes: its JSON, then the next call on the connection.
        let path = transport::test_endpoint(&format!("simee-api-binary-{}.sock", std::process::id()));
        serve_in_background(path.clone()).expect("bind");
        let mut client = Client::connect(&path).expect("connect");
        let (help, bytes) = client.call_binary("help", &Value::Null).expect("help");
        assert!(help.as_array().is_some_and(|m| m.len() > 40) && bytes.is_none());
        assert_eq!(client.call("help", &Value::Null), Ok(help));
        std::fs::remove_file(path).ok();
        // In this process: a result's bytes come back beside it only when asked for.
        let mut s = methods::Session::default();
        assert!(call_method_binary(&mut s, "help", &Value::Null).is_ok_and(|(_, bytes)| bytes.is_none()));
        // `handle_line` gives one JSON line, so a binary request there gets base64.
        let line = handle_line(&mut s, r#"{"id":4,"method":"help","binary":true}"#);
        assert!(line.starts_with(r#"{"id":4,"ok":true,"result":[{"#), "{}", &line[..40]);
    }

    /// A 4.4 MB PNG through the socket on a kept connection, median of 50 each, interleaved: base64
    /// in the line against a binary reply, and the server writing `path` against a binary reply
    /// the client writes to the same file.
    ///     cargo test --release -p simee-api binary_reply_round_trip -- --ignored --nocapture
    #[test]
    #[ignore = "benchmark"]
    fn binary_reply_round_trip() {
        const LEN: usize = 4_400_000;
        let png: std::sync::Arc<Vec<u8>> =
            std::sync::Arc::new((0..LEN as u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect());
        let (ours, theirs) = transport::pair();
        let served = png.clone();
        std::thread::spawn(move || serve_stream(theirs, move |_, p| params::png_result(1206, 2622, served.as_slice(), p)));
        let mut client = Client::from_stream(ours);
        let file = std::env::temp_dir().join(format!("simee-binary-bench-{}.png", std::process::id()));
        let to_file = json!({"path": file.to_str()});
        let mut runs: [Vec<f64>; 4] = Default::default();
        let mut time = |i: usize, f: &mut dyn FnMut()| {
            let t = std::time::Instant::now();
            f();
            runs[i].push(t.elapsed().as_secs_f64() * 1000.0);
        };
        for _ in 0..50 {
            time(0, &mut || {
                assert_eq!(client.call("screenshot", &Value::Null).expect("base64")["png"].as_str().map(str::len), Some(5_866_668))
            });
            time(1, &mut || assert_eq!(client.call_binary("screenshot", &Value::Null).expect("binary").1.map(|b| b.len()), Some(LEN)));
            time(2, &mut || drop(client.call("screenshot", &to_file).expect("server writes")));
            time(3, &mut || {
                let bytes = client.call_binary("screenshot", &Value::Null).expect("binary").1.expect("bytes");
                std::fs::write(&file, bytes).expect("client writes");
            });
        }
        let [base64, binary, server_file, client_file] = runs.map(|mut v| {
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        });
        println!(
            "4.4 MB screenshot, median of 50: base64 {base64:.2} ms, binary {binary:.2} ms; to a file: server writes {server_file:.2} ms, \
             binary then client writes {client_file:.2} ms"
        );
        std::fs::remove_file(file).ok();
    }

    /// The median of 5 rounds of the mean microseconds per call of `f` (up to 20 000 calls or
    /// 300 ms a round).
    fn per_call_us(mut f: impl FnMut()) -> f64 {
        let mut rounds: Vec<f64> = (0..5)
            .map(|_| {
                let start = std::time::Instant::now();
                let mut n = 0;
                while n < 20_000 && (n < 20 || start.elapsed() < std::time::Duration::from_millis(300)) {
                    f();
                    n += 1;
                }
                start.elapsed().as_secs_f64() * 1e6 / n as f64
            })
            .collect();
        rounds.sort_by(f64::total_cmp);
        rounds[2]
    }

    /// Where a cheap call's time goes, in this process: parsing the request line, the method
    /// (dropping its result included), writing the response line; then the whole of
    /// `handle_line_into`, a round trip on a kept connection, and one on a new connection per call.
    ///     cargo test --release -p simee-api call_overhead -- --ignored --nocapture
    #[test]
    #[ignore = "benchmark"]
    fn call_overhead() {
        let path = transport::test_endpoint(&format!("simee-api-ovh-{}.sock", std::process::id()));
        serve_in_background(path.clone()).expect("bind");
        let mut client = Client::connect(&path).expect("connect");
        let mut s = methods::Session::default();
        let mut out = Vec::new();
        // `method` includes dropping its result; `line` is all of `handle_line_into`.
        println!(
            "{:<13} {:>8} {:>8} {:>8} {:>8} {:>8} {:>9}  µs per call",
            "method", "parse", "method", "write", "line", "kept", "per-conn"
        );
        for method in ["identity", "help", "form_factors"] {
            let line = format!(r#"{{"id":1,"method":"{method}"}}"#);
            let parse = per_call_us(|| drop(std::hint::black_box(serde_json::from_str::<Request>(&line).expect("request"))));
            let run = per_call_us(|| drop(std::hint::black_box(methods::call(&mut s, method, &Value::Null))));
            let result = methods::call(&mut s, method, &Value::Null);
            let write = per_call_us(|| {
                out.clear();
                respond(&json!(1), &result, None, &mut out);
            });
            let whole = per_call_us(|| {
                out.clear();
                handle_line_into(&mut s, &line, &mut out);
            });
            let kept = per_call_us(|| drop(client.call(method, &Value::Null).expect("kept")));
            let fresh = per_call_us(|| drop(call(&path, method, Value::Null).expect("per connection")));
            println!("{method:<13} {parse:>8.2} {run:>8.2} {write:>8.2} {whole:>8.2} {kept:>8.2} {fresh:>9.2}");
        }
        std::fs::remove_file(path).ok();
    }

    /// A 3 MB screenshot response's round trip over the socket, old path against new (server
    /// response building and client parsing), the median of 15 runs each, interleaved.
    ///     cargo test --release -p simee-api large_response_round_trip -- --ignored --nocapture
    #[test]
    #[ignore = "benchmark"]
    fn large_response_round_trip() {
        let png: String = (0..3 << 20).map(|i: u32| char::from(b'A' + (i.wrapping_mul(2_654_435_761) >> 27) as u8)).collect();
        let shot = json!({"width": 1206, "height": 2622, "png": png});
        let (old_path, new_path) = (fixed_server("bench-old", shot.clone(), true), fixed_server("bench-new", shot.clone(), false));
        let mut client = Client::connect(&new_path).expect("connect");
        let (mut old, mut new, mut new_kept) = (Vec::new(), Vec::new(), Vec::new());
        let time = |f: &mut dyn FnMut() -> Value| {
            let t = std::time::Instant::now();
            assert_eq!(f()["png"].as_str().map(str::len), Some(3 << 20));
            t.elapsed().as_secs_f64() * 1000.0
        };
        for _ in 0..15 {
            old.push(time(&mut || old_call(&old_path, "screenshot", Value::Null).expect("old")));
            new.push(time(&mut || call(&new_path, "screenshot", Value::Null).expect("new")));
            new_kept.push(time(&mut || client.call("screenshot", &Value::Null).expect("kept")));
        }
        let median = |v: &mut Vec<f64>| {
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        };
        println!(
            "3 MB response: old {:.2} ms, new {:.2} ms, new on a kept connection {:.2} ms",
            median(&mut old),
            median(&mut new),
            median(&mut new_kept)
        );
        std::fs::remove_file(old_path).ok();
        std::fs::remove_file(new_path).ok();
    }
}
