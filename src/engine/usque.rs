use serde_json::Value;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn has_valid_registration(config_json: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(config_json) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    val.get("private_key").and_then(|v| v.as_str()).is_some()
        && val.get("endpoint_v4").and_then(|v| v.as_str()).is_some()
}

pub fn ensure_registered(usque_exe: &Path, bin_dir: &Path, config_json: &Path) -> Result<(), String> {
    if has_valid_registration(config_json) {
        return Ok(());
    }
    if let Some(parent) = config_json.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create {}: {e}", parent.display()))?;
    }

    let output = Command::new(usque_exe)
        .current_dir(bin_dir)
        .args([
            "-c",
            &config_json.to_string_lossy(),
            "register",
            "--accept-tos",
            "--name",
            "SidestepGT",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Failed to run usque register: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Err(format!("usque register failed: {stdout} {stderr}"));
    }

    if !has_valid_registration(config_json) {
        return Err("usque register exited 0 but did not produce valid config.json".to_string());
    }
    Ok(())
}

pub fn set_endpoint_v4(config_json: &Path, endpoint_ip: &str) -> Result<(), String> {
    let raw = fs::read_to_string(config_json)
        .map_err(|e| format!("Failed to read {}: {e}", config_json.display()))?;
    let mut val: Value = serde_json::from_str(&raw)
        .map_err(|e| format!("Invalid JSON in {}: {e}", config_json.display()))?;
    if let Some(obj) = val.as_object_mut() {
        obj.insert("endpoint_v4".to_string(), Value::String(endpoint_ip.to_string()));
        obj.insert("endpoint_h2_v4".to_string(), Value::String(endpoint_ip.to_string()));
    }
    let updated = serde_json::to_string_pretty(&val)
        .map_err(|e| format!("Failed to serialize usque config: {e}"))?;
    fs::write(config_json, updated)
        .map_err(|e| format!("Failed to write {}: {e}", config_json.display()))
}

pub fn build_nativetun_args(config_json: &Path, http2: bool, port: u16, sni: &str) -> Vec<String> {
    let mut args = vec![
        "-c".to_string(),
        config_json.to_string_lossy().to_string(),
        "nativetun".to_string(),
        "--interface-name".to_string(),
        "SidestepGT-WARP".to_string(),
        "--always-reconnect".to_string(),
        "-P".to_string(),
        port.to_string(),
        "-s".to_string(),
        sni.to_string(),
    ];
    if http2 {
        args.push("--http2".to_string());
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_nativetun_args_with_http2_and_sni() {
        let args = build_nativetun_args(
            Path::new("C:\\data\\usque.json"),
            true,
            443,
            "speed.cloudflare.com",
        );
        assert!(args.contains(&"nativetun".to_string()));
        assert!(args.contains(&"--http2".to_string()));
        assert!(args.contains(&"speed.cloudflare.com".to_string()));
        assert!(args.contains(&"--always-reconnect".to_string()));
    }
}
