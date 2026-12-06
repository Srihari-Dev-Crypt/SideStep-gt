use crate::elevate::is_process_running;
use std::env;
use std::fs;
use std::path::PathBuf;

pub fn qbit_ini_path() -> Option<PathBuf> {
    env::var_os("APPDATA")
        .map(PathBuf::from)
        .map(|p| p.join("qBittorrent").join("qBittorrent.ini"))
}

pub fn optimize_qbit_ini_text(content: &str, listen_port: u16) -> String {
    let mut lines: Vec<String> = content.lines().map(|l| l.to_string()).collect();
    let mut in_bittorrent = false;
    let mut found_section = false;
    let mut set_enc = false;
    let mut set_port = false;
    let mut set_upnp = false;

    let mut out = Vec::with_capacity(lines.len() + 6);

    for line in lines.drain(..) {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if in_bittorrent {
                if !set_enc {
                    out.push("Session\\Encryption=1".to_string());
                    set_enc = true;
                }
                if !set_port {
                    out.push(format!("Session\\Port={listen_port}"));
                    set_port = true;
                }
                if !set_upnp {
                    out.push("Session\\UseUPnP=false".to_string());
                    set_upnp = true;
                }
            }
            in_bittorrent = trimmed.eq_ignore_ascii_case("[BitTorrent]");
            if in_bittorrent {
                found_section = true;
            }
            out.push(line);
            continue;
        }

        if in_bittorrent {
            if trimmed.starts_with("Session\\Encryption=") {
                out.push("Session\\Encryption=1".to_string());
                set_enc = true;
                continue;
            }
            if trimmed.starts_with("Session\\Port=") {
                out.push(format!("Session\\Port={listen_port}"));
                set_port = true;
                continue;
            }
            if trimmed.starts_with("Session\\UseUPnP=") {
                out.push("Session\\UseUPnP=false".to_string());
                set_upnp = true;
                continue;
            }
            if trimmed.starts_with("Session\\Interface=") || trimmed.starts_with("Session\\InterfaceName=") {
                // Clear hardcoded interface binding so qBittorrent routes through WinTUN automatically
                continue;
            }
        }

        out.push(line);
    }

    if in_bittorrent {
        if !set_enc {
            out.push("Session\\Encryption=1".to_string());
        }
        if !set_port {
            out.push(format!("Session\\Port={listen_port}"));
        }
        if !set_upnp {
            out.push("Session\\UseUPnP=false".to_string());
        }
    } else if !found_section {
        if !out.is_empty() && !out.last().unwrap().is_empty() {
            out.push(String::new());
        }
        out.push("[BitTorrent]".to_string());
        out.push("Session\\Encryption=1".to_string());
        out.push(format!("Session\\Port={listen_port}"));
        out.push("Session\\UseUPnP=false".to_string());
    }

    let mut joined = out.join("\r\n");
    joined.push_str("\r\n");
    joined
}

pub fn apply_qbit_optimization(listen_port: u16) -> Result<String, String> {
    if is_process_running("qbittorrent.exe") {
        return Err(
            "Please close qBittorrent first so it does not overwrite qBittorrent.ini on exit."
                .to_string(),
        );
    }
    let path = qbit_ini_path().ok_or_else(|| "APPDATA is not set".to_string())?;
    let existing = if path.exists() {
        let raw = fs::read_to_string(&path)
            .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
        let bak = path.with_extension("ini.bak");
        fs::write(&bak, &raw)
            .map_err(|e| format!("Failed to write backup {}: {e}", bak.display()))?;
        raw
    } else {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
        }
        String::new()
    };

    let updated = optimize_qbit_ini_text(&existing, listen_port);
    fs::write(&path, updated).map_err(|e| format!("Failed to write {}: {e}", path.display()))?;
    Ok(format!(
        "qBittorrent optimized (Encryption=Required, Port={listen_port}, UPnP=off). Backup saved."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patches_existing_bittorrent_section_and_preserves_other_sections() {
        let input = "[General]\r\nLocale=en\r\n\r\n[BitTorrent]\r\nSession\\Encryption=0\r\nSession\\Interface=eth0\r\nSession\\MaxConnections=500\r\n\r\n[Preferences]\r\nWebUI\\Enabled=false\r\n";
        let output = optimize_qbit_ini_text(input, 50600);
        assert!(output.contains("Locale=en"));
        assert!(output.contains("Session\\Encryption=1"));
        assert!(output.contains("Session\\Port=50600"));
        assert!(output.contains("Session\\UseUPnP=false"));
        assert!(output.contains("Session\\MaxConnections=500"));
        assert!(!output.contains("Session\\Interface=eth0"));
        assert!(output.contains("WebUI\\Enabled=false"));
    }

    #[test]
    fn appends_bittorrent_section_when_missing() {
        let input = "[General]\r\nLocale=en\r\n";
        let output = optimize_qbit_ini_text(input, 51234);
        assert!(output.contains("[BitTorrent]"));
        assert!(output.contains("Session\\Encryption=1"));
        assert!(output.contains("Session\\Port=51234"));
    }
}
