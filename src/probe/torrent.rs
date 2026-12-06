use super::{parse_host_port, resolve_first, ProbeOutcome};
use std::net::UdpSocket;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const BEP15_MAGIC: u64 = 0x0000_0417_2710_1980;
const DHT_PING_QUERY: &[u8] = b"d1:ad2:id20:SidestepGTProbe00001e1:q4:ping1:t2:aa1:y1:qe";

pub fn build_udp_tracker_connect(tx_id: u32) -> [u8; 16] {
    let mut buf = [0u8; 16];
    buf[0..8].copy_from_slice(&BEP15_MAGIC.to_be_bytes());
    buf[8..12].copy_from_slice(&0u32.to_be_bytes()); // action = connect (0)
    buf[12..16].copy_from_slice(&tx_id.to_be_bytes());
    buf
}

pub fn is_valid_udp_tracker_connect_reply(buf: &[u8], expected_tx_id: u32) -> bool {
    buf.len() >= 16
        && buf[0..4] == 0u32.to_be_bytes()
        && buf[4..8] == expected_tx_id.to_be_bytes()
}

pub fn is_valid_dht_pong(buf: &[u8]) -> bool {
    buf.starts_with(b"d")
        && buf.windows(b"1:t2:aa".len()).any(|w| w == b"1:t2:aa")
        && buf.windows(b"1:y1:r".len()).any(|w| w == b"1:y1:r")
}

pub fn probe_udp_tracker(target: &str, timeout: Duration) -> ProbeOutcome {
    let (host, port) = match parse_host_port(target, 1337) {
        Ok(hp) => hp,
        Err(_) => return ProbeOutcome::PortOrIpBlocked,
    };
    let addr = match resolve_first(&host, port) {
        Ok(a) => a,
        Err(_) => return ProbeOutcome::PortOrIpBlocked,
    };
    let sock = match UdpSocket::bind("0.0.0.0:0") {
        Ok(s) => s,
        Err(_) => return ProbeOutcome::PortOrIpBlocked,
    };
    let _ = sock.set_read_timeout(Some(timeout));

    let tx_id = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| (d.as_nanos() & 0xffff_ffff) as u32)
        .unwrap_or(0x51de57e9);

    let req = build_udp_tracker_connect(tx_id);
    if sock.send_to(&req, addr).is_err() {
        return ProbeOutcome::PortOrIpBlocked;
    }

    let mut resp = [0u8; 64];
    match sock.recv_from(&mut resp) {
        Ok((n, _)) if is_valid_udp_tracker_connect_reply(&resp[..n], tx_id) => ProbeOutcome::Passed,
        _ => ProbeOutcome::PortOrIpBlocked,
    }
}

pub fn probe_dht(target: &str, timeout: Duration) -> ProbeOutcome {
    let (host, port) = match parse_host_port(target, 6881) {
        Ok(hp) => hp,
        Err(_) => return ProbeOutcome::PortOrIpBlocked,
    };
    let addr = match resolve_first(&host, port) {
        Ok(a) => a,
        Err(_) => return ProbeOutcome::PortOrIpBlocked,
    };
    let sock = match UdpSocket::bind("0.0.0.0:0") {
        Ok(s) => s,
        Err(_) => return ProbeOutcome::PortOrIpBlocked,
    };
    let _ = sock.set_read_timeout(Some(timeout));

    if sock.send_to(DHT_PING_QUERY, addr).is_err() {
        return ProbeOutcome::PortOrIpBlocked;
    }

    let mut resp = [0u8; 512];
    match sock.recv_from(&mut resp) {
        Ok((n, _)) if is_valid_dht_pong(&resp[..n]) => ProbeOutcome::Passed,
        _ => ProbeOutcome::PortOrIpBlocked,
    }
}

pub fn probe_torrent_targets(
    trackers: &[String],
    dht_nodes: &[String],
    timeout: Duration,
) -> ProbeOutcome {
    for t in trackers {
        if probe_udp_tracker(t, timeout) == ProbeOutcome::Passed {
            return ProbeOutcome::Passed;
        }
    }
    for d in dht_nodes {
        if probe_dht(d, timeout) == ProbeOutcome::Passed {
            return ProbeOutcome::Passed;
        }
    }
    ProbeOutcome::PortOrIpBlocked
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn udp_tracker_probe_roundtrip() {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let mut req = [0u8; 32];
            let (n, peer) = server.recv_from(&mut req).unwrap();
            assert_eq!(n, 16);
            let mut resp = [0u8; 16];
            resp[0..4].copy_from_slice(&0u32.to_be_bytes());
            resp[4..8].copy_from_slice(&req[12..16]);
            resp[8..16].copy_from_slice(&0x1122334455667788u64.to_be_bytes());
            server.send_to(&resp, peer).unwrap();
        });

        assert_eq!(
            probe_udp_tracker(&addr.to_string(), Duration::from_secs(2)),
            ProbeOutcome::Passed
        );
        handle.join().unwrap();
    }

    #[test]
    fn dht_ping_probe_roundtrip() {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let mut req = [0u8; 128];
            let (_, peer) = server.recv_from(&mut req).unwrap();
            server
                .send_to(b"d1:rd2:id20:01234567890123456789e1:t2:aa1:y1:re", peer)
                .unwrap();
        });

        assert_eq!(
            probe_dht(&addr.to_string(), Duration::from_secs(2)),
            ProbeOutcome::Passed
        );
        handle.join().unwrap();
    }
}
