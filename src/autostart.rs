use std::env;
use std::os::windows::process::CommandExt;
use std::process::Command;

const TASK_NAME: &str = "SidestepGT_Autostart";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn is_autostart_enabled() -> bool {
    Command::new("schtasks")
        .args(["/Query", "/TN", TASK_NAME])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn enable_autostart(portable: bool) -> Result<(), String> {
    let exe = env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let exe_str = exe.to_string_lossy();
    let tr = if portable {
        format!("\"{exe_str}\" --portable --elevated --minimized")
    } else {
        format!("\"{exe_str}\" --elevated --minimized")
    };

    let output = Command::new("schtasks")
        .args([
            "/Create",
            "/TN",
            TASK_NAME,
            "/TR",
            &tr,
            "/SC",
            "ONLOGON",
            "/RL",
            "HIGHEST",
            "/F",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Failed to invoke schtasks: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("schtasks /Create failed: {stderr}"));
    }
    Ok(())
}

pub fn disable_autostart() -> Result<(), String> {
    let output = Command::new("schtasks")
        .args(["/Delete", "/TN", TASK_NAME, "/F"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Failed to invoke schtasks: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stderr.contains("cannot find the file") && !stderr.contains("does not exist") {
            return Err(format!("schtasks /Delete failed: {stderr}"));
        }
    }
    Ok(())
}
