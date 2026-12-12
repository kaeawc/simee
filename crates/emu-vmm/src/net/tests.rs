//! Frames in, frames out: a guest (raw frames, or a smoltcp stack at 10.0.2.15) talks through
//! the NAT to servers on the host's loopback.
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use smoltcp::iface::{Config as IfaceConfig, Interface, SocketHandle, SocketSet};
use smoltcp::socket::tcp;
use smoltcp::wire::{EthernetAddress, HardwareAddress, IpAddress, IpCidr};

use super::engine::Wire;
use super::packet::{self, Frame, Link};
use super::*;
use crate::virtio::Doorbell;
use crate::virtio::net::DEFAULT_MAC;

const GUEST: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);
const GW: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
const DNS: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 3);
/// Frames as the guest sends them (ipv4_frames writes the guest's direction).
const FROM_GUEST: Link = Link { gateway_mac: DEFAULT_MAC, guest_mac: GATEWAY_MAC };

fn nat(cfg: Config) -> Nat {
    let mut n = Nat::new(cfg).expect("nat");
    n.attach(RxReady::new(Arc::new(Doorbell::default())));
    n
}

fn deadline(what: &str, start: Instant) {
    assert!(start.elapsed() < Duration::from_secs(10), "timed out: {what}");
    std::thread::sleep(Duration::from_millis(1));
}

/// The next frame from the NAT that `pred` accepts, within `limit`.
fn next_frame(n: &mut Nat, limit: Duration, mut pred: impl FnMut(&[u8]) -> bool) -> Option<Vec<u8>> {
    let start = Instant::now();
    while start.elapsed() < limit {
        while let Some(f) = n.receive() {
            if pred(&f) {
                return Some(f);
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    None
}

fn arp_request(target: Ipv4Addr) -> Vec<u8> {
    let mut f = vec![0xff; 6];
    f.extend_from_slice(&DEFAULT_MAC);
    f.extend_from_slice(&[0x08, 0x06, 0, 1, 0x08, 0, 6, 4, 0, 1]);
    f.extend_from_slice(&DEFAULT_MAC);
    f.extend_from_slice(&GUEST.octets());
    f.extend_from_slice(&[0; 6]);
    f.extend_from_slice(&target.octets());
    f
}

fn is_arp_reply(f: &[u8]) -> bool {
    matches!(packet::parse(f), Frame::Arp { request: false, .. })
}

fn udp_frame(src: SocketAddrV4, dst: SocketAddrV4, payload: &[u8]) -> Vec<u8> {
    let mut d = vec![0u8; packet::UDP_HDR];
    d.extend_from_slice(payload);
    packet::udp_header(&mut d, src, dst);
    let mut out = Vec::new();
    packet::ipv4_frames(&mut out, FROM_GUEST, *src.ip(), *dst.ip(), packet::PROTO_UDP, 1, &d);
    out.remove(0)
}

fn ping_frame(dst: Ipv4Addr, ident: u16, seq: u16, data: &[u8]) -> Vec<u8> {
    let mut m = vec![packet::ICMP_ECHO_REQUEST, 0, 0, 0];
    m.extend_from_slice(&ident.to_be_bytes());
    m.extend_from_slice(&seq.to_be_bytes());
    m.extend_from_slice(data);
    let c = packet::fold(packet::sum(&m, 0));
    m[2..4].copy_from_slice(&c.to_be_bytes());
    let mut out = Vec::new();
    packet::ipv4_frames(&mut out, FROM_GUEST, GUEST, dst, packet::PROTO_ICMP, 2, &m);
    out.remove(0)
}

/// An IPv4 frame's (header, payload) with both checksums checked.
fn ip_of(f: &[u8]) -> (&[u8], &[u8]) {
    let ip = &f[packet::ETH_HDR..];
    assert_eq!(packet::fold(packet::sum(&ip[..packet::IP_HDR], 0)), 0, "IP checksum");
    let total = usize::from(u16::from_be_bytes([ip[2], ip[3]]));
    (&ip[..packet::IP_HDR], &ip[packet::IP_HDR..total])
}

fn udp_checksum_ok(src: Ipv4Addr, dst: Ipv4Addr, datagram: &[u8]) -> bool {
    let acc = packet::sum(&src.octets(), 0);
    let acc = packet::sum(&dst.octets(), acc) + u32::from(packet::PROTO_UDP) + datagram.len() as u32;
    packet::fold(packet::sum(datagram, acc)) == 0
}

#[test]
fn the_gateway_answers_arp_for_its_two_addresses_only() {
    let mut n = nat(Config::default());
    n.transmit(&arp_request(GW));
    let r = next_frame(&mut n, Duration::from_secs(5), is_arp_reply).expect("ARP reply for 10.0.2.2");
    assert_eq!(&r[0..6], &DEFAULT_MAC, "to the guest");
    assert_eq!(&r[22..28], &GATEWAY_MAC, "slirp's MAC");
    assert_eq!(&r[28..32], &GW.octets());
    n.transmit(&arp_request(DNS));
    let r = next_frame(&mut n, Duration::from_secs(5), is_arp_reply).expect("ARP reply for 10.0.2.3");
    assert_eq!(&r[28..32], &DNS.octets());

    // The guest's own address (a conflict probe) and the rest of the subnet go unanswered.
    n.transmit(&arp_request(GUEST));
    n.transmit(&arp_request(Ipv4Addr::new(10, 0, 2, 99)));
    assert!(next_frame(&mut n, Duration::from_millis(200), is_arp_reply).is_none());
}

#[test]
fn udp_reaches_the_host_and_replies_come_from_the_address_the_guest_used() {
    let server = UdpSocket::bind("127.0.0.1:0").expect("bind");
    let port = server.local_addr().expect("addr").port();
    let echo = std::thread::spawn(move || {
        let mut b = [0u8; 64];
        let (len, from) = server.recv_from(&mut b).expect("recv");
        let mut reply = b"pong:".to_vec();
        reply.extend_from_slice(&b[..len]);
        server.send_to(&reply, from).expect("send");
        b[..len].to_vec()
    });
    let mut n = nat(Config::default());
    let src = SocketAddrV4::new(GUEST, 40000);
    let dst = SocketAddrV4::new(GW, port);
    n.transmit(&udp_frame(src, dst, b"ping"));
    let f = next_frame(&mut n, Duration::from_secs(5), |f| matches!(packet::parse(f), Frame::Udp { .. })).expect("reply");
    assert_eq!(echo.join().expect("echo"), b"ping");
    let (ip, l4) = ip_of(&f);
    assert!(udp_checksum_ok(GW, GUEST, l4), "UDP checksum");
    assert_eq!(packet::parse(&f), Frame::Udp { src: dst, dst: src, payload: b"pong:ping" });
    assert_eq!(ip[8], 64, "TTL");
}

#[test]
fn dns_to_the_resolver_address_is_forwarded_and_a_long_answer_is_fragmented() {
    let resolver = UdpSocket::bind("127.0.0.1:0").expect("bind");
    let at = resolver.local_addr().expect("addr");
    let answer: Vec<u8> = (0..3000u32).map(|i| i as u8).collect();
    let expect = answer.clone();
    let fake = std::thread::spawn(move || {
        let mut b = [0u8; 512];
        let (len, from) = resolver.recv_from(&mut b).expect("query");
        resolver.send_to(&answer, from).expect("answer");
        b[..len].to_vec()
    });
    let mut n = nat(Config { dns: Dns::Fixed(at), ..Config::default() });
    let src = SocketAddrV4::new(GUEST, 51000);
    let query = b"\x12\x34\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x06google\x03com\x00\x00\x01\x00\x01";
    n.transmit(&udp_frame(src, SocketAddrV4::new(DNS, 53), query));

    // Reassemble the fragments by offset.
    let mut datagram = vec![0u8; 0];
    let start = Instant::now();
    loop {
        let f = next_frame(&mut n, Duration::from_secs(5), |f| f.len() > 34 && f[23] == packet::PROTO_UDP).expect("fragment");
        let (ip, body) = ip_of(&f);
        assert_eq!(&ip[12..16], &DNS.octets(), "from the address the guest asked");
        assert!(packet::IP_HDR + body.len() <= packet::MTU, "fits the guest's MTU");
        let ff = u16::from_be_bytes([ip[6], ip[7]]);
        let off = usize::from(ff & 0x1fff) * 8;
        if datagram.len() < off + body.len() {
            datagram.resize(off + body.len(), 0);
        }
        datagram[off..off + body.len()].copy_from_slice(body);
        if ff & 0x2000 == 0 {
            break;
        }
        deadline("fragments", start);
    }
    assert_eq!(fake.join().expect("resolver"), query, "the query reached the host's resolver");
    assert_eq!(datagram.len(), packet::UDP_HDR + expect.len());
    assert!(udp_checksum_ok(DNS, GUEST, &datagram), "checksum over the reassembled datagram");
    assert_eq!(&datagram[0..2], &53u16.to_be_bytes(), "from port 53");
    assert_eq!(&datagram[packet::UDP_HDR..], &expect[..]);
}

/// A query the guest sends the resolver and the answer it gets back both land in the NAT's DNS
/// log (#651), so `network dns` reports the lookup with the address returned.
#[test]
fn a_forwarded_query_and_its_answer_land_in_the_dns_log() {
    let resolver = UdpSocket::bind("127.0.0.1:0").expect("bind");
    let at = resolver.local_addr().expect("addr");
    let fake = std::thread::spawn(move || {
        let mut b = [0u8; 512];
        let (len, from) = resolver.recv_from(&mut b).expect("query");
        let mut answer = b[..len].to_vec();
        answer[2] = 0x81;
        answer[3] = 0x80;
        answer[7] = 1;
        answer.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 142, 250, 1, 1]);
        resolver.send_to(&answer, from).expect("answer");
    });
    let flows: Arc<std::sync::Mutex<sim_core::network::NatFlows>> = Arc::default();
    let mut n = nat(Config { dns: Dns::Fixed(at), flows: flows.clone(), ..Config::default() });
    let src = SocketAddrV4::new(GUEST, 51001);
    let query = b"\x12\x34\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x06google\x03com\x00\x00\x01\x00\x01";
    n.transmit(&udp_frame(src, SocketAddrV4::new(DNS, 53), query));
    next_frame(&mut n, Duration::from_secs(5), |f| f.len() > 34 && f[23] == packet::PROTO_UDP).expect("the answer");
    fake.join().expect("resolver");
    let lookups = sim_core::dns::Lookup::parse_report(&flows.lock().expect("flows").dns.report());
    assert_eq!(lookups.len(), 1, "{lookups:?}");
    let l = &lookups[0];
    assert_eq!((l.name.as_str(), l.qtype, l.rcode), ("google.com", sim_core::dns::TYPE_A, Some(0)));
    assert!(l.asked_ms.is_some() && l.answered_ms >= l.asked_ms, "{l:?}");
    assert_eq!(l.addrs().collect::<Vec<_>>(), [std::net::IpAddr::V4(Ipv4Addr::new(142, 250, 1, 1))]);
}

#[test]
fn ping_to_the_gateway_is_answered_and_other_addresses_go_through_an_icmp_socket() {
    let mut n = nat(Config::default());
    let is_reply = |f: &[u8]| f.len() > 34 && f[23] == packet::PROTO_ICMP && f[34] == packet::ICMP_ECHO_REPLY;
    n.transmit(&ping_frame(GW, 0x4242, 1, b"abcdefgh"));
    let f = next_frame(&mut n, Duration::from_secs(5), is_reply).expect("echo reply from 10.0.2.2");
    let (ip, m) = ip_of(&f);
    assert_eq!(&ip[12..16], &GW.octets());
    assert_eq!(packet::fold(packet::sum(m, 0)), 0, "ICMP checksum");
    assert_eq!(&m[4..8], &[0x42, 0x42, 0, 1], "identifier and sequence kept");
    assert_eq!(&m[8..], b"abcdefgh");

    if let Err(e) = host::ping() {
        eprintln!("skipping the ICMP socket half: {e} (Linux: net.ipv4.ping_group_range)");
        return;
    }
    let lo = Ipv4Addr::LOCALHOST;
    n.transmit(&ping_frame(lo, 0x0bad, 7, b"through the host"));
    let f = next_frame(&mut n, Duration::from_secs(5), is_reply).expect("echo reply through the host");
    let (ip, m) = ip_of(&f);
    assert_eq!(&ip[12..16], &lo.octets());
    assert_eq!(&ip[16..20], &GUEST.octets());
    assert_eq!(packet::fold(packet::sum(m, 0)), 0, "ICMP checksum");
    assert_eq!(&m[4..8], &[0x0b, 0xad, 0, 7], "the guest's identifier, whatever the host's socket used");
    assert_eq!(&m[8..], b"through the host");
}

/// A smoltcp stack as the guest's: 10.0.2.15 behind the NAT's gateway.
struct Guest {
    nat: Nat,
    iface: Interface,
    sockets: SocketSet<'static>,
    wire: Wire,
    epoch: Instant,
}

impl Guest {
    fn new(cfg: Config) -> Guest {
        Guest::on(nat(cfg))
    }

    /// A guest whose NAT's smoltcp clock stands still (`Nat::freeze_clock`).
    fn frozen_nat(cfg: Config) -> Guest {
        let mut n = Nat::new(cfg).expect("nat");
        n.freeze_clock();
        n.attach(RxReady::new(Arc::new(Doorbell::default())));
        Guest::on(n)
    }

    fn on(nat: Nat) -> Guest {
        let mut wire = Wire::new(true, None);
        let mut c = IfaceConfig::new(HardwareAddress::Ethernet(EthernetAddress(DEFAULT_MAC)));
        c.random_seed = 7;
        let epoch = Instant::now();
        let mut iface = Interface::new(c, &mut wire, smoltcp::time::Instant::from_millis(0));
        iface.update_ip_addrs(|a| {
            a.push(IpCidr::new(IpAddress::Ipv4(GUEST), 24)).expect("addr");
        });
        iface.routes_mut().add_default_ipv4_route(GW).expect("route");
        Guest { nat, iface, sockets: SocketSet::new(vec![]), wire, epoch }
    }

    fn pump(&mut self) {
        let now = smoltcp::time::Instant::from_micros(self.epoch.elapsed().as_micros() as i64);
        self.iface.poll(now, &mut self.wire, &mut self.sockets);
        for f in self.wire.tx.drain(..) {
            self.nat.transmit(&f);
        }
        while let Some(f) = self.nat.receive() {
            self.wire.rx.push_back(f);
        }
        self.iface.poll(now, &mut self.wire, &mut self.sockets);
    }

    fn connect(&mut self, port: u16, local: u16) -> SocketHandle {
        let s = tcp::Socket::new(tcp::SocketBuffer::new(vec![0; 65536]), tcp::SocketBuffer::new(vec![0; 65536]));
        let h = self.sockets.add(s);
        let cx = self.iface.context();
        self.sockets.get_mut::<tcp::Socket>(h).connect(cx, (IpAddress::Ipv4(GW), port), local).expect("connect");
        h
    }

    fn sock(&mut self, h: SocketHandle) -> &mut tcp::Socket<'static> {
        self.sockets.get_mut::<tcp::Socket>(h)
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&mut Guest) -> bool) {
        let start = Instant::now();
        loop {
            self.pump();
            if done(self) {
                return;
            }
            deadline(what, start);
        }
    }
}

#[test]
fn tcp_handshake_transfer_both_ways_and_teardown() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    // The guest socket's buffers are 64 KiB each way (`Guest::connect`): 4 windows up and 6 down
    // still cross many receive windows and segment boundaries; more only costs time at opt-level 0.
    // The guest closes after the download; closing first is
    // `a_guest_that_closed_its_half_still_gets_the_whole_reply_at_once`.
    const UP: usize = 4 * 65536;
    let upload: Vec<u8> = (0..UP as u32).map(|i| (i * 7) as u8).collect();
    let download: Vec<u8> = (0..6 * 65536u32).map(|i| (i * 13) as u8).collect();
    let reply = download.clone();
    let server = std::thread::spawn(move || {
        let (mut s, peer) = listener.accept().expect("accept");
        let mut got = vec![0; UP];
        s.read_exact(&mut got).expect("the upload");
        s.write_all(&reply).expect("write");
        let mut eof = Vec::new();
        s.read_to_end(&mut eof).expect("read to the guest's FIN");
        assert!(eof.is_empty(), "nothing after the upload");
        (got, peer)
    });
    let mut g = Guest::new(Config::default());
    let h = g.connect(port, 49152);
    g.until("established", |g| g.sock(h).state() == tcp::State::Established);

    let mut sent = 0;
    g.until("upload", |g| {
        let s = g.sock(h);
        if s.can_send() {
            sent += s.send_slice(&upload[sent..]).expect("send");
        }
        sent == upload.len()
    });
    let mut got = Vec::new();
    g.until("download and the server's FIN", |g| {
        let s = g.sock(h);
        while s.can_recv() {
            s.recv(|b| {
                got.extend_from_slice(b);
                (b.len(), ())
            })
            .expect("recv");
        }
        got.len() == download.len()
    });
    g.sock(h).close(); // FIN: the server's read_to_end returns
    g.until("the server's FIN", |g| matches!(g.sock(h).state(), tcp::State::TimeWait | tcp::State::Closed));
    let (uploaded, peer) = server.join().expect("server");
    assert!(peer.ip().is_loopback(), "10.0.2.2 is the host's loopback");
    assert_eq!(uploaded.len(), upload.len());
    assert!(uploaded == upload, "upload intact");
    assert_eq!(got.len(), download.len());
    assert!(got == download, "download intact");
    let start = Instant::now();
    while g.nat.flows() != 0 {
        g.pump();
        deadline("the flow is reaped", start);
    }
}

/// A guest that sends its request and shuts its half (FIN) before reading the reply, which the
/// host writes and closes after (#3718): the NAT's socket then holds data for the guest with
/// both FINs to come. The reply crosses six of the guest's 64 KiB windows, so the guest's window
/// fills and reopens with the NAT in CLOSE-WAIT. Before the fix the NAT closed at the host's EOF
/// (LAST-ACK), where smoltcp drops a window update that acknowledges nothing new, and only its
/// zero-window probe moved the transfer on, a second later. The NAT's clock is frozen, so no
/// timer of its own can: only the guest's segments do.
#[test]
fn a_guest_that_closed_its_half_still_gets_the_whole_reply_at_once() {
    const REQUEST: &[u8] = b"GET / HTTP/1.0\r\n\r\n";
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let reply: Vec<u8> = (0..6 * 65536u32).map(|i| (i * 13) as u8).collect();
    let written = reply.clone();
    let server = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().expect("accept");
        let mut request = Vec::new();
        s.read_to_end(&mut request).expect("the request, to the guest's FIN");
        s.write_all(&written).expect("write");
        request // and the host's half closes here
    });
    let mut g = Guest::frozen_nat(Config::default());
    let h = g.connect(port, 49171);
    g.until("established", |g| g.sock(h).state() == tcp::State::Established);
    assert_eq!(g.sock(h).send_slice(REQUEST).expect("send"), REQUEST.len());
    g.sock(h).close();

    let mut got = Vec::new();
    g.until("the reply and the host's FIN", |g| {
        let s = g.sock(h);
        while s.can_recv() {
            s.recv(|b| {
                got.extend_from_slice(b);
                (b.len(), ())
            })
            .expect("recv");
        }
        matches!(s.state(), tcp::State::TimeWait | tcp::State::Closed)
    });
    assert_eq!(server.join().expect("server"), REQUEST);
    assert_eq!(got.len(), reply.len());
    assert!(got == reply, "reply intact");
    g.until("the flow is reaped", |g| g.nat.flows() == 0);
}

/// A connection's start goes in the shared log when its SYN reaches the NAT, by the guest's ends,
/// on the host's clock; it stays after the flow is reaped, for a guest socket in TIME_WAIT.
#[test]
fn a_connections_start_is_logged_by_the_guests_ends() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let flows: Arc<std::sync::Mutex<sim_core::network::NatFlows>> = Arc::default();
    let unix_ms = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("clock").as_millis() as u64;
    let before = unix_ms();
    let mut g = Guest::new(Config { flows: flows.clone(), ..Config::default() });
    let h = g.connect(port, 49170);
    g.until("established", |g| g.sock(h).state() == tcp::State::Established);
    let after = unix_ms();
    let (server, _) = listener.accept().expect("accept");
    let logged = sim_core::network::NatFlows::parse(&flows.lock().expect("flows").report());
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert_eq!((logged[0].local, logged[0].remote), (SocketAddrV4::new(GUEST, 49170), SocketAddrV4::new(GW, port)));
    assert!((before..=after).contains(&logged[0].opened_ms), "{before} <= {} <= {after}", logged[0].opened_ms);
    drop(server);
    g.sock(h).close();
    let start = Instant::now();
    while g.nat.flows() != 0 {
        g.pump();
        deadline("the flow is reaped", start);
    }
    assert_eq!(sim_core::network::NatFlows::parse(&flows.lock().expect("flows").report()), logged, "kept after the flow");
}

#[test]
fn a_refused_connect_resets_the_guest_at_once() {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = l.local_addr().expect("addr").port();
    drop(l);
    let mut g = Guest::new(Config::default());
    let h = g.connect(port, 49153);
    let start = Instant::now();
    g.until("RST", |g| g.sock(h).state() == tcp::State::Closed);
    // Windows' own TCP retries a refused loopback connect before it reports it, so
    // there the bound only tells a RST from the guest giving up.
    let bound = if cfg!(windows) { Duration::from_secs(5) } else { Duration::from_millis(900) };
    assert!(start.elapsed() < bound, "a RST, not the guest's SYN retransmit timer");
    assert_eq!(g.nat.flows(), 0);
}

#[test]
fn an_idle_connection_costs_no_wakeups_and_reattaching_drops_it() {
    const HELLO: &[u8] = b"guest";
    // Accepted here, not by a thread that takes the first connection: any process on the host can
    // reach this port, and a stranger accepted first and gone would close the listener under the
    // guest's connection (#1707). The guest's is the one that says hello.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let mut g = Guest::new(Config::default());
    let h = g.connect(port, 49154);
    g.until("established", |g| g.sock(h).state() == tcp::State::Established);
    assert_eq!(g.sock(h).send_slice(HELLO).expect("send"), HELLO.len());
    let mut accepted: Vec<(TcpStream, Vec<u8>)> = Vec::new();
    let mut host = None;
    g.until("the guest's hello on the host", |_| {
        while let Ok((s, _)) = listener.accept() {
            s.set_nonblocking(true).expect("nonblocking");
            accepted.push((s, Vec::new()));
        }
        for (s, got) in &mut accepted {
            let mut b = [0u8; 16];
            while let Ok(n @ 1..) = s.read(&mut b) {
                got.extend_from_slice(&b[..n]);
            }
        }
        host = accepted.iter().position(|(_, got)| got == HELLO).map(|i| accepted.swap_remove(i).0);
        host.is_some()
    });
    let mut host = host.expect("the guest's connection");
    // A UDP flow too, which has an idle expiry.
    g.nat.transmit(&udp_frame(SocketAddrV4::new(GUEST, 40001), SocketAddrV4::new(GW, 9), b"x"));
    g.until("both flows", |g| g.nat.flows() == 2);
    for _ in 0..50 {
        g.pump();
        std::thread::sleep(Duration::from_millis(2));
    }
    let before = g.nat.iterations();
    std::thread::sleep(Duration::from_millis(500));
    let woke = g.nat.iterations() - before;
    assert!(woke <= 1, "the net thread woke {woke} times in 500 ms with nothing to do");
    assert_eq!(g.nat.flows(), 2);

    g.nat.attach(RxReady::new(Arc::new(Doorbell::default())));
    let start = Instant::now();
    while g.nat.flows() != 0 {
        deadline("flows dropped on reattach", start);
    }
    host.set_nonblocking(false).expect("blocking");
    let mut b = [0u8; 16];
    assert!(matches!(host.read(&mut b), Ok(0) | Err(_)), "the host side was closed");
}

#[test]
fn a_frame_for_an_unknown_flow_is_reset_not_forwarded() {
    // An ACK for a connection the NAT never saw (the guest's from before a reset).
    let mut tcp = vec![0u8; 20];
    tcp[0..2].copy_from_slice(&40002u16.to_be_bytes());
    tcp[2..4].copy_from_slice(&80u16.to_be_bytes());
    tcp[4..8].copy_from_slice(&1000u32.to_be_bytes());
    tcp[8..12].copy_from_slice(&2000u32.to_be_bytes());
    tcp[12] = 5 << 4;
    tcp[13] = 0x10; // ACK
    tcp[14..16].copy_from_slice(&1024u16.to_be_bytes());
    let dst = Ipv4Addr::new(192, 0, 2, 1);
    let acc = packet::sum(&GUEST.octets(), 0);
    let acc = packet::sum(&dst.octets(), acc) + u32::from(packet::PROTO_TCP) + 20;
    let c = packet::fold(packet::sum(&tcp, acc));
    tcp[16..18].copy_from_slice(&c.to_be_bytes());
    let mut out = Vec::new();
    packet::ipv4_frames(&mut out, FROM_GUEST, GUEST, dst, packet::PROTO_TCP, 3, &tcp);
    let mut n = nat(Config::default());
    n.transmit(&arp_request(GW)); // the NAT learns the guest's MAC
    n.transmit(&out[0]);
    let rst = next_frame(&mut n, Duration::from_secs(5), |f| f.len() >= 54 && f[23] == packet::PROTO_TCP).expect("RST");
    assert_eq!(rst[packet::ETH_HDR + packet::IP_HDR + 13] & 0x04, 0x04, "RST flag");
    assert_eq!(n.flows(), 0);
}

#[test]
fn flow_caps_leave_the_rest_of_emu_its_descriptors() {
    // macOS's default soft limit: the caps and emu's own descriptors fit under it.
    let l = Limits::for_fds(256);
    assert!((l.tcp + l.udp + l.ping) as u64 + RESERVED_FDS <= 256, "{l:?}");
    assert!(l.tcp_connecting <= l.tcp);
    // What emu raises the limit to on macOS, and anything above it.
    let full = Limits { tcp: 1024, tcp_connecting: 256, udp: 512, ping: 64 };
    assert_eq!(Limits::for_fds(10240), full);
    assert_eq!(Limits::for_fds(u64::MAX), full);
    // Even a starved process lets one flow of each kind through.
    let tiny = Limits::for_fds(0);
    assert!(tiny.tcp >= 1 && tiny.tcp_connecting >= 1 && tiny.udp >= 1 && tiny.ping >= 1);
}

#[test]
fn two_nats_share_what_one_would_take() {
    // eth0's and Wi-Fi's together leave emu its reserve, at the default soft limit and at emu's.
    for fds in [256, 10240] {
        let each = Limits::for_fds_shared(fds, 2);
        assert!(2 * (each.tcp + each.udp + each.ping) as u64 + RESERVED_FDS <= fds, "{fds}: {each:?}");
    }
    assert_eq!(Limits::for_fds_shared(10240, 1), Limits::for_fds(10240));
    assert_eq!(Limits::for_fds_shared(10240, 0), Limits::for_fds(10240), "zero ways is one");
}

#[test]
fn a_syn_past_the_tcp_cap_is_reset() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let limits = Limits { tcp: 2, tcp_connecting: 2, udp: 4, ping: 4 };
    let mut g = Guest::new(Config { limits, ..Config::default() });
    let a = g.connect(port, 49160);
    let b = g.connect(port, 49161);
    g.until("two established", |g| g.sock(a).state() == tcp::State::Established && g.sock(b).state() == tcp::State::Established);
    let c = g.connect(port, 49162);
    let start = Instant::now();
    g.until("the third is reset", |g| g.sock(c).state() == tcp::State::Closed);
    // Windows' own TCP retries a refused loopback connect before it reports it, so
    // there the bound only tells a RST from the guest giving up.
    let bound = if cfg!(windows) { Duration::from_secs(5) } else { Duration::from_millis(900) };
    assert!(start.elapsed() < bound, "a RST, not the guest's SYN retransmit timer");
    assert_eq!(g.nat.flows(), 2);
    assert_eq!(g.sock(a).state(), tcp::State::Established, "the open ones are untouched");
    drop(listener);
}

#[test]
fn a_dns_flow_is_dropped_once_every_query_is_answered() {
    let resolver = UdpSocket::bind("127.0.0.1:0").expect("bind");
    let at = resolver.local_addr().expect("addr");
    let fake = std::thread::spawn(move || {
        // Two queries from one socket (A and AAAA, as some resolvers send them), then answers.
        let mut b = [0u8; 512];
        let (n1, from) = resolver.recv_from(&mut b).expect("query 1");
        let q1 = b[..n1].to_vec();
        let (n2, _) = resolver.recv_from(&mut b).expect("query 2");
        let q2 = b[..n2].to_vec();
        resolver.send_to(&q1, from).expect("answer 1");
        resolver.send_to(&q2, from).expect("answer 2");
    });
    let mut n = nat(Config { dns: Dns::Fixed(at), ..Config::default() });
    let src = SocketAddrV4::new(GUEST, 51001);
    n.transmit(&udp_frame(src, SocketAddrV4::new(DNS, 53), b"query-a"));
    n.transmit(&udp_frame(src, SocketAddrV4::new(DNS, 53), b"query-aaaa"));
    let is_answer = |f: &[u8]| matches!(packet::parse(f), Frame::Udp { .. });
    let a1 = next_frame(&mut n, Duration::from_secs(5), is_answer).expect("answer 1");
    let a2 = next_frame(&mut n, Duration::from_secs(5), is_answer).expect("answer 2, after the first didn't drop the flow");
    let payload = |f: &[u8]| match packet::parse(f) {
        Frame::Udp { payload, .. } => payload.to_vec(),
        _ => unreachable!(),
    };
    assert_eq!(payload(&a1), b"query-a");
    assert_eq!(payload(&a2), b"query-aaaa");
    fake.join().expect("resolver");
    let start = Instant::now();
    while n.flows() != 0 {
        assert!(start.elapsed() < Duration::from_secs(2), "the answered DNS flow still holds a host socket");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_datagram_reaches_the_guest_whole_or_not_at_all_and_none_wait_forever() {
    const COUNT: u32 = 60;
    // 8008 bytes of UDP: 6 fragments each, so the guest's queue (256 frames) fills mid-datagram.
    const SIZE: usize = 8000;
    assert_eq!(packet::fragments(packet::UDP_HDR + SIZE), 6);
    let server = UdpSocket::bind("127.0.0.1:0").expect("bind");
    let port = server.local_addr().expect("addr").port();
    let blast = std::thread::spawn(move || {
        let mut b = [0u8; 16];
        let (_, from) = server.recv_from(&mut b).expect("go");
        // Paced, so the NAT's thread moves datagrams from the host socket into the guest's queue
        // as they come: Linux's default UDP receive buffer holds only about 15 of these, and an
        // unpaced burst would be dropped by the kernel before the NAT saw it.
        for i in 0..COUNT {
            let mut d = vec![i as u8; SIZE];
            d[..4].copy_from_slice(&i.to_be_bytes());
            server.send_to(&d, from).expect("send");
            std::thread::sleep(Duration::from_millis(2));
        }
    });
    let mut n = nat(Config::default());
    n.transmit(&udp_frame(SocketAddrV4::new(GUEST, 40010), SocketAddrV4::new(GW, port), b"go"));
    blast.join().expect("server");
    // The guest takes nothing for a while: its queue fills.
    std::thread::sleep(Duration::from_millis(300));

    // Reassemble by IP id: (bytes seen, total once the last fragment is seen).
    let mut seen: std::collections::HashMap<u16, (usize, Option<usize>)> = std::collections::HashMap::new();
    let mut last = Instant::now();
    while last.elapsed() < Duration::from_millis(500) {
        let Some(f) = n.receive() else {
            std::thread::sleep(Duration::from_millis(1));
            continue;
        };
        last = Instant::now();
        if f.len() <= 34 || f[23] != packet::PROTO_UDP {
            continue;
        }
        let (ip, body) = ip_of(&f);
        let id = u16::from_be_bytes([ip[4], ip[5]]);
        let ff = u16::from_be_bytes([ip[6], ip[7]]);
        let e = seen.entry(id).or_default();
        e.0 += body.len();
        if ff & 0x2000 == 0 {
            e.1 = Some(usize::from(ff & 0x1fff) * 8 + body.len());
        }
    }
    let whole = seen.values().filter(|(got, total)| *total == Some(*got)).count();
    let partial: Vec<_> = seen.values().filter(|(got, total)| *total != Some(*got)).collect();
    assert!(partial.is_empty(), "datagrams cut mid-way: {partial:?}");
    assert!(whole > 256 / 6, "reading resumed once the guest took frames: {whole} of {COUNT}");
    // Darwin's UDP receive buffer (786 KB) holds every datagram that waited.
    #[cfg(target_vendor = "apple")]
    assert_eq!(whole, COUNT as usize, "none dropped");
}

/// The upload's byte at `at`.
fn upload_byte(at: usize) -> u8 {
    (at.wrapping_mul(11) >> 3) as u8
}

#[test]
fn what_the_guest_sent_before_its_fin_reaches_a_slow_host() {
    enum Cmd {
        Read(usize),
        ReadToEnd,
    }
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let (cmd, cmds) = std::sync::mpsc::channel::<Cmd>();
    let server = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().expect("accept");
        // The host closes its half first and reads only when told.
        s.shutdown(std::net::Shutdown::Write).expect("half-close");
        let mut got = Vec::new();
        for c in cmds {
            match c {
                Cmd::Read(n) => {
                    let at = got.len();
                    got.resize(at + n, 0);
                    s.read_exact(&mut got[at..]).expect("read");
                }
                Cmd::ReadToEnd => {
                    s.read_to_end(&mut got).expect("read to the guest's FIN");
                    break;
                }
            }
        }
        got
    });
    let mut g = Guest::new(Config::default());
    let h = g.connect(port, 49163);
    g.until("the host's FIN", |g| g.sock(h).state() == tcp::State::CloseWait);

    // Upload until nothing more is acknowledged: the host's socket buffers and the NAT's
    // receive buffer are full, and the rest waits in the guest's.
    let mut sent = 0;
    let (mut acked, mut moved) = (0, Instant::now());
    g.until("every buffer on the way is full", |g| {
        let s = g.sock(h);
        while s.can_send() {
            sent += s
                .send(|b| {
                    for (k, v) in b.iter_mut().enumerate() {
                        *v = upload_byte(sent + k);
                    }
                    (b.len(), b.len())
                })
                .expect("send");
        }
        let now_acked = sent - s.send_queue();
        if now_acked != acked {
            (acked, moved) = (now_acked, Instant::now());
        }
        moved.elapsed() > Duration::from_millis(300)
    });
    // The host takes a little at a time, never more than the NAT has acknowledged, until the
    // guest's queue has reached the NAT. How much each read frees on the way depends on the host's
    // socket buffers (Linux autotunes them), so read in steps rather than one guessed amount. The
    // NAT then acknowledges the FIN while still holding data for the host.
    let mut requested = 0;
    g.until("the guest's queue is sent", |g| {
        let s = g.sock(h);
        if s.send_queue() == 0 {
            return true;
        }
        let acked = sent - s.send_queue();
        let step = (acked - requested.min(acked)).min(16 * 1024);
        if step > 0 && requested + step <= acked {
            requested += step;
            cmd.send(Cmd::Read(step)).expect("server");
        }
        false
    });
    g.sock(h).close();
    g.until("closed", |g| g.sock(h).state() == tcp::State::Closed);
    cmd.send(Cmd::ReadToEnd).expect("server");
    let start = Instant::now();
    while !server.is_finished() {
        g.pump();
        deadline("the host reads to the end", start);
    }
    let got = server.join().expect("server");
    assert_eq!(got.len(), sent, "every byte before the FIN reached the host");
    assert!(got.iter().enumerate().all(|(i, &v)| v == upload_byte(i)), "in order and intact");
    let start = Instant::now();
    while g.nat.flows() != 0 {
        g.pump();
        deadline("the drained flow is reaped", start);
    }
}

// Shaping: the console's `network speed|delay`, applied live to the NAT.

fn shaped(c: sim_core::network::Conditions) -> (Arc<std::sync::Mutex<sim_core::network::Conditions>>, Nat) {
    let shared = Arc::new(std::sync::Mutex::new(c));
    (shared.clone(), nat(Config { network: shared, ..Config::default() }))
}

fn cond(up: f64, down: f64, min: i32, max: i32) -> sim_core::network::Conditions {
    sim_core::network::Conditions { upload_bps: up, download_bps: down, min_latency_ms: min, max_latency_ms: max, ..Default::default() }
}

/// A host server that answers its first datagram with `count` datagrams of `size` bytes.
///
/// Loopback UDP is not reliable on a loaded host: macOS's `sendto` can fail with ENOBUFS and a
/// datagram can be dropped on the way in (#569). The server retries a failed send and leaves a
/// moment between datagrams, and [`arrivals`] tolerates the few that are still lost.
fn burst_server(count: usize, size: usize) -> (u16, std::thread::JoinHandle<()>) {
    let server = UdpSocket::bind("127.0.0.1:0").expect("bind");
    let port = server.local_addr().expect("addr").port();
    let h = std::thread::spawn(move || {
        let mut b = [0u8; 64];
        let (_, from) = server.recv_from(&mut b).expect("recv");
        for i in 0..count {
            let d = vec![i as u8; size];
            let mut tries = 0;
            while let Err(e) = server.send_to(&d, from) {
                tries += 1;
                assert!(tries < 1000, "send {i}: {e}");
                std::thread::sleep(Duration::from_millis(1));
            }
            std::thread::sleep(Duration::from_micros(200));
        }
    });
    (port, h)
}

/// How long the link stays silent, with the server done sending, before [`arrivals`] decides the
/// rest of the burst was lost. A throttled burst here releases a datagram every 80 ms at most.
const QUIET: Duration = Duration::from_secs(2);

/// The fewest datagrams of a burst of `count` that must arrive: loopback may lose a few.
fn enough(count: usize) -> usize {
    count - count / 5
}

/// Receives up to `count` datagrams from `server`'s burst, returning when each arrived since
/// `start`. It stops early once the server has sent everything and nothing has arrived for
/// [`QUIET`], and fails if fewer than [`enough`] arrived. `each` sees every arrival's ordinal.
fn arrivals(
    n: &mut Nat,
    count: usize,
    server: &std::thread::JoinHandle<()>,
    start: Instant,
    mut each: impl FnMut(&mut Nat, usize),
) -> Vec<Duration> {
    let mut at = Vec::new();
    let mut last = Instant::now();
    while at.len() < count {
        // Drain before looking at the clock, so a descheduled thread still takes what is there.
        let mut got = false;
        while let Some(f) = n.receive() {
            if matches!(packet::parse(&f), Frame::Udp { .. }) {
                at.push(start.elapsed());
                got = true;
                each(n, at.len());
                if at.len() == count {
                    break;
                }
            }
        }
        if got {
            last = Instant::now();
            continue;
        }
        if server.is_finished() && last.elapsed() >= QUIET {
            break;
        }
        assert!(last.elapsed() < Duration::from_secs(10), "no datagram for 10 s after {} of {count}", at.len());
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(at.len() >= enough(count), "only {} of {count} datagrams arrived", at.len());
    at
}

#[test]
fn download_is_throttled_to_the_rate_and_unlimited_is_unchanged() {
    // 20 datagrams of 1000 bytes at 200 kbit/s: about 0.8 s.
    let (port, server) = burst_server(20, 1000);
    let (_, mut n) = shaped(cond(0.0, 200_000.0, 0, 0));
    let t0 = Instant::now();
    n.transmit(&udp_frame(SocketAddrV4::new(GUEST, 40001), SocketAddrV4::new(GW, port), b"go"));
    let at = arrivals(&mut n, 20, &server, t0, |_, _| {});
    server.join().expect("server");
    // With as few as `enough(20)` = 16 arriving, the last still waits over 0.6 s.
    let last = *at.last().expect("arrivals");
    assert!(last >= Duration::from_millis(500), "throttled: {last:?}");
    assert!(last <= Duration::from_secs(5), "{last:?}");

    // Pin: 0 = unlimited delivers the same burst whole, with nothing held back.
    let (port, server) = burst_server(20, 1000);
    let (_, mut n) = shaped(cond(0.0, 0.0, 0, 0));
    let t0 = Instant::now();
    n.transmit(&udp_frame(SocketAddrV4::new(GUEST, 40002), SocketAddrV4::new(GW, port), b"go"));
    let at = arrivals(&mut n, 20, &server, t0, |_, _| {});
    server.join().expect("server");
    let last = *at.last().expect("arrivals");
    assert!(last < Duration::from_millis(400), "unshaped: {last:?}");
}

#[test]
fn lifting_the_throttle_mid_stream_frees_what_is_held() {
    // At 100 kbit/s the burst would take 1.7 s; `network speed full` after 3 datagrams ends it.
    let (port, server) = burst_server(20, 1000);
    let (shared, mut n) = shaped(cond(0.0, 100_000.0, 0, 0));
    let t0 = Instant::now();
    n.transmit(&udp_frame(SocketAddrV4::new(GUEST, 40003), SocketAddrV4::new(GW, port), b"go"));
    let at = arrivals(&mut n, 20, &server, t0, |_, got| {
        if got == 3 {
            shared.lock().expect("conditions").download_bps = 0.0;
        }
    });
    server.join().expect("server");
    let last = *at.last().expect("arrivals");
    assert!(last < Duration::from_millis(1300), "{last:?}");
}

#[test]
fn upload_is_throttled_and_drops_nothing() {
    let server = UdpSocket::bind("127.0.0.1:0").expect("bind");
    let port = server.local_addr().expect("addr").port();
    server.set_read_timeout(Some(Duration::from_secs(10))).expect("timeout");
    let (_, mut n) = shaped(cond(200_000.0, 0.0, 0, 0));
    let t0 = Instant::now();
    let (src, dst) = (SocketAddrV4::new(GUEST, 40004), SocketAddrV4::new(GW, port));
    for _ in 0..20 {
        n.transmit(&udp_frame(src, dst, &[7; 1000]));
    }
    let mut b = [0u8; 2000];
    for _ in 0..20 {
        server.recv_from(&mut b).expect("datagram");
    }
    let took = t0.elapsed();
    assert!(took >= Duration::from_millis(500), "throttled: {took:?}");
    assert!(took <= Duration::from_secs(5), "{took:?}");
}

#[test]
fn inbound_latency_lies_between_min_and_max_and_none_removes_it() {
    let server = UdpSocket::bind("127.0.0.1:0").expect("bind");
    let port = server.local_addr().expect("addr").port();
    let echo = std::thread::spawn(move || {
        let mut b = [0u8; 64];
        for _ in 0..2 {
            let (len, from) = server.recv_from(&mut b).expect("recv");
            server.send_to(&b[..len], from).expect("send");
        }
    });
    let (shared, mut n) = shaped(cond(0.0, 0.0, 150, 250));
    let (src, dst) = (SocketAddrV4::new(GUEST, 40005), SocketAddrV4::new(GW, port));
    let t0 = Instant::now();
    n.transmit(&udp_frame(src, dst, b"a"));
    next_frame(&mut n, Duration::from_secs(5), |f| matches!(packet::parse(f), Frame::Udp { .. })).expect("reply");
    let held = t0.elapsed();
    assert!(held >= Duration::from_millis(150), "delayed: {held:?}");
    assert!(held <= Duration::from_secs(2), "{held:?}");

    *shared.lock().expect("conditions") = cond(0.0, 0.0, 0, 0);
    // The delay is gone for what follows, on the same flow.
    let t1 = Instant::now();
    n.transmit(&udp_frame(src, dst, b"b"));
    next_frame(&mut n, Duration::from_secs(5), |f| matches!(packet::parse(f), Frame::Udp { .. })).expect("reply");
    assert!(t1.elapsed() < Duration::from_millis(150), "undelayed: {:?}", t1.elapsed());
    echo.join().expect("echo");
}

/// One datagram out to a host echo and back through `n`.
fn echo_once(n: &mut Nat, sport: u16, payload: &[u8]) {
    let server = UdpSocket::bind("127.0.0.1:0").expect("bind");
    let port = server.local_addr().expect("addr").port();
    server.set_read_timeout(Some(Duration::from_secs(5))).expect("timeout");
    let echo = std::thread::spawn(move || {
        let mut b = [0u8; 2048];
        let (len, from) = server.recv_from(&mut b).expect("recv");
        server.send_to(&b[..len], from).expect("send");
    });
    n.transmit(&udp_frame(SocketAddrV4::new(GUEST, sport), SocketAddrV4::new(GW, port), payload));
    next_frame(n, Duration::from_secs(5), |f| matches!(packet::parse(f), Frame::Udp { .. })).expect("reply");
    echo.join().expect("echo");
}

#[test]
fn an_unshaped_nat_never_builds_the_shaper_and_drops_it_when_the_conditions_set_none() {
    // Pin: with both rates 0 and no latency (the default), traffic takes the plain path.
    let (shared, mut n) = shaped(cond(0.0, 0.0, 0, 0));
    echo_once(&mut n, 40010, b"plain");
    assert!(!n.shaped(), "no shaper for unshaped conditions");
    assert!(!n.shaper_built(), "the engine holds no shaper at all");
    // Shaping on builds it; the same traffic still flows. (An unshaped engine reads the
    // conditions every 50 ms, not every pass.)
    *shared.lock().expect("conditions") = cond(0.0, 0.0, 30, 30);
    std::thread::sleep(Duration::from_millis(120));
    echo_once(&mut n, 40011, b"delayed");
    assert!(n.shaped());
    assert!(n.shaper_built(), "shaping on builds it");
    // Off again: the shaper is gone.
    *shared.lock().expect("conditions") = cond(0.0, 0.0, 0, 0);
    echo_once(&mut n, 40012, b"plain again");
    assert!(!n.shaped(), "the shaper is dropped when the conditions set none");
    assert!(!n.shaper_built(), "the engine let go of the shaper");
}

#[test]
fn tcp_through_the_shaper_finishes_at_the_set_rates() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let download: Vec<u8> = (0..50_000u32).map(|i| (i * 13) as u8).collect();
    let reply = download.clone();
    // The server stamps when the upload ends (the guest's FIN) and when it has written the
    // download, so each direction's rate is measured on its own.
    let server = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().expect("accept");
        let mut got = Vec::new();
        s.read_to_end(&mut got).expect("read to the guest's FIN");
        let uploaded = Instant::now();
        s.write_all(&reply).expect("write");
        (got.len(), uploaded)
    });
    // 50 kB down at 400 kbit/s is 1 s; 12.5 kB up at 400 kbit/s is 0.25 s.
    let network = Arc::new(std::sync::Mutex::new(cond(400_000.0, 400_000.0, 0, 0)));
    let mut g = Guest::new(Config { network, ..Config::default() });
    let t0 = Instant::now();
    let h = g.connect(port, 49170);
    g.until("established", |g| g.sock(h).state() == tcp::State::Established);
    let up = vec![5u8; 12_500];
    let mut sent = 0;
    g.until("upload", |g| {
        let s = g.sock(h);
        if s.can_send() {
            sent += s.send_slice(&up[sent..]).expect("send");
        }
        sent == up.len()
    });
    g.sock(h).close();
    let mut got = Vec::new();
    g.until("download", |g| {
        let s = g.sock(h);
        while s.can_recv() {
            s.recv(|b| {
                got.extend_from_slice(b);
                (b.len(), ())
            })
            .expect("recv");
        }
        matches!(s.state(), tcp::State::TimeWait | tcp::State::Closed)
    });
    let done = Instant::now();
    let (uploaded_len, uploaded) = server.join().expect("server");
    assert_eq!(uploaded_len, up.len(), "the upload arrived whole");
    assert!(got == download, "the download is intact");
    // Each rate is a floor on its own direction (the bucket starts with a 20 ms burst, so a
    // little under the ideal); retransmits past the queue's cap and timer granularity stretch
    // them, but not without bound.
    let up_took = uploaded.duration_since(t0);
    let down_took = done.duration_since(uploaded);
    assert!(up_took >= Duration::from_millis(200), "upload throttled: {up_took:?}");
    assert!(up_took <= Duration::from_secs(5), "upload: {up_took:?}");
    assert!(down_took >= Duration::from_millis(800), "download throttled: {down_took:?}");
    assert!(down_took <= Duration::from_secs(8), "download: {down_took:?}");
}

// Control replies under a full download queue (`network speed gsm`: 14.4 kbit/s each way).

/// Waits for the shaper to take the burst's first frames through its opening allowance and hold
/// more behind them until its download queue has no room for another full frame (a second frame
/// leaves 0.8 s after the first): the queue stays full until about 1.6 s, and it is then that a
/// reply needs the reserve.
fn until_download_full(n: &Nat) {
    let start = Instant::now();
    while n.download_room() != Some(0) {
        assert!(start.elapsed() < Duration::from_secs(5), "the download queue never filled: room {:?}", n.download_room());
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// A datagram payload that makes a 1500-byte frame: at 14.4 kbit/s the queue (24288 bits)
/// takes two of them and has no room left for even a small frame.
const FILL: usize = 1458;

/// A shaped NAT whose download queue is full of datagrams nobody has taken yet.
fn full_download_queue() -> (Nat, std::thread::JoinHandle<()>) {
    let (port, server) = burst_server(40, FILL);
    let (_, mut n) = shaped(cond(14_400.0, 14_400.0, 0, 0));
    n.transmit(&udp_frame(SocketAddrV4::new(GUEST, 40020), SocketAddrV4::new(GW, port), b"go"));
    until_download_full(&n);
    (n, server)
}

impl Guest {
    /// Sends what the stack has to say and nothing back: a guest that sends once and waits.
    fn send_once(&mut self) {
        let now = smoltcp::time::Instant::from_micros(self.epoch.elapsed().as_micros() as i64);
        self.iface.poll(now, &mut self.wire, &mut self.sockets);
        for f in self.wire.tx.drain(..) {
            self.nat.transmit(&f);
        }
    }
}

fn tcp_flags(f: &[u8]) -> Option<(bool, bool)> {
    match packet::parse(f) {
        Frame::Tcp { syn, ack, .. } => Some((syn, ack)),
        _ => None,
    }
}

#[test]
fn a_syn_gets_its_syn_ack_though_the_download_queue_is_full() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let mut g = Guest::new(Config { network: Arc::new(std::sync::Mutex::new(cond(14_400.0, 14_400.0, 0, 0))), ..Config::default() });
    // A first connection teaches the guest the gateway's MAC, so its next SYN goes out whole.
    let warm = g.connect(port, 49179);
    g.until("established", |g| g.sock(warm).state() == tcp::State::Established);
    let (port_udp, server) = burst_server(40, FILL);
    g.nat.transmit(&udp_frame(SocketAddrV4::new(GUEST, 40021), SocketAddrV4::new(GW, port_udp), b"go"));
    until_download_full(&g.nat);
    let _h = g.connect(port, 49180);
    g.send_once(); // one SYN, never retransmitted: the SYN-ACK must be the NAT's first answer
    let f = next_frame(&mut g.nat, Duration::from_secs(20), |f| tcp_flags(f) == Some((true, true)));
    // (smoltcp sends it from its egress, which waits for room rather than dropping it.)
    assert!(f.is_some(), "the SYN-ACK was lost behind the bulk data");
    drop(server);
}

#[test]
fn a_guests_data_gets_its_ack_though_the_download_queue_is_full() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().expect("accept");
        let mut b = [0u8; 64];
        s.read_exact(&mut b[..32]).expect("the guest's data");
    });
    let mut g = Guest::new(Config { network: Arc::new(std::sync::Mutex::new(cond(14_400.0, 14_400.0, 0, 0))), ..Config::default() });
    let h = g.connect(port, 49181);
    g.until("established", |g| g.sock(h).state() == tcp::State::Established);
    let (port_udp, burst) = burst_server(40, FILL);
    g.nat.transmit(&udp_frame(SocketAddrV4::new(GUEST, 40022), SocketAddrV4::new(GW, port_udp), b"go"));
    until_download_full(&g.nat);
    g.sock(h).send_slice(&[9u8; 32]).expect("send");
    g.send_once();
    let ack = next_frame(&mut g.nat, Duration::from_secs(20), |f| packet::is_control(f) && tcp_flags(f) == Some((false, true)));
    assert!(ack.is_some(), "the ACK for the guest's data was lost behind the bulk data");
    server.join().expect("server");
    drop(burst);
}

#[test]
fn an_arp_reply_survives_a_full_download_queue() {
    let (mut n, server) = full_download_queue();
    n.transmit(&arp_request(GW));
    assert!(next_frame(&mut n, Duration::from_secs(20), is_arp_reply).is_some(), "the ARP reply was dropped");
    drop(server);
}

#[test]
fn control_frames_past_a_full_queue_hold_a_bounded_reserve_and_bulk_is_still_refused() {
    let (mut n, server) = full_download_queue();
    // A flood of ARP requests: more replies than any reserve holds.
    for _ in 0..2000 {
        n.transmit(&arp_request(GW));
    }
    // Drain until the first reply comes out from behind the bulk (about 2 s at 14.4 kbit/s: the
    // two full frames ahead of it), then a moment more (a 42-byte reply leaves every 23 ms).
    // Draining the whole reserve would take 13 s at this rate (#795); how many replies the
    // reserve takes is `shape`'s
    // `control_frames_use_a_bounded_reserve_when_bulk_finds_the_queue_full`.
    let (mut arp, mut bulk) = (0, 0);
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut more = None;
    while more.is_none_or(|t| Instant::now() < t) && Instant::now() < deadline {
        while let Some(f) = n.receive() {
            if is_arp_reply(&f) {
                arp += 1;
            } else {
                bulk += 1;
            }
        }
        if arp > 0 && more.is_none() {
            more = Some(Instant::now() + Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    // The reserve is 16 full frames of bits; a 42-byte ARP reply is 336 bits.
    assert!(arp > 0, "some replies got through");
    assert!(arp < 2000, "the reserve is bounded: {arp} replies");
    assert!(bulk <= 40, "bulk stays within the queue: {bulk}");
    drop(server);
}

// Loss: the console's `network loss`, applied at the NAT to the guest's TCP, UDP and ICMP.

/// A NAT losing `up`% and `down`% of packets, its loss drawn from `seed`.
fn lossy(up: f64, down: f64, seed: u64) -> (Arc<std::sync::Mutex<sim_core::network::Conditions>>, Nat) {
    let c = sim_core::network::Conditions { upload_loss_pct: up, download_loss_pct: down, ..Default::default() };
    let shared = Arc::new(std::sync::Mutex::new(c));
    (shared.clone(), nat(Config { network: shared, loss_seed: Some(seed), ..Config::default() }))
}

fn is_echo_reply(f: &[u8]) -> bool {
    f.len() > 34 && f[23] == packet::PROTO_ICMP && f[34] == packet::ICMP_ECHO_REPLY
}

/// The next payload a host UDP server reads within `limit`: a positive check ends at its
/// datagram instead of waiting out a quiet window.
fn received_one(server: &UdpSocket, limit: Duration) -> Option<Vec<u8>> {
    server.set_read_timeout(Some(limit)).expect("timeout");
    let mut b = [0u8; 64];
    server.recv_from(&mut b).ok().map(|(n, _)| b[..n].to_vec())
}

/// The payloads a host UDP server reads until it has been quiet for `quiet`.
fn received(server: &UdpSocket, quiet: Duration) -> Vec<Vec<u8>> {
    server.set_read_timeout(Some(quiet)).expect("timeout");
    let mut got = Vec::new();
    let mut b = [0u8; 64];
    while let Ok((n, _)) = server.recv_from(&mut b) {
        got.push(b[..n].to_vec());
    }
    got
}

#[test]
fn full_upload_loss_drops_the_guests_datagrams_and_pings_but_never_arp() {
    let server = UdpSocket::bind("127.0.0.1:0").expect("bind");
    let dst = SocketAddrV4::new(GW, server.local_addr().expect("addr").port());
    let src = SocketAddrV4::new(GUEST, 40100);
    let (shared, mut n) = lossy(100.0, 0.0, 1);
    n.transmit(&arp_request(GW));
    assert!(next_frame(&mut n, Duration::from_secs(5), is_arp_reply).is_some(), "ARP is link control, never lost");
    for i in 0..5u8 {
        n.transmit(&udp_frame(src, dst, &[i]));
    }
    n.transmit(&ping_frame(GW, 0x99, 1, b"lost"));
    assert!(received(&server, Duration::from_millis(300)).is_empty(), "every datagram was lost");
    assert!(next_frame(&mut n, Duration::from_millis(200), is_echo_reply).is_none(), "the echo request was lost");
    // `network loss none`: the next look at the conditions lets traffic through again.
    assert_eq!(shared.lock().expect("network").set_loss("none"), Ok(()));
    std::thread::sleep(Duration::from_millis(120));
    n.transmit(&udp_frame(src, dst, b"back"));
    assert_eq!(received_one(&server, Duration::from_secs(5)), Some(b"back".to_vec()));
    n.transmit(&ping_frame(GW, 0x99, 2, b"back"));
    assert!(next_frame(&mut n, Duration::from_secs(5), is_echo_reply).is_some());
}

/// `gsm data` off (the telephony data gate shut) loses every packet both ways while `network
/// loss` says none, ARP still answers, and opening the gate lets traffic through again.
#[test]
fn a_shut_data_gate_drops_the_guests_traffic_until_it_opens() {
    let server = UdpSocket::bind("127.0.0.1:0").expect("bind");
    let dst = SocketAddrV4::new(GW, server.local_addr().expect("addr").port());
    let src = SocketAddrV4::new(GUEST, 40200);
    let gate = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let mut n = nat(Config { data_off: Some(gate.clone()), loss_seed: Some(1), ..Config::default() });
    n.transmit(&arp_request(GW));
    assert!(next_frame(&mut n, Duration::from_secs(5), is_arp_reply).is_some(), "ARP is link control, never lost");
    n.transmit(&udp_frame(src, dst, b"off"));
    n.transmit(&ping_frame(GW, 0x98, 1, b"off"));
    assert!(received(&server, Duration::from_millis(300)).is_empty(), "no data while the gate is shut");
    assert!(next_frame(&mut n, Duration::from_millis(200), is_echo_reply).is_none(), "the echo request was lost");
    gate.store(false, std::sync::atomic::Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(120));
    n.transmit(&udp_frame(src, dst, b"on"));
    assert_eq!(received_one(&server, Duration::from_secs(5)), Some(b"on".to_vec()));
    n.transmit(&ping_frame(GW, 0x98, 2, b"on"));
    assert!(next_frame(&mut n, Duration::from_secs(5), is_echo_reply).is_some());
}

/// For other devices' tests: a NAT at 100% loss both ways, sent a ping, loses it (true), so a
/// test that runs beside it knows the loss is live.
#[cfg(unix)]
pub(crate) fn full_loss_drops_a_ping() -> bool {
    let (_, mut n) = lossy(100.0, 100.0, 1);
    n.transmit(&arp_request(GW));
    assert!(next_frame(&mut n, Duration::from_secs(5), is_arp_reply).is_some(), "ARP is link control, never lost");
    n.transmit(&ping_frame(GW, 0x97, 1, b"lost"));
    next_frame(&mut n, Duration::from_millis(300), is_echo_reply).is_none()
}

#[test]
fn full_download_loss_drops_what_the_host_sends_back_but_the_host_still_hears_the_guest() {
    let server = UdpSocket::bind("127.0.0.1:0").expect("bind");
    let dst = SocketAddrV4::new(GW, server.local_addr().expect("addr").port());
    let echo = std::thread::spawn(move || {
        let mut b = [0u8; 64];
        let (len, from) = server.recv_from(&mut b).expect("recv");
        server.send_to(&b[..len], from).expect("send");
        b[..len].to_vec()
    });
    let (_, mut n) = lossy(0.0, 100.0, 1);
    n.transmit(&arp_request(GW));
    assert!(next_frame(&mut n, Duration::from_secs(5), is_arp_reply).is_some(), "ARP is link control, never lost");
    n.transmit(&udp_frame(SocketAddrV4::new(GUEST, 40101), dst, b"hello"));
    assert_eq!(echo.join().expect("echo"), b"hello", "the upload is lossless");
    assert!(
        next_frame(&mut n, Duration::from_millis(300), |f| matches!(packet::parse(f), Frame::Udp { .. })).is_none(),
        "the reply was lost"
    );
    n.transmit(&ping_frame(GW, 0x98, 1, b"lost"));
    assert!(next_frame(&mut n, Duration::from_millis(200), is_echo_reply).is_none(), "the echo reply was lost");
}

/// The NAT draws its loss from the seed it was given: half the guest's datagrams are lost,
/// exactly the ones that seed's pattern picks.
#[test]
fn a_seeded_half_loss_drops_exactly_the_seeds_pattern() {
    let server = UdpSocket::bind("127.0.0.1:0").expect("bind");
    let dst = SocketAddrV4::new(GW, server.local_addr().expect("addr").port());
    let src = SocketAddrV4::new(GUEST, 40102);
    let frames: Vec<Vec<u8>> = (0..40u8).map(|i| udp_frame(src, dst, &[i])).collect();
    let mut expect = super::shape::Loss::new(99);
    expect.set(50.0, 0.0);
    let kept: Vec<Vec<u8>> = (0..40u8).zip(&frames).filter(|(_, f)| !expect.drop_up(f)).map(|(i, _)| vec![i]).collect();
    assert!((10..=30).contains(&kept.len()), "{}", kept.len());
    let (_, mut n) = lossy(50.0, 0.0, 99);
    for f in &frames {
        n.transmit(f);
    }
    assert_eq!(received(&server, Duration::from_millis(500)), kept);
}

/// A host port nobody holds now (it can be taken again before it is used; tests retry nothing).
/// A loopback port free for both TCP and UDP. A port free for TCP can still refuse UDP: Windows
/// answers WSAEACCES (10013) for ports in its excluded ranges, which a test redirecting both
/// protocols on one port number would hit at random.
fn free_port() -> u16 {
    for _ in 0..64 {
        let port = TcpListener::bind("127.0.0.1:0").expect("bind").local_addr().expect("addr").port();
        if UdpSocket::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
    panic!("no loopback port free for both TCP and UDP in 64 tries")
}

fn tcp_redir(host_port: u16, guest_port: u16) -> sim_core::redir::Redir {
    sim_core::redir::Redir { proto: sim_core::redir::Proto::Tcp, host_port, guest_port }
}

/// `redir add`: a host client's connection reaches a guest listener, from the gateway, and data
/// goes both ways; either side's close reaches the other; `redir del` closes the host port.
#[test]
fn a_redirected_host_port_reaches_the_guest_both_ways_and_del_closes_it() {
    let redirects = Arc::new(redirect::Redirects::default());
    let mut g = Guest::new(Config { redirects: Some(redirects.clone()), ..Config::default() });
    let s = tcp::Socket::new(tcp::SocketBuffer::new(vec![0; 65536]), tcp::SocketBuffer::new(vec![0; 65536]));
    let h = g.sockets.add(s);
    g.sock(h).listen(5000).expect("listen");
    let port = free_port();
    redirects.add(tcp_redir(port, 5000)).expect("add");
    assert_eq!(redirects.list(), vec![tcp_redir(port, 5000)]);

    let mut host = TcpStream::connect(("127.0.0.1", port)).expect("connect to the redirected port");
    host.set_nonblocking(true).expect("nonblocking");
    let client_port = host.local_addr().expect("addr").port();
    g.until("the guest accepts", |g| g.sock(h).state() == tcp::State::Established);
    let remote = g.sock(h).remote_endpoint().expect("remote");
    assert_eq!(remote.addr, IpAddress::Ipv4(GW), "redirected connections come from the gateway");
    assert_eq!(remote.port, client_port, "at the host client's port, as slirp shows it");

    let upload: Vec<u8> = (0..300_000u32).map(|i| (i * 7) as u8).collect();
    let download: Vec<u8> = (0..400_000u32).map(|i| (i * 13) as u8).collect();
    let (mut sent_up, mut got_up, mut sent_down, mut got_down) = (0, Vec::new(), 0, Vec::new());
    g.until("both directions", |g| {
        if sent_up < upload.len()
            && let Ok(n) = host.write(&upload[sent_up..])
        {
            sent_up += n;
        }
        let s = g.sock(h);
        while s.can_recv() {
            s.recv(|b| {
                got_up.extend_from_slice(b);
                (b.len(), ())
            })
            .expect("recv");
        }
        if s.can_send() && sent_down < download.len() {
            sent_down += s.send_slice(&download[sent_down..]).expect("send");
        }
        let mut b = [0u8; 65536];
        while let Ok(n @ 1..) = host.read(&mut b) {
            got_down.extend_from_slice(&b[..n]);
        }
        got_up.len() == upload.len() && got_down.len() == download.len()
    });
    assert!(got_up == upload, "host to guest intact");
    assert!(got_down == download, "guest to host intact");

    // The host closes its half: the guest reads its FIN, then closes too, and the host reads EOF.
    host.shutdown(std::net::Shutdown::Write).expect("shutdown");
    g.until("the host's FIN at the guest", |g| !g.sock(h).may_recv());
    g.sock(h).close();
    let mut eof = false;
    g.until("the guest's FIN at the host", |_| {
        let mut b = [0u8; 16];
        eof = matches!(host.read(&mut b), Ok(0));
        eof
    });
    let start = Instant::now();
    while g.nat.flows() != 0 {
        g.pump();
        deadline("the flow is reaped", start);
    }

    // `redir del`: the port closes once the NAT lets go of its listener.
    assert!(redirects.del(sim_core::redir::Proto::Tcp, port));
    assert!(!redirects.del(sim_core::redir::Proto::Tcp, port), "gone already");
    assert!(redirects.list().is_empty());
    let start = Instant::now();
    while TcpStream::connect(("127.0.0.1", port)).is_ok() {
        g.pump();
        deadline("the host port closes", start);
    }
}

/// A redirected connection to a guest port nobody listens on: the guest resets it and the host
/// client sees its connection closed, not hung.
#[test]
fn a_redirect_to_a_closed_guest_port_closes_the_host_client() {
    let redirects = Arc::new(redirect::Redirects::default());
    let mut g = Guest::new(Config { redirects: Some(redirects.clone()), ..Config::default() });
    let port = free_port();
    redirects.add(tcp_redir(port, 5001)).expect("add");
    let mut host = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    host.set_nonblocking(true).expect("nonblocking");
    let mut closed = false;
    g.until("the host client closed", |_| {
        let mut b = [0u8; 16];
        closed = match host.read(&mut b) {
            Ok(0) => true,
            Err(e) => e.kind() != std::io::ErrorKind::WouldBlock,
            Ok(_) => false,
        };
        closed
    });
    let start = Instant::now();
    while g.nat.flows() != 0 {
        g.pump();
        deadline("the flow is reaped", start);
    }
}

/// The guest closes first: the host client reads its EOF while its own half stays open and
/// can still send; once the client closes too the flow is reaped.
#[test]
fn a_guest_that_closes_first_ends_the_redirected_connection() {
    let redirects = Arc::new(redirect::Redirects::default());
    let mut g = Guest::new(Config { redirects: Some(redirects.clone()), ..Config::default() });
    let s = tcp::Socket::new(tcp::SocketBuffer::new(vec![0; 65536]), tcp::SocketBuffer::new(vec![0; 65536]));
    let h = g.sockets.add(s);
    g.sock(h).listen(5000).expect("listen");
    let port = free_port();
    redirects.add(tcp_redir(port, 5000)).expect("add");
    let mut host = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    host.set_nonblocking(true).expect("nonblocking");
    g.until("the guest accepts", |g| g.sock(h).state() == tcp::State::Established);
    g.sock(h).send_slice(b"bye").expect("send");
    g.sock(h).close();
    let mut got = Vec::new();
    let mut eof = false;
    g.until("the guest's data, then its FIN, at the host", |_| {
        let mut b = [0u8; 16];
        match host.read(&mut b) {
            Ok(0) => eof = true,
            Ok(n) => got.extend_from_slice(&b[..n]),
            Err(_) => {}
        }
        eof
    });
    assert_eq!(got, b"bye");
    // The client's half is still open: what it sends reaches the guest's closing socket's peer
    // state, and its close finishes the connection.
    drop(host);
    let start = Instant::now();
    while g.nat.flows() != 0 {
        g.pump();
        deadline("the flow is reaped", start);
    }
}

/// A guest reset (the device re-activated) drops its flows, not the redirections: the same host
/// port reaches a new guest listener.
#[test]
fn a_redirect_survives_a_guest_reset() {
    let redirects = Arc::new(redirect::Redirects::default());
    let mut g = Guest::new(Config { redirects: Some(redirects.clone()), ..Config::default() });
    let port = free_port();
    redirects.add(tcp_redir(port, 5000)).expect("add");
    for round in 0..2 {
        let s = tcp::Socket::new(tcp::SocketBuffer::new(vec![0; 65536]), tcp::SocketBuffer::new(vec![0; 65536]));
        let h = g.sockets.add(s);
        g.sock(h).listen(5000).expect("listen");
        let host = TcpStream::connect(("127.0.0.1", port)).expect("connect to the redirected port");
        g.until("the guest accepts", |g| g.sock(h).state() == tcp::State::Established);
        assert_eq!(redirects.list(), vec![tcp_redir(port, 5000)], "round {round}");
        // The guest resets the device: every flow goes, and so do the guest's sockets.
        g.nat.attach(RxReady::new(Arc::new(Doorbell::default())));
        g.sockets = SocketSet::new(vec![]);
        let start = Instant::now();
        while g.nat.flows() != 0 {
            g.pump();
            deadline("the flows are dropped", start);
        }
        drop(host);
    }
}

/// `redir del` returns with the port free: an `add` of it right after succeeds, as stock's
/// does (#3333). The NAT thread runs, so the del has to wait for it to let go of the listener.
#[test]
fn a_deleted_redirect_port_can_be_added_at_once() {
    let redirects = Arc::new(redirect::Redirects::default());
    let _n = nat(Config { redirects: Some(redirects.clone()), ..Config::default() });
    let port = free_port();
    redirects.add(tcp_redir(port, 5000)).expect("add");
    for round in 0..200 {
        assert!(redirects.del(sim_core::redir::Proto::Tcp, port), "round {round}");
        redirects.add(tcp_redir(port, 5001 + round)).unwrap_or_else(|e| panic!("round {round}: {e:?}"));
    }
}

/// A NAT whose engine hasn't started (before eth0 is up) holds no listener, so `del` doesn't
/// wait for it.
#[test]
fn del_does_not_wait_for_an_engine_that_is_not_running() {
    let redirects = Arc::new(redirect::Redirects::default());
    let _n = Nat::new(Config { redirects: Some(redirects.clone()), ..Config::default() }).expect("nat");
    let port = free_port();
    redirects.add(tcp_redir(port, 5000)).expect("add");
    let start = Instant::now();
    assert!(redirects.del(sim_core::redir::Proto::Tcp, port));
    assert!(start.elapsed() < Duration::from_millis(50), "del waited {:?}", start.elapsed());
}

/// `redir add` on a machine with no NAT (no eth0) is refused, not accepted into a table
/// nothing reads; so is one whose NAT is gone.
#[test]
fn a_redirect_is_refused_without_a_nat() {
    let redirects = Arc::new(redirect::Redirects::default());
    redirects.no_nat();
    assert!(matches!(redirects.add(tcp_redir(free_port(), 5000)), Err(redirect::AddError::NoNat)));
    assert!(redirects.list().is_empty());

    let redirects = Arc::new(redirect::Redirects::default());
    let n = nat(Config { redirects: Some(redirects.clone()), ..Config::default() });
    redirects.add(tcp_redir(free_port(), 5000)).expect("served");
    drop(n);
    assert!(matches!(redirects.add(tcp_redir(free_port(), 5000)), Err(redirect::AddError::NoNat)));
}

/// A guest reset drops the NAT and builds another on the same table: an `add` in between is
/// kept for the new NAT, not refused (#3421). Any other stop leaves the dead NAT refusing.
#[test]
fn a_redirect_added_while_a_reset_replaces_the_nat_is_served_by_the_new_one() {
    let redirects = Arc::new(redirect::Redirects::default());
    let n = nat(Config { redirects: Some(redirects.clone()), ..Config::default() });
    redirects.detach();
    drop(n);
    let port = free_port();
    redirects.add(tcp_redir(port, 5000)).expect("a NAT will attach");
    let _n = nat(Config { redirects: Some(redirects.clone()), ..Config::default() });
    assert_eq!(redirects.list(), vec![tcp_redir(port, 5000)]);
    assert!(matches!(redirects.add(tcp_redir(port, 5000)), Err(redirect::AddError::Active)));
}

/// Without `detach` (power-off, a fault, `kill`) the dead NAT still answers `NO_NAT`.
#[test]
fn a_redirect_after_a_non_reset_stop_is_refused() {
    let redirects = Arc::new(redirect::Redirects::default());
    let n = nat(Config { redirects: Some(redirects.clone()), ..Config::default() });
    drop(n);
    assert!(matches!(redirects.add(tcp_redir(free_port(), 5000)), Err(redirect::AddError::NoNat)));
    // Absent stays absent: a reset of a machine with no NAT doesn't invite adds.
    let redirects = Arc::new(redirect::Redirects::default());
    redirects.no_nat();
    redirects.detach();
    assert!(matches!(redirects.add(tcp_redir(free_port(), 5000)), Err(redirect::AddError::NoNat)));
}

/// While the NAT is still coming up (not attached yet) `redir add` is kept for it, not refused:
/// the NAT takes the table when it attaches.
#[test]
fn a_redirect_added_before_the_nat_attaches_is_kept() {
    let redirects = Arc::new(redirect::Redirects::default());
    let port = free_port();
    redirects.add(tcp_redir(port, 5000)).expect("the NAT may yet attach");
    assert_eq!(redirects.list().len(), 1);
    let _n = nat(Config { redirects: Some(redirects.clone()), ..Config::default() });
    assert!(matches!(redirects.add(tcp_redir(port, 5000)), Err(redirect::AddError::Active)));
}

/// A listener whose `accept` fails for lack of descriptors is left alone for a moment and the
/// failure logged once; other failures leave it polled.
#[test]
fn a_listener_out_of_descriptors_backs_off() {
    let l = Arc::new(TcpListener::bind("127.0.0.1:0").expect("bind"));
    let mut listener = redirect::Listener::new(5000, redirect::Sock::Tcp(l));
    let t0 = Instant::now();
    let reset = std::io::Error::from(std::io::ErrorKind::ConnectionAborted);
    assert!(!listener.accept_failed(&reset, t0), "not a descriptor shortage: nothing to log");
    assert!(!listener.paused(t0));
    #[cfg(unix)]
    let full = std::io::Error::from_raw_os_error(24); // EMFILE
    #[cfg(windows)]
    let full = std::io::Error::from_raw_os_error(10024); // WSAEMFILE
    assert!(listener.accept_failed(&full, t0), "the first is logged");
    assert!(listener.paused(t0));
    assert!(!listener.paused(t0 + redirect::ACCEPT_BACKOFF), "polled again after the backoff");
    assert!(!listener.accept_failed(&full, t0 + redirect::ACCEPT_BACKOFF), "the same trouble isn't logged twice");
    assert!(listener.paused(t0 + redirect::ACCEPT_BACKOFF));
    listener.accepted();
    assert!(listener.accept_failed(&full, t0), "logged again after an accept worked");
}

/// A datagram client and a guest-started flow with the same ports: the guest's reply to each
/// goes to its own peer, because the client appears at another gateway port.
#[test]
fn a_udp_client_sharing_ports_with_a_guest_flow_gets_its_own_replies() {
    let redirects = Arc::new(redirect::Redirects::default());
    let mut n = nat(Config { redirects: Some(redirects.clone()), ..Config::default() });
    n.transmit(&arp_request(GW));
    let _ = next_frame(&mut n, Duration::from_secs(5), is_arp_reply).expect("ARP reply");
    let port = UdpSocket::bind("127.0.0.1:0").expect("bind").local_addr().expect("addr").port();
    redirects.add(sim_core::redir::Redir { proto: sim_core::redir::Proto::Udp, host_port: port, guest_port: 5353 }).expect("add");
    let client = UdpSocket::bind("127.0.0.1:0").expect("bind");
    client.set_read_timeout(Some(Duration::from_secs(5))).expect("timeout");
    let c = client.local_addr().expect("addr").port();
    // The guest's own flow: from its port 5353 to the gateway at the client's port, which the
    // host's loopback delivers to the client's socket.
    let (guest, shared) = (SocketAddrV4::new(GUEST, 5353), SocketAddrV4::new(GW, c));
    n.transmit(&udp_frame(guest, shared, b"own"));
    let mut b = [0u8; 16];
    let (len, _) = client.recv_from(&mut b).expect("the guest's own datagram");
    assert_eq!(&b[..len], b"own");
    // The client writes to the redirection: it must not appear at the shared address.
    client.send_to(b"ping", ("127.0.0.1", port)).expect("send");
    let f = next_frame(&mut n, Duration::from_secs(5), |f| matches!(packet::parse(f), Frame::Udp { payload: b"ping", .. }))
        .expect("to the guest");
    let Frame::Udp { src, dst, .. } = packet::parse(&f) else { unreachable!() };
    assert_eq!(dst, guest);
    assert_ne!(src, shared, "not the guest flow's own address");
    assert_eq!(*src.ip(), GW);
    // A second datagram from the client keeps the address.
    client.send_to(b"again", ("127.0.0.1", port)).expect("send");
    let f = next_frame(&mut n, Duration::from_secs(5), |f| matches!(packet::parse(f), Frame::Udp { payload: b"again", .. }))
        .expect("to the guest");
    assert!(matches!(packet::parse(&f), Frame::Udp { src: s, .. } if s == src));
    // The reply to that address reaches the client from the redirection's port.
    n.transmit(&udp_frame(guest, src, b"pong"));
    let (len, at) = client.recv_from(&mut b).expect("the guest's reply");
    assert_eq!(&b[..len], b"pong");
    assert_eq!(at, SocketAddr::from(([127, 0, 0, 1], port)));
}

/// A protocol and host port redirected once only (TCP and UDP apart); a host port in use is
/// refused at once.
#[test]
fn a_redirect_is_refused_when_active_or_in_use() {
    let redirects = Arc::new(redirect::Redirects::default());
    let _nat = nat(Config { redirects: Some(redirects.clone()), ..Config::default() });
    let port = free_port();
    redirects.add(tcp_redir(port, 5000)).expect("add");
    assert!(matches!(redirects.add(tcp_redir(port, 6000)), Err(redirect::AddError::Active)));
    let held = TcpListener::bind("127.0.0.1:0").expect("bind");
    let busy = held.local_addr().expect("addr").port();
    assert!(matches!(redirects.add(tcp_redir(busy, 5000)), Err(redirect::AddError::Bind(_))));
    let udp = sim_core::redir::Redir { proto: sim_core::redir::Proto::Udp, host_port: port, guest_port: 53 };
    redirects.add(udp).expect("UDP on the same port number");
    assert!(matches!(redirects.add(udp), Err(redirect::AddError::Active)));
    let held = UdpSocket::bind("127.0.0.1:0").expect("bind");
    let busy = held.local_addr().expect("addr").port();
    let udp_busy = sim_core::redir::Redir { proto: sim_core::redir::Proto::Udp, host_port: busy, guest_port: 53 };
    assert!(matches!(redirects.add(udp_busy), Err(redirect::AddError::Bind(_))));
    assert_eq!(redirects.list(), vec![tcp_redir(port, 5000), udp]);
}

/// `redir add udp:...`: a host client's datagram reaches the guest's port from the gateway at
/// the client's port; the guest's reply to that address reaches the client from the host port;
/// after `redir del` the host port takes nothing more.
#[test]
fn a_udp_redirection_carries_datagrams_both_ways_until_deleted() {
    let redirects = Arc::new(redirect::Redirects::default());
    let mut n = nat(Config { redirects: Some(redirects.clone()), ..Config::default() });
    n.transmit(&arp_request(GW)); // the NAT learns the guest's MAC
    let _ = next_frame(&mut n, Duration::from_secs(5), is_arp_reply).expect("ARP reply");
    let port = UdpSocket::bind("127.0.0.1:0").expect("bind").local_addr().expect("addr").port();
    let rule = sim_core::redir::Redir { proto: sim_core::redir::Proto::Udp, host_port: port, guest_port: 5353 };
    redirects.add(rule).expect("add");
    let client = UdpSocket::bind("127.0.0.1:0").expect("bind");
    client.set_read_timeout(Some(Duration::from_secs(5))).expect("timeout");
    let client_port = client.local_addr().expect("addr").port();
    client.send_to(b"ping", ("127.0.0.1", port)).expect("send");
    let f = next_frame(&mut n, Duration::from_secs(5), |f| matches!(packet::parse(f), Frame::Udp { .. })).expect("to the guest");
    let (from, to) = (SocketAddrV4::new(GW, client_port), SocketAddrV4::new(GUEST, 5353));
    assert_eq!(packet::parse(&f), Frame::Udp { src: from, dst: to, payload: b"ping" });
    let (_, l4) = ip_of(&f);
    assert!(udp_checksum_ok(GW, GUEST, l4), "UDP checksum");

    n.transmit(&udp_frame(to, from, b"pong"));
    let mut b = [0u8; 16];
    let (len, at) = client.recv_from(&mut b).expect("the guest's reply");
    assert_eq!(&b[..len], b"pong");
    assert_eq!(at, SocketAddr::from(([127, 0, 0, 1], port)), "from the redirection's host port");

    assert!(redirects.del(sim_core::redir::Proto::Udp, port));
    let start = Instant::now();
    while UdpSocket::bind(("127.0.0.1", port)).is_err() {
        deadline("the host port closes", start);
    }
}

/// A short, unique directory for a Unix socket (paths are capped near 100 bytes).
#[cfg(unix)]
fn sdk_dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("sdk-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("dir");
    d
}

/// The SDK channel's address, 10.0.2.2:41000, reaches the configured Unix socket: bytes go both
/// ways, then the guest's FIN reaches the host and the host's FIN reaches the guest.
#[cfg(unix)]
#[test]
fn sdk_connection_reaches_the_unix_socket_both_ways_then_fin() {
    use std::os::unix::net::UnixListener;
    let dir = sdk_dir("both");
    let path = dir.join("sdk.sock");
    let listener = UnixListener::bind(&path).expect("bind");
    let server = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().expect("accept");
        let mut got = Vec::new();
        s.read_to_end(&mut got).expect("read to the guest's FIN");
        s.write_all(b"pong").expect("write");
        got
    });
    let mut g = Guest::new(Config { sdk_socket: Some(path), ..Config::default() });
    let h = g.connect(super::SDK_PORT, 49300);
    g.until("established", |g| g.sock(h).state() == tcp::State::Established);
    g.until("sent", |g| g.sock(h).can_send());
    g.sock(h).send_slice(b"ping").expect("send");
    g.until("flushed", |g| g.sock(h).send_queue() == 0);
    g.sock(h).close();
    let mut got = Vec::new();
    g.until("the reply and the host's FIN", |g| {
        let s = g.sock(h);
        while s.can_recv() {
            s.recv(|b| {
                got.extend_from_slice(b);
                (b.len(), ())
            })
            .expect("recv");
        }
        matches!(s.state(), tcp::State::TimeWait | tcp::State::Closed)
    });
    assert_eq!(server.join().expect("server"), b"ping");
    assert_eq!(got, b"pong");
    let _ = std::fs::remove_dir_all(dir);
}

/// With nothing at the socket's path, the guest gets RST, as for a closed host port.
#[cfg(unix)]
#[test]
fn sdk_connection_with_no_listener_is_reset() {
    let dir = sdk_dir("none");
    let mut g = Guest::new(Config { sdk_socket: Some(dir.join("sdk.sock")), ..Config::default() });
    let h = g.connect(super::SDK_PORT, 49301);
    g.until("RST", |g| g.sock(h).state() == tcp::State::Closed);
    let _ = std::fs::remove_dir_all(dir);
}

/// Only port 41000 is special: 10.0.2.2:41001 is still the host's loopback, even with a socket set.
#[cfg(unix)]
#[test]
fn sdk_adjacent_port_still_reaches_the_host_loopback() {
    let dir = sdk_dir("next");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    assert_ne!(port, super::SDK_PORT);
    let server = std::thread::spawn(move || {
        let (mut s, peer) = listener.accept().expect("accept");
        s.write_all(b"tcp").expect("write");
        peer
    });
    let mut g = Guest::new(Config { sdk_socket: Some(dir.join("sdk.sock")), ..Config::default() });
    let h = g.connect(port, 49302);
    g.until("established", |g| g.sock(h).state() == tcp::State::Established);
    let mut got = Vec::new();
    g.until("data", |g| {
        let s = g.sock(h);
        while s.can_recv() {
            s.recv(|b| {
                got.extend_from_slice(b);
                (b.len(), ())
            })
            .expect("recv");
        }
        got.len() >= 3
    });
    assert!(server.join().expect("server").ip().is_loopback());
    let _ = std::fs::remove_dir_all(dir);
}
