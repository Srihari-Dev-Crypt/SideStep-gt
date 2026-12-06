use super::{parse_host_port, resolve_first, ProbeOutcome};
use std::net::UdpSocket;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;

pub fn build_stun_binding_request(tx_id: [u8; 12]) -> [u8; 20] {
    let mut buf = [0u8; 20];
    buf[0..2].copy_from_slice(&0x0001u16.to_be_bytes()); // Binding Request
    buf[2..4].copy_from_slice(&0x0000u16.to_be_bytes()); // Length 0
    buf[4..8].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
    buf[8..20].copy_from_slice(&tx_id);
    buf
}

pub fn is_valid_stun_response(buf: &[u8], expected_tx_id: &[u8; 12]) -> bool {
    buf.len() >= 20
        && buf[0..2] == 0x0101u16.to_be_bytes()
        && buf[4..8] == STUN_MAGIC_COOKIE.to_be_bytes()
        && &buf[8..20] == expected_tx_id
}

pub fn probe_stun(target: &str, timeout: Duration) -> ProbeOutcome {
    let (host, port) = match parse_host_port(target, 19302) {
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
    let _ = sock.set_write_timeout(Some(timeout));

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(42);
    let mut tx_id = [0u8; 12];
    tx_id[0..8].copy_from_slice(&(nanos as u64).to_be_bytes());
    tx_id[8..12].copy_from_slice(&((nanos >> 64) as u32).to_be_bytes());

    let req = build_stun_binding_request(tx_id);
    if sock.send_to(&req, addr).is_err() {
        return ProbeOutcome::PortOrIpBlocked;
    }

    let mut resp = [0u8; 256];
    match sock.recv_from(&mut resp) {
        Ok((n, _)) if is_valid_stun_response(&resp[..n], &tx_id) => ProbeOutcome::Passed,
        _ => ProbeOutcome::PortOrIpBlocked,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn stun_probe_roundtrip() {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let mut req = [0u8; 64];
            let (n, peer) = server.recv_from(&mut req).unwrap();
            assert_eq!(n, 20);
            let mut resp = [0u8; 20];
            resp[0..2].copy_from_slice(&0x0101u16.to_be_bytes());
            resp[4..20].copy_from_slice(&req[4..20]);
            server.send_to(&resp, peer).unwrap();
        });

        let out = probe_stun(&addr.to_string(), Duration::from_secs(2));
        assert_eq!(out, ProbeOutcome::Passed);
        handle.join().unwrap();
    }
}
