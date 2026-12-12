//! A user-mode NAT behind virtio-net: the guest's internet, as stock's slirp gives it.
//!
//! The guest sits on 10.0.2.0/24 at 10.0.2.15 (the radio HAL's `+CGCONTRDP` config). The NAT is
//! its gateway, 10.0.2.2, and its resolver, 10.0.2.3, and answers ARP for those two only. Every
//! flow the guest opens becomes a host socket of the emu process, so it needs no root, no
//! entitlement and no host interface:
//!
//! - TCP: a guest SYN starts a non-blocking connect to the real destination; once that
//!   connects, a smoltcp socket answers the SYN (a refused or failed connect answers with RST).
//!   Data moves between smoltcp's buffers and the host socket with no copy in between.
//! - UDP: one connected host socket per guest (source, destination) pair, dropped when idle.
//! - ICMP echo: one unprivileged ICMP datagram socket per (destination, identifier); echoes to
//!   the NAT's own addresses are answered here.
//! - 10.0.2.2 is the host's loopback, as on stock, except port 41000 when [`Config::sdk_socket`] is
//!   set: that is the SDK channel's Unix socket; 10.0.2.3 is the host's resolver
//!   (`/etc/resolv.conf`).
//! - Inbound TCP and UDP, the console's `redir` ([`redirect`]): a host socket per redirection;
//!   each TCP connection a smoltcp connection from the gateway to the guest, each UDP client's
//!   datagrams sent from the gateway at the client's port.
//!
//! One thread per device runs it, blocked in `poll(2)` over the host sockets it is waiting on
//! and a wakeup the device rings when the guest sends; its timeout is smoltcp's next timer or
//! the next idle flow's expiry. An idle device costs no CPU.
//!
//! The engine runs on Windows too: `poll` is `WSAPoll` (rustix), the wakeup is `notify`'s loopback
//! pair, and sockets are WinSock's. What differs there:
//!
//! - ICMP echo is dropped: an unprivileged ICMP socket doesn't exist on Windows, and
//!   `IcmpSendEcho` needs `unsafe` this crate forbids, so a guest `ping` to an outside address
//!   gets no reply (the NAT's own addresses still answer).
//! - The host's resolver isn't read: there is no `/etc/resolv.conf`, and its Windows source
//!   (`GetAdaptersAddresses`) isn't wired. [`Dns::System`] then answers nothing and logs it;
//!   [`Dns::Fixed`] works, but no caller picks it yet, so a Windows guest has no DNS until the
//!   adapters' resolvers are read.
mod engine;
mod host;
pub(crate) mod packet;
/// `redir`: host ports forwarded to the guest (#3149).
pub mod redirect;
/// `net-segment`: the second NIC's frames between linked emu processes (#539).
#[cfg_attr(not(unix), allow(dead_code))]
pub mod segment;
mod shape;
#[cfg(test)]
pub(crate) mod tests;
/// Wi-Fi: the access point and DHCP server in front of a second NAT (#836).
pub mod wifi;

use std::collections::VecDeque;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::MutexGuard;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use crate::notify::{Waker, Wakeup};
use crate::virtio::net::{Backend, RxReady};

/// slirp's MAC for its virtual hosts (`52:55:0a:00:02:02`), which the guest learns for 10.0.2.2.
pub const GATEWAY_MAC: [u8; 6] = [0x52, 0x55, 0x0a, 0x00, 0x02, 0x02];

/// Where DNS to the guest's resolver address goes.
#[derive(Clone, Debug)]
pub enum Dns {
    /// The host's resolver, from `/etc/resolv.conf` (which macOS keeps current), re-read when
    /// the host's network may have changed.
    System,
    Fixed(SocketAddr),
}

/// The port on the gateway (10.0.2.2) the SDK channel's native endpoint listens on; with
/// [`Config::sdk_socket`] set, the NAT sends the guest's connections to it there instead of the
/// host's loopback (docs/design/sdk-channel.md "Arming and discovery").
pub const SDK_PORT: u16 = 41000;

/// Frames held for the guest. Past this smoltcp holds its segments (and retries) instead.
const TO_GUEST: usize = 256;
/// Frames from the guest waiting for the net thread; past this they drop, as on a full link.
const TO_HOST: usize = 1024;

/// The guest's network, as stock lays it out.
#[derive(Clone, Debug)]
pub struct Config {
    pub gateway: Ipv4Addr,
    pub resolver: Ipv4Addr,
    pub prefix_len: u8,
    pub gateway_mac: [u8; 6],
    /// What the gateway's address reaches on the host.
    pub loopback: IpAddr,
    pub dns: Dns,
    /// How many flows (each a host socket) the guest may hold open.
    pub limits: Limits,
    /// The console's `network speed|delay|loss`: read live, so a change applies to the next frame.
    pub network: Arc<Mutex<sim_core::network::Conditions>>,
    /// When each TCP connection the guest opened started (the console's `network flows`).
    pub flows: Arc<Mutex<sim_core::network::NatFlows>>,
    /// What `network loss` draws its drops from; `None` (the default) seeds from the clock, once
    /// per boot. Tests fix it, so the packets lost are always the same ones.
    pub loss_seed: Option<u64>,
    /// The cellular data gate (`gsm data`, [`crate::telephony::Telephony::data_gate`]): while
    /// set, the guest's IP packets are dropped both ways, as at 100% `network loss` (ARP still
    /// answers), and its open flows stall until the gate opens. eth0's NAT reads it; Wi-Fi's
    /// has none. Read live, like `network`.
    pub data_off: Option<Arc<AtomicBool>>,
    /// The console's `redir` table: host ports whose connections this NAT opens to the guest.
    /// eth0's NAT serves it (the guest's 10.0.2.15); Wi-Fi's has none.
    pub redirects: Option<Arc<redirect::Redirects>>,
    /// The Unix socket (`<avd>/simee/sdk.sock`) a guest TCP connection to `gateway:`[`SDK_PORT`]
    /// reaches; `None`: that port is the host's loopback like any other. Nothing listening
    /// answers RST, as a closed host port does.
    pub sdk_socket: Option<std::path::PathBuf>,
}

/// Caps on the guest's flows. The guest is untrusted and every flow is a host file descriptor
/// of the emu process: past the process's limit (`RLIMIT_NOFILE`, 256 by default on macOS) new
/// flows fail and so does every `accept` emu makes (the console, the adb bridge).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// TCP connections, connecting or open; a SYN past this is reset.
    pub tcp: usize,
    /// Of those, host connects still in progress.
    pub tcp_connecting: usize,
    /// UDP flows; past this the one closest to expiring is dropped.
    pub udp: usize,
    /// ICMP echo flows, likewise.
    pub ping: usize,
}

/// File descriptors left for the rest of emu: disks, the console and its clients, the adb
/// bridge, the display socket and frame rings, the renderer, the NAT's own wakeup.
const RESERVED_FDS: u64 = 128;

impl Limits {
    /// The caps for a process allowed `fds` descriptors: at most 1024 TCP (256 connecting),
    /// 512 UDP and 64 ICMP flows, fewer when the limit leaves less than that after
    /// `RESERVED_FDS`.
    pub fn for_fds(fds: u64) -> Limits {
        let budget = usize::try_from(fds.saturating_sub(RESERVED_FDS)).unwrap_or(usize::MAX);
        let udp = (budget / 4).min(512);
        let ping = (budget / 16).min(64);
        let tcp = (budget - udp - ping).clamp(1, 1024);
        Limits { tcp, tcp_connecting: tcp.min(256), udp: udp.max(1), ping: ping.max(1) }
    }

    /// The caps for this process's current `RLIMIT_NOFILE` (emu raises it at start).
    pub fn from_rlimit() -> Limits {
        Limits::shared(1)
    }

    /// Each of `ways` NATs' caps (eth0's and Wi-Fi's), so together they leave the rest of emu
    /// what one would.
    pub fn shared(ways: u64) -> Limits {
        #[cfg(unix)]
        let fds = rustix::process::getrlimit(rustix::process::Resource::Nofile).current.unwrap_or(u64::MAX);
        // No descriptor limit to read: sockets there are handles, capped by memory.
        #[cfg(not(unix))]
        let fds = u64::MAX;
        Limits::for_fds_shared(fds, ways)
    }

    /// [`Limits::for_fds`] for one of `ways` NATs sharing `fds`.
    pub fn for_fds_shared(fds: u64, ways: u64) -> Limits {
        Limits::for_fds(RESERVED_FDS + fds.saturating_sub(RESERVED_FDS) / ways.max(1))
    }
}

impl Default for Config {
    fn default() -> Config {
        Config {
            gateway: Ipv4Addr::new(10, 0, 2, 2),
            resolver: Ipv4Addr::new(10, 0, 2, 3),
            prefix_len: 24,
            gateway_mac: GATEWAY_MAC,
            loopback: IpAddr::V4(Ipv4Addr::LOCALHOST),
            dns: Dns::System,
            limits: Limits::from_rlimit(),
            network: Arc::default(),
            flows: Arc::default(),
            loss_seed: None,
            data_off: None,
            redirects: None,
            sdk_socket: None,
        }
    }
}

/// What the device's worker and the net thread share.
struct Shared {
    to_host: Mutex<VecDeque<Vec<u8>>>,
    to_guest: Mutex<VecDeque<Vec<u8>>>,
    /// While the upload is shaped: the most bytes the guest's frames may wait for the net
    /// thread (about a second of the rate; `usize::MAX` otherwise), and how many wait now, in
    /// `to_host` and in the thread's hands. Past the cap frames drop, as at a full link.
    up_cap: AtomicUsize,
    up_held: AtomicUsize,
    /// Whether the thread holds a shaper (for tests: unshaped, none exists).
    shaped: AtomicBool,
    /// Whether the engine holds a shaper at all, as the engine sees it (for tests).
    #[cfg(test)]
    shaper_built: AtomicBool,
    /// How many more full-size frames the shaper's download queue takes, as of the engine's
    /// last pass (for tests: `usize::MAX` with no rate).
    #[cfg(test)]
    down_room: AtomicUsize,
    /// The engine's smoltcp clock stands still (for tests: no retransmit or zero-window probe
    /// timer ever fires, so only the traffic itself moves a connection along).
    #[cfg(test)]
    frozen_clock: AtomicBool,
    ready: Mutex<Option<RxReady>>,
    /// The net thread stopped taking smoltcp's frames because `to_guest` was full: the worker
    /// wakes it once the guest has taken half.
    guest_full: AtomicBool,
    stop: AtomicBool,
    reset: AtomicBool,
    wake: Waker,
    /// Loop iterations and open flows, for tests and diagnostics.
    iterations: AtomicU64,
    flows: AtomicUsize,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Shared {
    fn wake(&self) {
        self.wake.ring();
    }

    /// Sets the upload's cap (`held`: the bytes the thread holds already). Under the queue's
    /// lock, so frames the device adds are counted once.
    fn set_up_cap(&self, cap: Option<usize>, held: usize) {
        let q = lock(&self.to_host);
        let queued: usize = q.iter().map(Vec::len).sum();
        self.up_held.store(queued + held, Ordering::Relaxed);
        self.up_cap.store(cap.unwrap_or(usize::MAX), Ordering::Relaxed);
    }

    /// The net thread took a frame of `bytes` off the upload's queue (shaped only).
    fn up_released(&self, bytes: usize) {
        let _ = self.up_held.try_update(Ordering::Relaxed, Ordering::Relaxed, |h| Some(h.saturating_sub(bytes)));
    }

    fn ring_guest(&self) {
        if let Some(r) = lock(&self.ready).as_ref() {
            r.ring();
        }
    }
}

/// The NAT, as the virtio-net device's [`Backend`]. Its thread starts on the device's first
/// activation; a later activation (the guest rebooted or reset the device) drops every flow.
pub struct Nat {
    shared: Arc<Shared>,
    /// The engine's wakeup end and config, until the thread takes them.
    start: Option<(Wakeup, Config)>,
    thread: Option<JoinHandle<()>>,
}

impl Nat {
    pub fn new(cfg: Config) -> io::Result<Nat> {
        let (wake, wait) = crate::notify::pair()?;
        let shared = Arc::new(Shared {
            to_host: Mutex::new(VecDeque::new()),
            to_guest: Mutex::new(VecDeque::new()),
            up_cap: AtomicUsize::new(usize::MAX),
            up_held: AtomicUsize::new(0),
            shaped: AtomicBool::new(false),
            #[cfg(test)]
            shaper_built: AtomicBool::new(false),
            #[cfg(test)]
            down_room: AtomicUsize::new(usize::MAX),
            #[cfg(test)]
            frozen_clock: AtomicBool::new(false),
            ready: Mutex::new(None),
            guest_full: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            reset: AtomicBool::new(false),
            wake,
            iterations: AtomicU64::new(0),
            flows: AtomicUsize::new(0),
        });
        if let Some(r) = &cfg.redirects {
            r.attach(&shared);
        }
        Ok(Nat { shared, start: Some((wait, cfg)), thread: None })
    }

    #[cfg(test)]
    fn iterations(&self) -> u64 {
        self.shared.iterations.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    fn shaped(&self) -> bool {
        self.shared.shaped.load(Ordering::Relaxed)
    }

    /// Whether the engine holds a shaper (not whether the conditions ask for one).
    #[cfg(test)]
    fn shaper_built(&self) -> bool {
        self.shared.shaper_built.load(Ordering::Relaxed)
    }

    /// How many more full-size frames the shaped download queue takes, as of the engine's last
    /// pass; none when the engine holds no shaper.
    #[cfg(test)]
    fn download_room(&self) -> Option<usize> {
        let room = self.shared.down_room.load(Ordering::Relaxed);
        self.shaper_built().then_some(room)
    }

    /// Stops the engine's smoltcp clock at zero from its next look (see [`Shared::frozen_clock`]).
    #[cfg(test)]
    fn freeze_clock(&self) {
        self.shared.frozen_clock.store(true, Ordering::Relaxed);
    }

    #[cfg(test)]
    fn flows(&self) -> usize {
        self.shared.flows.load(Ordering::Relaxed)
    }
}

impl Backend for Nat {
    fn attach(&mut self, ready: RxReady) {
        *lock(&self.shared.ready) = Some(ready);
        lock(&self.shared.to_guest).clear();
        lock(&self.shared.to_host).clear();
        self.shared.up_held.store(0, Ordering::Relaxed);
        if let Some((wait, cfg)) = self.start.take() {
            let shared = self.shared.clone();
            let spawned = std::thread::Builder::new().name("virtio-net-nat".into()).spawn(move || {
                crate::device_thread();
                engine::Engine::new(cfg, shared).run(wait);
            });
            match spawned {
                Ok(h) => self.thread = Some(h),
                Err(e) => eprintln!("emu: net: no NAT thread ({e}); the network is link only"),
            }
        } else {
            self.shared.reset.store(true, Ordering::Release);
            self.shared.wake();
        }
    }

    fn transmit(&mut self, frame: &[u8]) {
        if self.thread.is_none() {
            return;
        }
        let mut q = lock(&self.shared.to_host);
        if q.len() >= TO_HOST {
            return;
        }
        // Counted only while shaped (the cap is finite): the unshaped path adds nothing.
        let cap = self.shared.up_cap.load(Ordering::Relaxed);
        if cap != usize::MAX {
            let held = self.shared.up_held.load(Ordering::Relaxed);
            if held + frame.len() > cap && held > 0 {
                return;
            }
            self.shared.up_held.fetch_add(frame.len(), Ordering::Relaxed);
        }
        q.push_back(frame.to_vec());
        let first = q.len() == 1;
        drop(q);
        if first {
            self.shared.wake();
        }
    }

    fn receive(&mut self) -> Option<Vec<u8>> {
        let mut q = lock(&self.shared.to_guest);
        let f = q.pop_front();
        if q.len() <= TO_GUEST / 2 && self.shared.guest_full.swap(false, Ordering::AcqRel) {
            drop(q);
            self.shared.wake();
        }
        f
    }
}

impl Drop for Nat {
    fn drop(&mut self) {
        if let Some(h) = self.thread.take() {
            self.shared.stop.store(true, Ordering::Release);
            self.shared.wake();
            let _ = h.join();
        }
    }
}
