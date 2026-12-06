use crate::elevate::to_wide;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr;

use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegEnumKeyExW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE, REG_DWORD,
    REG_SZ,
};

const MULTIMEDIA_KEY: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Multimedia\SystemProfile";
const TCPIP_INTERFACES_KEY: &str =
    r"SYSTEM\CurrentControlSet\Services\Tcpip\Parameters\Interfaces";
const QOS_POLICY_KEY: &str = r"SOFTWARE\Policies\Microsoft\Windows\QoS\SidestepGT_Valorant";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SavedDword {
    pub subkey: String,
    pub name: String,
    pub existed: bool,
    pub original_value: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct NetTweaksBackup {
    pub dwords: Vec<SavedDword>,
    pub qos_created: bool,
}

pub fn backup_path(data_dir: &Path) -> PathBuf {
    data_dir.join("net_tweaks_backup.json")
}

pub fn are_gaming_tweaks_applied(data_dir: &Path) -> bool {
    backup_path(data_dir).exists()
}

unsafe fn query_dword(hkey: HKEY, name: &str) -> Option<u32> {
    let w_name = to_wide(name);
    let mut val: u32 = 0;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let mut kind: u32 = 0;
    let rc = RegQueryValueExW(
        hkey,
        w_name.as_ptr(),
        ptr::null(),
        &mut kind,
        &mut val as *mut u32 as *mut u8,
        &mut size,
    );
    if rc == ERROR_SUCCESS && kind == REG_DWORD {
        Some(val)
    } else {
        None
    }
}

unsafe fn set_dword(hkey: HKEY, name: &str, value: u32) -> Result<(), String> {
    let w_name = to_wide(name);
    let rc = RegSetValueExW(
        hkey,
        w_name.as_ptr(),
        0,
        REG_DWORD,
        &value as *const u32 as *const u8,
        std::mem::size_of::<u32>() as u32,
    );
    if rc != ERROR_SUCCESS {
        return Err(format!("RegSetValueExW({name}) failed with code {rc}"));
    }
    Ok(())
}

unsafe fn set_sz(hkey: HKEY, name: &str, value: &str) -> Result<(), String> {
    let w_name = to_wide(name);
    let w_val = to_wide(value);
    let byte_len = (w_val.len() * std::mem::size_of::<u16>()) as u32;
    let rc = RegSetValueExW(
        hkey,
        w_name.as_ptr(),
        0,
        REG_SZ,
        w_val.as_ptr() as *const u8,
        byte_len,
    );
    if rc != ERROR_SUCCESS {
        return Err(format!("RegSetValueExW({name}) failed with code {rc}"));
    }
    Ok(())
}

fn enumerate_interface_subkeys() -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let mut h_parent: HKEY = ptr::null_mut();
        let w_parent = to_wide(TCPIP_INTERFACES_KEY);
        if RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            w_parent.as_ptr(),
            0,
            KEY_READ,
            &mut h_parent,
        ) != ERROR_SUCCESS
        {
            return out;
        }

        let mut idx = 0u32;
        let mut buf = [0u16; 256];
        loop {
            let mut len = buf.len() as u32;
            let rc = RegEnumKeyExW(
                h_parent,
                idx,
                buf.as_mut_ptr(),
                &mut len,
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            if rc != ERROR_SUCCESS {
                break;
            }
            let name = String::from_utf16_lossy(&buf[..len as usize]);
            if name.starts_with('{') {
                out.push(format!("{TCPIP_INTERFACES_KEY}\\{name}"));
            }
            idx += 1;
        }
        RegCloseKey(h_parent);
    }
    out
}

fn save_backup(path: &Path, backup: &NetTweaksBackup) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(backup)
        .map_err(|e| format!("Failed to serialize backup: {e}"))?;
    fs::write(path, text).map_err(|e| format!("Failed to write {}: {e}", path.display()))
}

pub fn apply_gaming_network_tweaks(data_dir: &Path) -> Result<String, String> {
    let bak_file = backup_path(data_dir);
    if bak_file.exists() {
        return Ok("Gaming Network Boost is already active.".to_string());
    }

    let mut backup = NetTweaksBackup::default();
    let mut targets: Vec<(&str, &str, u32)> = vec![
        (MULTIMEDIA_KEY, "NetworkThrottlingIndex", 0xFFFF_FFFF),
        (MULTIMEDIA_KEY, "SystemResponsiveness", 0),
    ];

    let iface_keys = enumerate_interface_subkeys();
    for key in &iface_keys {
        targets.push((key.as_str(), "TCPNoDelay", 1));
        targets.push((key.as_str(), "TcpAckFrequency", 1));
    }

    unsafe {
        for (subkey, val_name, new_val) in targets {
            let mut hkey: HKEY = ptr::null_mut();
            let w_sub = to_wide(subkey);
            if RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                w_sub.as_ptr(),
                0,
                KEY_READ | KEY_WRITE,
                &mut hkey,
            ) == ERROR_SUCCESS
            {
                let prev = query_dword(hkey, val_name);
                backup.dwords.push(SavedDword {
                    subkey: subkey.to_string(),
                    name: val_name.to_string(),
                    existed: prev.is_some(),
                    original_value: prev.unwrap_or(0),
                });
                let res = set_dword(hkey, val_name, new_val);
                RegCloseKey(hkey);
                res?;
            }
        }

        // Windows Policy QoS DSCP 46 (Expedited Forwarding) for VALORANT-Win64-Shipping.exe
        let mut qos_key: HKEY = ptr::null_mut();
        let w_qos = to_wide(QOS_POLICY_KEY);
        let rc = RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            w_qos.as_ptr(),
            0,
            ptr::null(),
            0,
            KEY_WRITE,
            ptr::null(),
            &mut qos_key,
            ptr::null_mut(),
        );
        if rc == ERROR_SUCCESS {
            let _ = set_sz(qos_key, "Version", "1.0");
            let _ = set_sz(qos_key, "Application Name", "VALORANT-Win64-Shipping.exe");
            let _ = set_sz(qos_key, "Protocol", "*");
            let _ = set_sz(qos_key, "Local Port", "*");
            let _ = set_sz(qos_key, "Local IP", "*");
            let _ = set_sz(qos_key, "Local IP Prefix Length", "*");
            let _ = set_sz(qos_key, "Remote Port", "*");
            let _ = set_sz(qos_key, "Remote IP", "*");
            let _ = set_sz(qos_key, "Remote IP Prefix Length", "*");
            let _ = set_sz(qos_key, "DSCP Value", "46");
            let _ = set_sz(qos_key, "Throttle Rate", "-1");
            RegCloseKey(qos_key);
            backup.qos_created = true;
        }
    }

    save_backup(&bak_file, &backup)?;
    Ok(format!(
        "Applied TCPNoDelay + NetworkThrottlingIndex + Valorant QoS DSCP 46 across {} NIC(s).",
        iface_keys.len()
    ))
}

pub fn restore_gaming_network_tweaks(data_dir: &Path) -> Result<String, String> {
    let bak_file = backup_path(data_dir);
    if !bak_file.exists() {
        return Ok("No applied Gaming Network Boost backup found; defaults already active.".to_string());
    }

    let raw = fs::read_to_string(&bak_file)
        .map_err(|e| format!("Failed to read {}: {e}", bak_file.display()))?;
    let backup: NetTweaksBackup = serde_json::from_str(&raw)
        .map_err(|e| format!("Failed to parse {}: {e}", bak_file.display()))?;

    unsafe {
        for item in &backup.dwords {
            let mut hkey: HKEY = ptr::null_mut();
            let w_sub = to_wide(&item.subkey);
            if RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                w_sub.as_ptr(),
                0,
                KEY_WRITE,
                &mut hkey,
            ) == ERROR_SUCCESS
            {
                if item.existed {
                    let _ = set_dword(hkey, &item.name, item.original_value);
                } else {
                    let w_name = to_wide(&item.name);
                    RegDeleteValueW(hkey, w_name.as_ptr());
                }
                RegCloseKey(hkey);
            }
        }

        if backup.qos_created {
            let w_qos = to_wide(QOS_POLICY_KEY);
            RegDeleteTreeW(HKEY_LOCAL_MACHINE, w_qos.as_ptr());
        }
    }

    let _ = fs::remove_file(&bak_file);
    Ok("Restored original Windows TCP/QoS network settings.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tweaks_backup_roundtrip_json() {
        let dir = std::env::temp_dir().join(format!("sidestep_tweaks_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let bak = NetTweaksBackup {
            dwords: vec![SavedDword {
                subkey: MULTIMEDIA_KEY.to_string(),
                name: "NetworkThrottlingIndex".to_string(),
                existed: true,
                original_value: 10,
            }],
            qos_created: true,
        };

        let path = backup_path(&dir);
        save_backup(&path, &bak).unwrap();
        assert!(are_gaming_tweaks_applied(&dir));

        let loaded: NetTweaksBackup =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(loaded.dwords, bak.dwords);
        assert!(loaded.qos_created);
        let _ = fs::remove_dir_all(&dir);
    }
}
