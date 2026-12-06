use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BypassMode {
    Auto,
    WarpMasqueQuic,
    WarpMasqueHttp2,
    CustomRelay,
    DirectDpiOnly,
}

impl BypassMode {
    pub fn label(self) -> &'static str {
        match self {
            BypassMode::Auto => "Auto (Best Available)",
            BypassMode::WarpMasqueQuic => "WARP MASQUE (HTTP/3 QUIC)",
            BypassMode::WarpMasqueHttp2 => "WARP MASQUE (HTTP/2 TCP 443)",
            BypassMode::CustomRelay => "Custom Relay (sing-box TUN)",
            BypassMode::DirectDpiOnly => "Direct DPI Only (winws)",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MasqueEndpoint {
    pub label: String,
    pub ip: String,
    pub port: u16,
    pub sni: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeTargets {
    pub tls: Vec<String>,
    pub udp_stun: Vec<String>,
    pub torrent_udp_tracker: Vec<String>,
    pub torrent_dht: Vec<String>,
}

impl Default for ProbeTargets {
    fn default() -> Self {
        Self {
            tls: vec![
                "auth.riotgames.com:443".to_string(),
                "store.steampowered.com:443".to_string(),
            ],
            udp_stun: vec!["stun.l.google.com:19302".to_string()],
            torrent_udp_tracker: vec!["tracker.opentrackr.org:1337".to_string()],
            torrent_dht: vec!["router.bittorrent.com:6881".to_string()],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkCacheEntry {
    pub winning_mode: BypassMode,
    pub endpoint_index: usize,
    pub dpi_ttl: u8,
    pub dpi_fooling: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub mode: BypassMode,
    pub traffic_only: bool,
    pub probe_interval_secs: u64,
    pub custom_relay_uri: Option<String>,
    #[serde(default)]
    pub custom_relay_uris: Vec<String>,
    #[serde(default = "default_true")]
    pub valorant_isolate_torrents: bool,
    #[serde(default)]
    pub hybrid_tether_interface: Option<String>,
    pub qbit_port: u16,
    pub masque_endpoints: Vec<MasqueEndpoint>,
    pub targets: ProbeTargets,
    #[serde(default)]
    pub network_cache: HashMap<String, NetworkCacheEntry>,
}

fn default_true() -> bool {
    true
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mode: BypassMode::Auto,
            traffic_only: true,
            probe_interval_secs: 90,
            custom_relay_uri: None,
            custom_relay_uris: Vec::new(),
            valorant_isolate_torrents: true,
            hybrid_tether_interface: None,
            qbit_port: 50600,
            masque_endpoints: vec![
                MasqueEndpoint {
                    label: "Cloudflare MASQUE Primary".to_string(),
                    ip: "162.159.198.2".to_string(),
                    port: 443,
                    sni: "consumer-masque.cloudflareclient.com".to_string(),
                },
                MasqueEndpoint {
                    label: "Cloudflare MASQUE Alt-1".to_string(),
                    ip: "162.159.198.1".to_string(),
                    port: 443,
                    sni: "consumer-masque.cloudflareclient.com".to_string(),
                },
                MasqueEndpoint {
                    label: "Cloudflare Speed SNI".to_string(),
                    ip: "162.159.198.2".to_string(),
                    port: 443,
                    sni: "speed.cloudflare.com".to_string(),
                },
            ],
            targets: ProbeTargets::default(),
            network_cache: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub portable: bool,
    pub data_dir: PathBuf,
    pub bin_dir: PathBuf,
    pub config_path: PathBuf,
    pub log_path: PathBuf,
}

impl AppPaths {
    pub fn resolve(force_portable: bool) -> Self {
        let exe_dir = env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("."));

        let portable = force_portable
            || exe_dir.join(".portable").exists()
            || exe_dir.join("config.toml").exists();

        let data_dir = if portable {
            exe_dir.clone()
        } else {
            env::var_os("APPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| exe_dir.clone())
                .join("SidestepGT")
        };

        let bin_dir = if portable {
            data_dir.join("bin")
        } else {
            env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .unwrap_or_else(|| data_dir.clone())
                .join("SidestepGT")
                .join("bin")
        };

        let config_path = data_dir.join("config.toml");
        let log_path = data_dir.join("sidestep-gt.log");

        Self {
            portable,
            data_dir,
            bin_dir,
            config_path,
            log_path,
        }
    }
}

impl Config {
    pub fn load_or_create(path: &Path) -> Result<Self, String> {
        if path.exists() {
            let text = fs::read_to_string(path)
                .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
            toml::from_str::<Config>(&text)
                .map_err(|e| format!("Failed to parse {}: {e}", path.display()))
        } else {
            let cfg = Config::default();
            cfg.save(path)?;
            Ok(cfg)
        }
    }

    pub fn load_or_default_readonly(path: &Path) -> Self {
        if path.exists() {
            if let Ok(text) = fs::read_to_string(path) {
                if let Ok(cfg) = toml::from_str::<Config>(&text) {
                    return cfg;
                }
            }
        }
        Config::default()
    }

    pub fn all_relays(&self) -> Vec<String> {
        let mut out = self.custom_relay_uris.clone();
        if let Some(single) = &self.custom_relay_uri {
            let trimmed = single.trim();
            if !trimmed.is_empty() && !out.iter().any(|u| u.trim() == trimmed) {
                out.insert(0, trimmed.to_string());
            }
        }
        out
    }

    pub fn add_relay(&mut self, uri: String) {
        let trimmed = uri.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        self.custom_relay_uri = Some(trimmed.clone());
        if !self.custom_relay_uris.iter().any(|u| u.trim() == trimmed) {
            self.custom_relay_uris.push(trimmed);
        }
    }

    pub fn clear_relays(&mut self) {
        self.custom_relay_uri = None;
        self.custom_relay_uris.clear();
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
        }
        let serialized = toml::to_string_pretty(self)
            .map_err(|e| format!("Failed to serialize config: {e}"))?;
        fs::write(path, serialized)
            .map_err(|e| format!("Failed to write {}: {e}", path.display()))
    }
}

/// Best-effort network identifier for caching per-network working profiles.
pub fn current_network_key() -> String {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if let Ok(out) = std::process::Command::new("netsh")
            .args(["wlan", "show", "interfaces"])
            .creation_flags(0x0800_0000)
            .output()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            let mut ssid = None;
            let mut bssid = None;
            for line in text.lines() {
                let trimmed = line.trim();
                if let Some(val) = trimmed.strip_prefix("SSID") {
                    if let Some((_, rest)) = val.split_once(':') {
                        let s = rest.trim();
                        if !s.is_empty() {
                            ssid = Some(s.to_string());
                        }
                    }
                } else if let Some(val) = trimmed.strip_prefix("AP BSSID").or_else(|| trimmed.strip_prefix("BSSID")) {
                    if let Some((_, rest)) = val.split_once(':') {
                        let b = rest.trim();
                        if !b.is_empty() {
                            bssid = Some(b.to_string());
                        }
                    }
                }
            }
            if let Some(s) = ssid {
                return format!("wifi:{}:{}", s, bssid.unwrap_or_default());
            }
        }
    }
    "default".to_string()
}

/// Lists active physical/tethered Windows network adapter names (excluding our own WinTUN adapters).
pub fn list_physical_interfaces() -> Vec<String> {
    let mut result = Vec::new();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if let Ok(out) = std::process::Command::new("netsh")
            .args(["interface", "show", "interface"])
            .creation_flags(0x0800_0000)
            .output()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty()
                    || trimmed.starts_with("Admin State")
                    || trimmed.starts_with("---")
                {
                    continue;
                }
                // Columns: Admin State | State | Type | Interface Name
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                if parts.len() >= 4 && parts[1].eq_ignore_ascii_case("Connected") {
                    if let Some(idx) = trimmed.find(parts[2]) {
                        let after_type = trimmed[idx + parts[2].len()..].trim();
                        if !after_type.is_empty()
                            && !after_type.starts_with("SidestepGT")
                            && !after_type.to_ascii_lowercase().contains("loopback")
                        {
                            result.push(after_type.to_string());
                        }
                    }
                }
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip_toml() {
        let dir = env::temp_dir().join(format!("sidestep_cfg_test_{}", std::process::id()));
        let cfg_path = dir.join("config.toml");
        let _ = fs::remove_dir_all(&dir);

        let mut cfg = Config::default();
        cfg.custom_relay_uri = Some("vless://11111111-1111-1111-1111-111111111111@1.2.3.4:443?security=reality#test".into());
        cfg.network_cache.insert(
            "wifi:Campus:aa:bb".into(),
            NetworkCacheEntry {
                winning_mode: BypassMode::WarpMasqueHttp2,
                endpoint_index: 1,
                dpi_ttl: 3,
                dpi_fooling: "badsum".into(),
            },
        );

        cfg.save(&cfg_path).unwrap();
        let loaded = Config::load_or_create(&cfg_path).unwrap();
        assert_eq!(loaded.mode, BypassMode::Auto);
        assert!(loaded.traffic_only);
        assert_eq!(loaded.qbit_port, 50600);
        assert_eq!(loaded.network_cache["wifi:Campus:aa:bb"].winning_mode, BypassMode::WarpMasqueHttp2);

        let partial = toml::from_str::<Config>("mode = \"direct_dpi_only\"\n").unwrap();
        assert_eq!(partial.mode, BypassMode::DirectDpiOnly);
        assert!(partial.traffic_only);
        assert_eq!(partial.qbit_port, 50600);
        assert!(!partial.masque_endpoints.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }
}
