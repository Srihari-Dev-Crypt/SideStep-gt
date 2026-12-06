use super::uri::uri_to_singbox_outbound;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct SingboxOptions<'a> {
    pub relay_uri: &'a str,
    pub traffic_only: bool,
    pub isolate_torrents: bool,
    pub hybrid_tether_interface: Option<&'a str>,
}

/// Generates a sing-box configuration matching Cloudflare WARP "Traffic Only" mode
/// plus ExitLag-style process split-routing:
/// - WinTUN virtual adapter (`auto_route: true`, `strict_route: true`)
/// - `dns_mode: "disabled"` when `traffic_only` is true
/// - Optional `bind_interface` outbound for routing Valorant over a USB-tethered 5G NIC
/// - Optional `qbittorrent.exe` isolation to `direct` so P2P swarms never spike match latency
pub fn build_singbox_traffic_only_config(opts: &SingboxOptions<'_>) -> Result<Value, String> {
    let proxy_outbound = uri_to_singbox_outbound(opts.relay_uri)?;
    let dns_mode = if opts.traffic_only { "disabled" } else { "hijack" };

    let mut outbounds = vec![
        proxy_outbound,
        json!({
            "type": "direct",
            "tag": "direct"
        }),
    ];

    let mut rules = vec![json!({
        "ip_is_private": true,
        "action": "route",
        "outbound": "direct"
    })];

    if let Some(tether_iface) = opts
        .hybrid_tether_interface
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        outbounds.push(json!({
            "type": "direct",
            "tag": "tether",
            "bind_interface": tether_iface
        }));
        rules.push(json!({
            "process_name": [
                "VALORANT-Win64-Shipping.exe",
                "RiotClientServices.exe",
                "RiotClientUx.exe",
                "vgc.exe"
            ],
            "action": "route",
            "outbound": "tether"
        }));
    }

    if opts.isolate_torrents {
        rules.push(json!({
            "process_name": ["qbittorrent.exe"],
            "action": "route",
            "outbound": "direct"
        }));
    }

    rules.push(json!({
        "inbound": ["tun-in"],
        "action": "route",
        "outbound": "proxy"
    }));

    Ok(json!({
        "log": {
            "level": "warn",
            "timestamp": true
        },
        "inbounds": [
            {
                "type": "tun",
                "tag": "tun-in",
                "interface_name": "SidestepGT-TUN",
                "address": [
                    "172.19.0.1/30",
                    "fdfe:dcba:9876::1/126"
                ],
                "auto_route": true,
                "strict_route": true,
                "stack": "gvisor",
                "dns_mode": dns_mode,
                "sniff": true,
                "sniff_override_destination": false
            }
        ],
        "outbounds": outbounds,
        "route": {
            "auto_detect_interface": true,
            "rules": rules
        }
    }))
}

pub fn write_singbox_config(path: &Path, opts: &SingboxOptions<'_>) -> Result<(), String> {
    let cfg = build_singbox_traffic_only_config(opts)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(&cfg)
        .map_err(|e| format!("Failed to serialize sing-box config: {e}"))?;
    fs::write(path, text).map_err(|e| format!("Failed to write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn singbox_traffic_only_and_valorant_tether_split() {
        let uri = "trojan://pass123@203.0.113.20:443?sni=example.com#T";
        let cfg = build_singbox_traffic_only_config(&SingboxOptions {
            relay_uri: uri,
            traffic_only: true,
            isolate_torrents: true,
            hybrid_tether_interface: Some("Ethernet 4"),
        })
        .unwrap();
        assert_eq!(cfg["inbounds"][0]["dns_mode"], "disabled");
        assert_eq!(cfg["outbounds"][2]["tag"], "tether");
        assert_eq!(cfg["outbounds"][2]["bind_interface"], "Ethernet 4");
        assert_eq!(cfg["route"]["rules"][1]["outbound"], "tether");
        assert_eq!(cfg["route"]["rules"][2]["process_name"][0], "qbittorrent.exe");
    }
}
