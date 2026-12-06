use super::udp_stun::{build_stun_binding_request, is_valid_stun_response};
use super::{parse_host_port, resolve_first};
use std::net::UdpSocket;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq)]
pub struct LatencyStats {
    pub avg_rtt_ms: f32,
    pub min_rtt_ms: f32,
    pub jitter_ms: f32,
    pub loss_pct: f32,
    pub samples: usize,
}

impl LatencyStats {
    pub fn unreachable() -> Self {
        Self {
            avg_rtt_ms: 9999.0,
            min_rtt_ms: 9999.0,
            jitter_ms: 9999.0,
            loss_pct: 100.0,
            samples: 0,
        }
    }

    pub fn is_usable(&self) -> bool {
        self.samples > 0 && self.loss_pct < 100.0
    }

    /// Lower score is better. Strongly penalizes packet loss and jitter (Valorant rubberbanding).
    pub fn route_score(&self) -> f32 {
        if !self.is_usable() {
            return f32::MAX;
        }
        self.avg_rtt_ms + (self.jitter_ms * 2.0) + (self.loss_pct * 25.0)
    }

    pub fn summary(&self) -> String {
        if !self.is_usable() {
            "Unreachable (100% loss)".to_string()
        } else {
            format!(
                "Ping: {:.0} ms  •  Jitter: {:.1} ms  •  Loss: {:.0}%",
                self.avg_rtt_ms, self.jitter_ms, self.loss_pct
            )
        }
    }
}

pub fn compute_stats(rtts_ms: &[f32], total_sent: usize) -> LatencyStats {
    if total_sent == 0 || rtts_ms.is_empty() {
        return LatencyStats::unreachable();
    }

    let mut sum = 0.0f32;
    let mut min_v = f32::MAX;
    for &r in rtts_ms {
        sum += r;
        if r < min_v {
            min_v = r;
        }
    }
    let avg = sum / (rtts_ms.len() as f32);

    // RFC 3550-style mean absolute inter-packet RTT deviation
    let jitter = if rtts_ms.len() >= 2 {
        let mut diff_sum = 0.0f32;
        for w in rtts_ms.windows(2) {
            diff_sum += (w[1] - w[0]).abs();
        }
        diff_sum / ((rtts_ms.len() - 1) as f32)
    } else {
        0.0
    };

    let lost = total_sent.saturating_sub(rtts_ms.len());
    let loss_pct = (lost as f32 / total_sent as f32) * 100.0;

    LatencyStats {
        avg_rtt_ms: avg,
        min_rtt_ms: min_v,
        jitter_ms: jitter,
        loss_pct,
        samples: rtts_ms.len(),
    }
}

pub fn measure_stun_latency(target: &str, count: usize, timeout: Duration) -> LatencyStats {
    let sent_count = count.clamp(1, 20);
    let Ok((host, port)) = parse_host_port(target, 19302) else {
        return LatencyStats::unreachable();
    };
    let Ok(addr) = resolve_first(&host, port) else {
        return LatencyStats::unreachable();
    };
    let Ok(sock) = UdpSocket::bind("0.0.0.0:0") else {
        return LatencyStats::unreachable();
    };
    let _ = sock.set_read_timeout(Some(timeout));
    let _ = sock.set_write_timeout(Some(timeout));

    let base_nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(101);

    let mut rtts = Vec::with_capacity(sent_count);
    let mut buf = [0u8; 256];

    for i in 0..sent_count {
        let seed = base_nanos.wrapping_add((i as u128) * 0x9e37_79b9_7f4a_7c15);
        let mut tx_id = [0u8; 12];
        tx_id[0..8].copy_from_slice(&(seed as u64).to_be_bytes());
        tx_id[8..12].copy_from_slice(&((seed >> 64) as u32).to_be_bytes());

        let req = build_stun_binding_request(tx_id);
        let start = Instant::now();
        if sock.send_to(&req, addr).is_ok() {
            if let Ok((n, _)) = sock.recv_from(&mut buf) {
                if is_valid_stun_response(&buf[..n], &tx_id) {
                    rtts.push(start.elapsed().as_secs_f32() * 1000.0);
                }
            }
        }
        if i + 1 < sent_count {
            thread::sleep(Duration::from_millis(45));
        }
    }

    compute_stats(&rtts, sent_count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_rtt_jitter_loss_and_route_score() {
        let clean = compute_stats(&[35.0, 37.0, 36.0, 36.0], 4);
        assert_eq!(clean.loss_pct, 0.0);
        assert!((clean.avg_rtt_ms - 36.0).abs() < 0.01);
        assert!((clean.jitter_ms - 1.0).abs() < 0.01);

        let lossy = compute_stats(&[35.0, 85.0], 4);
        assert_eq!(lossy.loss_pct, 50.0);
        assert!(clean.route_score() < lossy.route_score());
    }

    #[test]
    fn measures_stun_burst_against_mock_server() {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = server.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let mut req = [0u8; 64];
            for idx in 0..4 {
                let (_, peer) = server.recv_from(&mut req).unwrap();
                if idx == 2 {
                    // Simulate 1 dropped packet (25% loss)
                    continue;
                }
                let mut resp = [0u8; 20];
                resp[0..2].copy_from_slice(&0x0101u16.to_be_bytes());
                resp[4..20].copy_from_slice(&req[4..20]);
                server.send_to(&resp, peer).unwrap();
            }
        });

        let stats = measure_stun_latency(&addr.to_string(), 4, Duration::from_millis(250));
        assert_eq!(stats.samples, 3);
        assert!((stats.loss_pct - 25.0).abs() < 0.1);
        assert!(stats.is_usable());
        handle.join().unwrap();
    }
}
