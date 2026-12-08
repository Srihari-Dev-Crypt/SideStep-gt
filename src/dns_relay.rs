use crate::config::list_physical_interfaces;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const LOOPBACK_CANDIDATES: [Ipv4Addr; 3] = [
    Ipv4Addr::new(127, 0, 53, 1),
    Ipv4Addr::new(127, 0, 53, 2),
    Ipv4Addr::new(127, 0, 0, 53),
];

const UPSTREAM_TCP_DNS: [&str; 3] = ["1.1.1.1:53", "8.8.8.8:53", "9.9.9.9:53"];
const UPSTREAM_UDP_FALLBACK: [&str; 2] = ["9.9.9.9:53", "1.1.1.1:53"];
const MAX_CONCURRENT_QUERIES: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DnsBackup {
    pub interface_name: String,
    pub was_dhcp: bool,
    pub previous_servers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    qname_lower: String,
    qtype: u16,
    qclass: u16,
}

#[derive(Debug, Clone)]
struct CacheEntry {
    packet: Vec<u8>,
    expires_at: Instant,
}

pub struct DnsShieldHandle {
    stop_flag: Arc<AtomicBool>,
    udp_thread: Option<JoinHandle<()>>,
    tcp_thread: Option<JoinHandle<()>>,
    listen_ip: Ipv4Addr,
    backup_path: Option<PathBuf>,
}

impl DnsShieldHandle {
    pub fn listen_ip(&self) -> Ipv4Addr {
        self.listen_ip
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        // Nudge listeners so they wake immediately if blocking.
        let _ = TcpStream::connect_timeout(
            &SocketAddr::new(IpAddr::V4(self.listen_ip), 53),
            Duration::from_millis(80),
        );
        if let Ok(sock) = UdpSocket::bind("127.0.0.1:0") {
            let _ = sock.send_to(&[0u8; 2], SocketAddr::new(IpAddr::V4(self.listen_ip), 53));
        }
        if let Some(h) = self.udp_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.tcp_thread.take() {
            let _ = h.join();
        }
        if let Some(bak_path) = self.backup_path.take() {
            let _ = restore_from_backup_file(&bak_path);
        }
    }
}

impl Drop for DnsShieldHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn dns_backup_path(data_dir: &Path) -> PathBuf {
    data_dir.join("dns_backup.json")
}

/// Restores interface DNS settings if an earlier process terminated unexpectedly
/// while the local DNS Shield was active.
pub fn recover_stale_dns_backup(data_dir: &Path) {
    let bak = dns_backup_path(data_dir);
    if bak.exists() {
        let _ = restore_from_backup_file(&bak);
    }
}

/// Checks whether the active interface's UDP DNS appears dead or severely
/// degraded (such as campus firewalls dropping UDP port 53 or dead DHCP DNS),
/// in which case Sidestep-GT's local TCP-53 DNS Shield prevents `VAL 29`.
pub fn ensure_dns_shield_if_needed(
    active: &mut Option<DnsShieldHandle>,
    data_dir: &Path,
) -> Result<Option<String>, String> {
    if active.is_some() {
        return Ok(None);
    }

    let iface = detect_active_interface_name()
        .ok_or_else(|| "No active network interface found for DNS check".to_string())?;
    let (was_dhcp, current_servers) = query_interface_dns(&iface);

    if is_loopback_dns_list(&current_servers) {
        // Recover stale loopback entry first if the relay isn't running.
        recover_stale_dns_backup(data_dir);
    }

    let probe_server = current_servers
        .first()
        .and_then(|s| s.parse::<Ipv4Addr>().ok())
        .filter(|ip| !is_loopback_ip(*ip));

    let udp_healthy = match probe_server {
        Some(dns_ip) => probe_udp_dns_health(dns_ip),
        None => false,
    };

    if udp_healthy {
        return Ok(None);
    }

    let bak_path = dns_backup_path(data_dir);
    let (_, orig_servers) = query_interface_dns(&iface);
    if !bak_path.exists() && !is_loopback_dns_list(&orig_servers) {
        let backup = DnsBackup {
            interface_name: iface.clone(),
            was_dhcp,
            previous_servers: orig_servers,
        };
        save_backup(&bak_path, &backup)?;
    }

    let relay = start_relay_only(Some(bak_path.clone()))?;
    let listen_ip = relay.listen_ip();
    if let Err(err) = apply_interface_dns(&iface, listen_ip) {
        let mut r = relay;
        r.stop();
        return Err(err);
    }
    flush_windows_dns_cache();
    *active = Some(relay);
    Ok(Some(format!(
        "DNS Shield active on {listen_ip}:53 (TCP-53 race; replaced degraded UDP DNS on {iface})"
    )))
}

fn is_loopback_ip(ip: Ipv4Addr) -> bool {
    ip.octets()[0] == 127
}

fn is_loopback_dns_list(servers: &[String]) -> bool {
    servers.iter().any(|s| {
        s.parse::<Ipv4Addr>()
            .map(is_loopback_ip)
            .unwrap_or(false)
    })
}

fn probe_udp_dns_health(server: Ipv4Addr) -> bool {
    // Require two uncached-style Riot domain checks under 700ms each so partial
    // UDP:53 packet drops (common on KIIT Wi-Fi) reliably trigger the TCP-53 shield.
    let timeout = Duration::from_millis(700);
    let addr = SocketAddr::new(IpAddr::V4(server), 53);
    for (idx, host) in ["shared.ap.a.pvp.net", "jp1.chat.si.riotgames.com"]
        .iter()
        .enumerate()
    {
        let query = build_dns_a_query(0x5100 + idx as u16, host);
        if send_udp_dns_query(addr, &query, timeout).is_none() {
            return false;
        }
    }
    true
}

pub fn start_relay_only(backup_path: Option<PathBuf>) -> Result<DnsShieldHandle, String> {
    let mut bound = None;
    let mut last_err = String::new();
    for ip in LOOPBACK_CANDIDATES {
        let addr = SocketAddr::new(IpAddr::V4(ip), 53);
        match (UdpSocket::bind(addr), TcpListener::bind(addr)) {
            (Ok(udp), Ok(tcp)) => {
                bound = Some((ip, udp, tcp));
                break;
            }
            (Err(e), _) => last_err = format!("UDP bind {addr} failed: {e}"),
            (_, Err(e)) => last_err = format!("TCP bind {addr} failed: {e}"),
        }
    }

    let (listen_ip, udp_sock, tcp_listener) =
        bound.ok_or_else(|| format!("Failed to bind local DNS Shield socket: {last_err}"))?;

    let _ = udp_sock.set_read_timeout(Some(Duration::from_millis(250)));
    let _ = tcp_listener.set_nonblocking(true);

    let stop_flag = Arc::new(AtomicBool::new(false));
    let cache: Arc<RwLock<HashMap<CacheKey, CacheEntry>>> = Arc::new(RwLock::new(HashMap::new()));
    let in_flight = Arc::new(AtomicUsize::new(0));

    let udp_stop = Arc::clone(&stop_flag);
    let udp_cache = Arc::clone(&cache);
    let udp_flight = Arc::clone(&in_flight);
    let udp_sock_arc = Arc::new(udp_sock);
    let udp_sock_worker = Arc::clone(&udp_sock_arc);
    let udp_thread = thread::spawn(move || {
        let mut buf = [0u8; 2048];
        while !udp_stop.load(Ordering::Relaxed) {
            match udp_sock_arc.recv_from(&mut buf) {
                Ok((n, peer)) => {
                    if udp_stop.load(Ordering::Relaxed) || n < 12 {
                        continue;
                    }
                    let req = buf[..n].to_vec();
                    if udp_flight.load(Ordering::Relaxed) >= MAX_CONCURRENT_QUERIES {
                        if let Some(fail) = build_servfail_response(&req) {
                            let _ = udp_sock_worker.send_to(&fail, peer);
                        }
                        continue;
                    }
                    udp_flight.fetch_add(1, Ordering::Relaxed);
                    let c = Arc::clone(&udp_cache);
                    let s = Arc::clone(&udp_sock_worker);
                    let fl = Arc::clone(&udp_flight);
                    thread::spawn(move || {
                        let resp = resolve_packet_cached(&req, &c);
                        let _ = s.send_to(&resp, peer);
                        fl.fetch_sub(1, Ordering::Relaxed);
                    });
                }
                Err(_) => continue,
            }
        }
    });

    let tcp_stop = Arc::clone(&stop_flag);
    let tcp_cache = Arc::clone(&cache);
    let tcp_flight = Arc::clone(&in_flight);
    let tcp_thread = thread::spawn(move || {
        while !tcp_stop.load(Ordering::Relaxed) {
            match tcp_listener.accept() {
                Ok((mut stream, _)) => {
                    if tcp_stop.load(Ordering::Relaxed) {
                        break;
                    }
                    if tcp_flight.load(Ordering::Relaxed) >= MAX_CONCURRENT_QUERIES {
                        continue;
                    }
                    tcp_flight.fetch_add(1, Ordering::Relaxed);
                    let c = Arc::clone(&tcp_cache);
                    let fl = Arc::clone(&tcp_flight);
                    thread::spawn(move || {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
                        if let Some(req) = read_tcp_dns_frame(&mut stream) {
                            let resp = resolve_packet_cached(&req, &c);
                            let _ = write_tcp_dns_frame(&mut stream, &resp);
                        }
                        fl.fetch_sub(1, Ordering::Relaxed);
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(40));
                }
                Err(_) => {
                    thread::sleep(Duration::from_millis(50));
                }
            }
        }
    });

    Ok(DnsShieldHandle {
        stop_flag,
        udp_thread: Some(udp_thread),
        tcp_thread: Some(tcp_thread),
        listen_ip,
        backup_path,
    })
}

fn resolve_packet_cached(req: &[u8], cache: &RwLock<HashMap<CacheKey, CacheEntry>>) -> Vec<u8> {
    let key = parse_cache_key(req);
    if let Some(ref k) = key {
        if let Ok(guard) = cache.read() {
            if let Some(entry) = guard.get(k) {
                if Instant::now() < entry.expires_at && entry.packet.len() >= 12 {
                    let mut out = entry.packet.clone();
                    out[0] = req[0];
                    out[1] = req[1];
                    return out;
                }
            }
        }
    }

    if let Some(resp) = race_upstream_dns(req) {
        if let Some(k) = key {
            if let Some(ttl) = cache_ttl_for_response(&resp) {
                if let Ok(mut guard) = cache.write() {
                    if guard.len() > 2048 {
                        let now = Instant::now();
                        guard.retain(|_, v| v.expires_at > now);
                    }
                    guard.insert(
                        k,
                        CacheEntry {
                            packet: resp.clone(),
                            expires_at: Instant::now() + ttl,
                        },
                    );
                }
            }
        }
        return resp;
    }

    build_servfail_response(req).unwrap_or_else(|| req.to_vec())
}

fn cache_ttl_for_response(resp: &[u8]) -> Option<Duration> {
    if resp.len() < 12 {
        return None;
    }
    let is_resp = (resp[2] & 0x80) != 0;
    let rcode = resp[3] & 0x0F;
    let ancount = u16::from_be_bytes([resp[6], resp[7]]);
    if !is_resp {
        return None;
    }
    if rcode == 0 {
        if ancount > 0 {
            Some(Duration::from_secs(120))
        } else {
            // Negative / NODATA (common for AAAA queries on IPv4-only hosts)
            Some(Duration::from_secs(60))
        }
    } else if rcode == 3 {
        // NXDOMAIN
        Some(Duration::from_secs(20))
    } else {
        None
    }
}

fn race_upstream_dns(req: &[u8]) -> Option<Vec<u8>> {
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let total_deadline = Instant::now() + Duration::from_millis(3200);

    // Phase 1: primary fast TCP-53 resolver (1.1.1.1:53).
    spawn_tcp_upstream(req.to_vec(), UPSTREAM_TCP_DNS[0], tx.clone());
    if let Ok(resp) = rx.recv_timeout(Duration::from_millis(180)) {
        return Some(resp);
    }

    // Phase 2: hedge secondary TCP-53 resolvers (8.8.8.8:53 & 9.9.9.9:53).
    spawn_tcp_upstream(req.to_vec(), UPSTREAM_TCP_DNS[1], tx.clone());
    if let Ok(resp) = rx.recv_timeout(Duration::from_millis(180)) {
        return Some(resp);
    }

    spawn_tcp_upstream(req.to_vec(), UPSTREAM_TCP_DNS[2], tx.clone());
    if let Ok(resp) = rx.recv_timeout(Duration::from_millis(250)) {
        return Some(resp);
    }

    // Phase 3: UDP-53 fallback if a network blocks TCP:53.
    for udp_ep in UPSTREAM_UDP_FALLBACK {
        let q = req.to_vec();
        let t = tx.clone();
        thread::spawn(move || {
            if let Ok(addr) = udp_ep.parse::<SocketAddr>() {
                if let Some(resp) = send_udp_dns_query(addr, &q, Duration::from_millis(1500)) {
                    let _ = t.send(resp);
                }
            }
        });
    }

    let remaining = total_deadline.saturating_duration_since(Instant::now());
    rx.recv_timeout(remaining).ok()
}

fn spawn_tcp_upstream(req: Vec<u8>, target: &'static str, tx: mpsc::Sender<Vec<u8>>) {
    thread::spawn(move || {
        if let Some(resp) = send_tcp_dns_query(target, &req, Duration::from_millis(2200)) {
            let _ = tx.send(resp);
        }
    });
}

fn send_tcp_dns_query(target: &str, req: &[u8], timeout: Duration) -> Option<Vec<u8>> {
    let addr: SocketAddr = target.parse().ok()?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout).ok()?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    write_tcp_dns_frame(&mut stream, req).ok()?;
    let resp = read_tcp_dns_frame(&mut stream)?;
    if resp.len() >= 12 && resp[0] == req[0] && resp[1] == req[1] {
        Some(resp)
    } else {
        None
    }
}

fn send_udp_dns_query(addr: SocketAddr, req: &[u8], timeout: Duration) -> Option<Vec<u8>> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    let _ = sock.set_read_timeout(Some(timeout));
    let _ = sock.set_write_timeout(Some(timeout));
    sock.send_to(req, addr).ok()?;
    let mut buf = [0u8; 2048];
    let (n, _) = sock.recv_from(&mut buf).ok()?;
    if n >= 12 && buf[0] == req[0] && buf[1] == req[1] {
        Some(buf[..n].to_vec())
    } else {
        None
    }
}

fn read_tcp_dns_frame(stream: &mut TcpStream) -> Option<Vec<u8>> {
    let mut len_buf = [0u8; 2];
    stream.read_exact(&mut len_buf).ok()?;
    let len = u16::from_be_bytes(len_buf) as usize;
    if !(12..=4096).contains(&len) {
        return None;
    }
    let mut msg = vec![0u8; len];
    stream.read_exact(&mut msg).ok()?;
    Some(msg)
}

fn write_tcp_dns_frame(stream: &mut TcpStream, msg: &[u8]) -> std::io::Result<()> {
    let len = u16::try_from(msg.len())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "DNS message too large"))?;
    let mut framed = Vec::with_capacity(2 + msg.len());
    framed.extend_from_slice(&len.to_be_bytes());
    framed.extend_from_slice(msg);
    stream.write_all(&framed)
}

pub fn build_dns_a_query(tx_id: u16, host: &str) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(32 + host.len());
    pkt.extend_from_slice(&tx_id.to_be_bytes());
    pkt.extend_from_slice(&[0x01, 0x00]); // RD=1 standard query
    pkt.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
    pkt.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT
    pkt.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT
    pkt.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT
    for label in host.trim_end_matches('.').split('.') {
        let bytes = label.as_bytes();
        if bytes.is_empty() || bytes.len() > 63 {
            continue;
        }
        pkt.push(bytes.len() as u8);
        pkt.extend_from_slice(bytes);
    }
    pkt.push(0);
    pkt.extend_from_slice(&1u16.to_be_bytes()); // QTYPE A
    pkt.extend_from_slice(&1u16.to_be_bytes()); // QCLASS IN
    pkt
}

fn parse_cache_key(req: &[u8]) -> Option<CacheKey> {
    if req.len() < 17 {
        return None;
    }
    let qr_opcode = req[2] & 0xF8;
    if qr_opcode != 0 {
        return None;
    }
    let qdcount = u16::from_be_bytes([req[4], req[5]]);
    if qdcount != 1 {
        return None;
    }

    let mut pos = 12usize;
    let mut labels = Vec::new();
    loop {
        if pos >= req.len() {
            return None;
        }
        let len = req[pos] as usize;
        pos += 1;
        if len == 0 {
            break;
        }
        if len > 63 || pos + len > req.len() {
            return None;
        }
        let label = std::str::from_utf8(&req[pos..pos + len]).ok()?;
        labels.push(label.to_ascii_lowercase());
        pos += len;
    }

    if pos + 4 > req.len() {
        return None;
    }
    let qtype = u16::from_be_bytes([req[pos], req[pos + 1]]);
    let qclass = u16::from_be_bytes([req[pos + 2], req[pos + 3]]);
    Some(CacheKey {
        qname_lower: labels.join("."),
        qtype,
        qclass,
    })
}

fn build_servfail_response(req: &[u8]) -> Option<Vec<u8>> {
    if req.len() < 12 {
        return None;
    }
    let mut out = req.to_vec();
    out[2] = (out[2] & 0x79) | 0x80; // QR=1, keep RD/opcode
    out[3] = 0x82; // RA=1, RCODE=2 (SERVFAIL)
    out[6..12].fill(0);
    // Keep question section if present, drop additional EDNS/records by leaving header minimal?
    // Keeping only question + 12-byte header when QDCOUNT==1 avoids stale ARCOUNT mismatch.
    let qdcount = u16::from_be_bytes([out[4], out[5]]);
    if qdcount == 1 {
        let mut pos = 12usize;
        while pos < out.len() {
            let l = out[pos] as usize;
            pos += 1;
            if l == 0 {
                if pos + 4 <= out.len() {
                    out.truncate(pos + 4);
                }
                break;
            }
            pos = pos.saturating_add(l);
        }
    } else {
        out[4..6].fill(0);
        out.truncate(12);
    }
    Some(out)
}

fn detect_active_interface_name() -> Option<String> {
    #[cfg(windows)]
    {
        if let Some(best_idx) = best_ipv4_route_ifindex() {
            if let Some(name) = interface_name_for_index(best_idx) {
                return Some(name);
            }
        }
    }
    list_physical_interfaces().into_iter().next()
}

#[cfg(windows)]
fn best_ipv4_route_ifindex() -> Option<u32> {
    use windows_sys::Win32::NetworkManagement::IpHelper::GetBestInterface;
    let mut idx: u32 = 0;
    // 1.1.1.1 in network byte order
    let dest = u32::from_be_bytes([1, 1, 1, 1]);
    let rc = unsafe { GetBestInterface(dest, &mut idx) };
    if rc == 0 && idx != 0 {
        Some(idx)
    } else {
        None
    }
}

#[cfg(windows)]
fn interface_name_for_index(target_idx: u32) -> Option<String> {
    let out = std::process::Command::new("netsh")
        .args(["interface", "ipv4", "show", "interfaces"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    parse_interface_name_for_index(&text, target_idx)
}

fn parse_interface_name_for_index(netsh_output: &str, target_idx: u32) -> Option<String> {
    for line in netsh_output.lines() {
        let trimmed = line.trim();
        let mut cols = trimmed.split_whitespace();
        let Some(idx_str) = cols.next() else {
            continue;
        };
        let Ok(idx) = idx_str.parse::<u32>() else {
            continue;
        };
        if idx != target_idx {
            continue;
        }
        // Columns: Idx | Met | MTU | State | Name...
        let _met = cols.next()?;
        let _mtu = cols.next()?;
        let state = cols.next()?;
        if !state.eq_ignore_ascii_case("connected") {
            continue;
        }
        if let Some(state_pos) = trimmed.find(state) {
            let name = trimmed[state_pos + state.len()..].trim();
            if !name.is_empty() && !name.starts_with("SidestepGT") {
                return Some(name.to_string());
            }
        }
    }
    None
}

fn query_interface_dns(iface_name: &str) -> (bool, Vec<String>) {
    #[cfg(windows)]
    {
        let arg = format!("name={iface_name}");
        if let Ok(out) = std::process::Command::new("netsh")
            .args(["interface", "ipv4", "show", "dnsservers", &arg])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            return parse_netsh_dnsservers(&text);
        }
    }
    let _ = iface_name;
    (true, Vec::new())
}

fn parse_netsh_dnsservers(text: &str) -> (bool, Vec<String>) {
    let mut was_dhcp = true;
    let mut servers = Vec::new();
    let mut reading_dns = false;

    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("dns servers configured through dhcp") {
            was_dhcp = true;
            reading_dns = true;
        } else if lower.contains("statically configured dns servers") {
            was_dhcp = false;
            reading_dns = true;
        } else if lower.contains("register with which suffix") {
            reading_dns = false;
        }

        if reading_dns {
            let candidate = line
                .split_once(':')
                .map(|(_, rhs)| rhs)
                .unwrap_or(line)
                .trim();
            if candidate.parse::<Ipv4Addr>().is_ok() {
                servers.push(candidate.to_string());
            }
        }
    }

    (was_dhcp, servers)
}

fn apply_interface_dns(iface_name: &str, listen_ip: Ipv4Addr) -> Result<(), String> {
    #[cfg(windows)]
    {
        let name_arg = format!("name={iface_name}");
        let ip_str = listen_ip.to_string();
        let out = std::process::Command::new("netsh")
            .args([
                "interface",
                "ipv4",
                "set",
                "dnsservers",
                &name_arg,
                "static",
                &ip_str,
                "primary",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("Failed to set local DNS server: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "netsh set dnsservers failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }

        // Fallback secondary DNS in case the process is killed abruptly.
        let _ = std::process::Command::new("netsh")
            .args([
                "interface",
                "ipv4",
                "add",
                "dnsservers",
                &name_arg,
                "9.9.9.9",
                "index=2",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
    #[cfg(not(windows))]
    {
        let _ = (iface_name, listen_ip);
    }
    Ok(())
}

fn restore_from_backup_file(bak_path: &Path) -> Result<(), String> {
    if !bak_path.exists() {
        return Ok(());
    }
    let raw = fs::read_to_string(bak_path)
        .map_err(|e| format!("Failed to read {}: {e}", bak_path.display()))?;
    let backup: DnsBackup = serde_json::from_str(&raw)
        .map_err(|e| format!("Failed to parse {}: {e}", bak_path.display()))?;

    #[cfg(windows)]
    {
        let name_arg = format!("name={}", backup.interface_name);
        if backup.was_dhcp || backup.previous_servers.is_empty() {
            let _ = std::process::Command::new("netsh")
                .args([
                    "interface",
                    "ipv4",
                    "set",
                    "dnsservers",
                    &name_arg,
                    "source=dhcp",
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
        } else {
            let _ = std::process::Command::new("netsh")
                .args([
                    "interface",
                    "ipv4",
                    "set",
                    "dnsservers",
                    &name_arg,
                    "static",
                    &backup.previous_servers[0],
                    "primary",
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .output();
            for (idx, srv) in backup.previous_servers.iter().skip(1).enumerate() {
                let index_arg = format!("index={}", idx + 2);
                let _ = std::process::Command::new("netsh")
                    .args([
                        "interface",
                        "ipv4",
                        "add",
                        "dnsservers",
                        &name_arg,
                        srv,
                        &index_arg,
                    ])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output();
            }
        }
        flush_windows_dns_cache();
    }

    let _ = fs::remove_file(bak_path);
    Ok(())
}

fn flush_windows_dns_cache() {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("ipconfig")
            .arg("/flushdns")
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
}

fn save_backup(path: &Path, backup: &DnsBackup) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(backup)
        .map_err(|e| format!("Failed to serialize DNS backup: {e}"))?;
    fs::write(path, text).map_err(|e| format!("Failed to write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dns_query_cache_key_case_insensitively() {
        let q = build_dns_a_query(0x1234, "Shared.AP.A.PvP.Net");
        let k = parse_cache_key(&q).expect("cache key");
        assert_eq!(k.qname_lower, "shared.ap.a.pvp.net");
        assert_eq!(k.qtype, 1);
        assert_eq!(k.qclass, 1);
    }

    #[test]
    fn parses_netsh_dhcp_and_static_dns_outputs() {
        let dhcp_sample = "\
Configuration for interface \"Wi-Fi\"
    DNS servers configured through DHCP:  192.168.250.4
                                          8.8.8.8
    Register with which suffix:           Primary only
";
        let (was_dhcp, servers) = parse_netsh_dnsservers(dhcp_sample);
        assert!(was_dhcp);
        assert_eq!(servers, vec!["192.168.250.4", "8.8.8.8"]);

        let static_sample = "\
Configuration for interface \"Wi-Fi\"
    Statically Configured DNS Servers:    127.0.53.1
                                          9.9.9.9
    Register with which suffix:           Primary only
";
        let (was_dhcp2, servers2) = parse_netsh_dnsservers(static_sample);
        assert!(!was_dhcp2);
        assert_eq!(servers2, vec!["127.0.53.1", "9.9.9.9"]);
    }

    #[test]
    fn parses_interface_name_from_netsh_table() {
        let table = "\
Idx     Met         MTU          State                Name
---  ----------  ----------  ------------  ---------------------------
  1          75  4294967295  connected     Loopback Pseudo-Interface 1
  4          45        1500  connected     Wi-Fi
";
        assert_eq!(
            parse_interface_name_for_index(table, 4),
            Some("Wi-Fi".to_string())
        );
    }

    #[test]
    fn builds_valid_servfail_from_query() {
        let q = build_dns_a_query(0xABCD, "shared.ap.a.pvp.net");
        let resp = build_servfail_response(&q).unwrap();
        assert_eq!(&resp[0..2], &[0xAB, 0xCD]);
        assert_ne!(resp[2] & 0x80, 0);
        assert_eq!(resp[3] & 0x0F, 2);
    }

    #[test]
    fn dns_backup_roundtrip_json() {
        let dir = std::env::temp_dir().join(format!("sidestep_dns_bak_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dns_backup_path(&dir);
        let bak = DnsBackup {
            interface_name: "Wi-Fi".to_string(),
            was_dhcp: true,
            previous_servers: vec!["192.168.250.4".into(), "8.8.8.8".into()],
        };
        save_backup(&path, &bak).unwrap();
        let loaded: DnsBackup =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(loaded, bak);
        let _ = fs::remove_dir_all(&dir);
    }
}
