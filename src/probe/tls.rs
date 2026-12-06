use super::{parse_host_port, resolve_first, ProbeOutcome};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Builds a standards-compliant TLS 1.2/1.3 ClientHello packet with the given SNI.
pub fn build_client_hello(sni: &str) -> Vec<u8> {
    let sni_bytes = sni.as_bytes();
    let sni_name_len = sni_bytes.len();

    // SNI extension: type(2) + ext_len(2) + list_len(2) + name_type(1) + name_len(2) + name
    let mut sni_ext = Vec::with_capacity(9 + sni_name_len);
    sni_ext.extend_from_slice(&0x0000u16.to_be_bytes());
    sni_ext.extend_from_slice(&((sni_name_len + 5) as u16).to_be_bytes());
    sni_ext.extend_from_slice(&((sni_name_len + 3) as u16).to_be_bytes());
    sni_ext.push(0x00); // host_name
    sni_ext.extend_from_slice(&(sni_name_len as u16).to_be_bytes());
    sni_ext.extend_from_slice(sni_bytes);

    // supported_groups (x25519, secp256r1)
    let groups_ext: &[u8] = &[0x00, 0x0a, 0x00, 0x06, 0x00, 0x04, 0x00, 0x1d, 0x00, 0x17];
    // ec_point_formats (uncompressed)
    let ec_fmt_ext: &[u8] = &[0x00, 0x0b, 0x00, 0x02, 0x01, 0x00];
    // signature_algorithms
    let sig_alg_ext: &[u8] = &[
        0x00, 0x0d, 0x00, 0x0c, 0x00, 0x0a, 0x04, 0x03, 0x08, 0x04, 0x04, 0x01, 0x05, 0x03, 0x02,
        0x01,
    ];
    // supported_versions (TLS 1.3 + TLS 1.2)
    let versions_ext: &[u8] = &[0x00, 0x2b, 0x00, 0x05, 0x04, 0x03, 0x04, 0x03, 0x03];

    let exts_len =
        sni_ext.len() + groups_ext.len() + ec_fmt_ext.len() + sig_alg_ext.len() + versions_ext.len();

    let cipher_suites: &[u8] = &[
        0x13, 0x01, // TLS_AES_128_GCM_SHA256
        0x13, 0x02, // TLS_AES_256_GCM_SHA384
        0xc0, 0x2f, // TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256
        0xc0, 0x2b, // TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256
    ];

    let mut body = Vec::with_capacity(128 + exts_len);
    body.extend_from_slice(&[0x03, 0x03]); // Client version TLS 1.2

    // 32-byte pseudo-random
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0x123456789abcdef0);
    let mut seed = nanos;
    for _ in 0..4 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        body.extend_from_slice(&(seed as u64).to_be_bytes());
    }

    body.push(0x00); // Session ID len = 0
    body.extend_from_slice(&(cipher_suites.len() as u16).to_be_bytes());
    body.extend_from_slice(cipher_suites);
    body.extend_from_slice(&[0x01, 0x00]); // Compression: null
    body.extend_from_slice(&(exts_len as u16).to_be_bytes());
    body.extend_from_slice(&sni_ext);
    body.extend_from_slice(groups_ext);
    body.extend_from_slice(ec_fmt_ext);
    body.extend_from_slice(sig_alg_ext);
    body.extend_from_slice(versions_ext);

    let handshake_len = body.len();
    let mut record = Vec::with_capacity(9 + handshake_len);
    record.push(0x16); // TLS Handshake
    record.extend_from_slice(&[0x03, 0x01]); // TLS 1.0 record layer for max compatibility
    record.extend_from_slice(&((handshake_len + 4) as u16).to_be_bytes());
    record.push(0x01); // ClientHello
    record.push(((handshake_len >> 16) & 0xff) as u8);
    record.push(((handshake_len >> 8) & 0xff) as u8);
    record.push((handshake_len & 0xff) as u8);
    record.extend_from_slice(&body);
    record
}

pub fn is_tls_server_response(header: &[u8]) -> bool {
    header.len() >= 5 && (header[0] == 0x16 || header[0] == 0x15) && header[1] == 0x03
}

pub fn probe_tls(target: &str, timeout: Duration) -> ProbeOutcome {
    let (host, port) = match parse_host_port(target, 443) {
        Ok(hp) => hp,
        Err(_) => return ProbeOutcome::PortOrIpBlocked,
    };

    let addr = match resolve_first(&host, port) {
        Ok(a) => a,
        Err(_) => return ProbeOutcome::PortOrIpBlocked,
    };

    let mut stream = match TcpStream::connect_timeout(&addr, timeout) {
        Ok(s) => s,
        Err(_) => return ProbeOutcome::PortOrIpBlocked,
    };

    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let hello = build_client_hello(&host);
    if stream.write_all(&hello).is_err() {
        return ProbeOutcome::DpiBlocked;
    }

    let mut buf = [0u8; 5];
    match stream.read_exact(&mut buf) {
        Ok(()) if is_tls_server_response(&buf) => ProbeOutcome::Passed,
        Ok(()) => ProbeOutcome::DpiBlocked,
        Err(_) => ProbeOutcome::DpiBlocked,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn client_hello_has_valid_header_and_sni() {
        let pkt = build_client_hello("auth.riotgames.com");
        assert_eq!(pkt[0], 0x16);
        assert_eq!(pkt[5], 0x01);
        assert!(pkt.windows(b"auth.riotgames.com".len()).any(|w| w == b"auth.riotgames.com"));
    }

    #[test]
    fn probe_tls_detects_server_hello() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req = [0u8; 512];
            let _ = sock.read(&mut req);
            let _ = sock.write_all(&[0x16, 0x03, 0x03, 0x00, 0x05, 0x02, 0, 0, 0, 0]);
        });

        let outcome = probe_tls(&addr.to_string(), Duration::from_secs(2));
        assert_eq!(outcome, ProbeOutcome::Passed);
        handle.join().unwrap();
    }

    #[test]
    fn probe_tls_detects_dpi_reset_after_client_hello() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req = [0u8; 512];
            let _ = sock.read(&mut req);
            drop(sock); // Immediate EOF / RST before ServerHello
        });

        let outcome = probe_tls(&addr.to_string(), Duration::from_secs(2));
        assert_eq!(outcome, ProbeOutcome::DpiBlocked);
        handle.join().unwrap();
    }
}
