pub mod latency;
pub mod tls;
pub mod torrent;
pub mod udp_stun;

use crate::config::ProbeTargets;
use std::net::{SocketAddr, ToSocketAddrs};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeOutcome {
    Passed,
    DpiBlocked,
    PortOrIpBlocked,
}

impl ProbeOutcome {
    pub fn label(self) -> &'static str {
        match self {
            ProbeOutcome::Passed => "OK",
            ProbeOutcome::DpiBlocked => "DPI Blocked",
            ProbeOutcome::PortOrIpBlocked => "Port/IP Blocked",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProbeReport {
    pub tls: ProbeOutcome,
    pub stun: ProbeOutcome,
    pub torrent: ProbeOutcome,
}

impl ProbeReport {
    pub fn all_passed(&self) -> bool {
        self.tls == ProbeOutcome::Passed
            && self.stun == ProbeOutcome::Passed
            && self.torrent == ProbeOutcome::Passed
    }

    pub fn game_and_web_passed(&self) -> bool {
        self.tls == ProbeOutcome::Passed && self.stun == ProbeOutcome::Passed
    }

    pub fn summary(&self) -> String {
        format!(
            "Riot/TLS: {} | UDP/STUN: {} | Torrent: {}",
            self.tls.label(),
            self.stun.label(),
            self.torrent.label()
        )
    }
}

pub fn parse_host_port(target: &str, default_port: u16) -> Result<(String, u16), String> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err("Empty probe target".to_string());
    }
    if let Some((host, port_str)) = trimmed.rsplit_once(':') {
        if !host.contains(':') || host.starts_with('[') {
            let clean_host = host.trim_start_matches('[').trim_end_matches(']');
            let port = port_str
                .parse::<u16>()
                .map_err(|_| format!("Invalid port in target '{trimmed}'"))?;
            return Ok((clean_host.to_string(), port));
        }
    }
    Ok((trimmed.to_string(), default_port))
}

pub fn resolve_first(host: &str, port: u16) -> Result<SocketAddr, String> {
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("DNS resolve failed for {host}:{port}: {e}"))?
        .collect();

    addrs
        .iter()
        .find(|a| a.is_ipv4())
        .copied()
        .or_else(|| addrs.first().copied())
        .ok_or_else(|| format!("No addresses resolved for {host}:{port}"))
}

pub fn run_full_probe(targets: &ProbeTargets, timeout: Duration) -> ProbeReport {
    let tls = targets
        .tls
        .iter()
        .map(|t| tls::probe_tls(t, timeout))
        .find(|&r| r == ProbeOutcome::Passed)
        .unwrap_or_else(|| {
            targets
                .tls
                .first()
                .map(|t| tls::probe_tls(t, timeout))
                .unwrap_or(ProbeOutcome::PortOrIpBlocked)
        });

    let stun = targets
        .udp_stun
        .iter()
        .map(|t| udp_stun::probe_stun(t, timeout))
        .find(|&r| r == ProbeOutcome::Passed)
        .unwrap_or(ProbeOutcome::PortOrIpBlocked);

    let torrent = torrent::probe_torrent_targets(
        &targets.torrent_udp_tracker,
        &targets.torrent_dht,
        timeout,
    );

    ProbeReport { tls, stun, torrent }
}
