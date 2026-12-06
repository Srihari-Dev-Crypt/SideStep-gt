pub mod singbox;
pub mod uri;
pub mod usque;
pub mod winws;

use crate::assets::AssetStore;
use crate::config::{AppPaths, Config};
use crate::elevate::{is_process_running, stop_windivert_service, KillOnCloseJob};
use crate::tuner::CandidatePlan;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::net::{SocketAddr, TcpStream};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::Duration;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub struct EngineHandle {
    job: KillOnCloseJob,
    child: Option<Child>,
    uses_windivert: bool,
    active_label: String,
}

impl EngineHandle {
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            job: KillOnCloseJob::create()?,
            child: None,
            uses_windivert: false,
            active_label: String::new(),
        })
    }

    pub fn active_label(&self) -> &str {
        &self.active_label
    }

    pub fn is_running(&mut self) -> bool {
        if let Some(child) = self.child.as_mut() {
            match child.try_wait() {
                Ok(None) => true,
                _ => {
                    self.child = None;
                    false
                }
            }
        } else {
            false
        }
    }

    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if self.uses_windivert {
            stop_windivert_service();
            self.uses_windivert = false;
        }
        self.active_label.clear();
    }

    pub fn start_plan(
        &mut self,
        plan: &CandidatePlan,
        cfg: &Config,
        paths: &AppPaths,
        assets: &AssetStore,
    ) -> Result<(), String> {
        self.stop();

        // Always ensure WinDivert is unloaded before launching WinTUN tunnels so
        // Riot Vanguard does not see an active packet-injection driver.
        if !matches!(plan, CandidatePlan::DirectDpi { .. }) {
            stop_windivert_service();
        }

        let log_file = || {
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(&paths.log_path)
                .ok()
        };

        let (exe, args, uses_windivert) = match plan {
            CandidatePlan::WarpMasque {
                http2,
                endpoint_index,
            } => {
                let usque_exe = assets.path_for("usque.exe");
                if !usque_exe.exists() {
                    return Err("usque.exe is missing from extracted vendor binaries".to_string());
                }
                let usque_cfg = paths.data_dir.join("usque_config.json");
                if let Err(first_err) = usque::ensure_registered(&usque_exe, assets.bin_dir(), &usque_cfg) {
                    // If initial Cloudflare registration was SNI-blocked, try a brief winws
                    // desync helper solely for enrollment, then unload WinDivert immediately.
                    let winws_exe = assets.path_for("winws.exe");
                    if winws_exe.exists() {
                        let w_args = winws::build_winws_args(assets.bin_dir(), 3, "badsum", cfg.qbit_port);
                        if let Ok(mut helper) = Command::new(&winws_exe)
                            .current_dir(assets.bin_dir())
                            .args(&w_args)
                            .creation_flags(CREATE_NO_WINDOW)
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .spawn()
                        {
                            let _ = self.job.assign(&helper);
                            thread::sleep(Duration::from_millis(800));
                            let reg_res = usque::ensure_registered(&usque_exe, assets.bin_dir(), &usque_cfg);
                            let _ = helper.kill();
                            let _ = helper.wait();
                            stop_windivert_service();
                            reg_res.map_err(|e| format!("{first_err}; retry with DPI helper failed: {e}"))?;
                        } else {
                            return Err(first_err);
                        }
                    } else {
                        return Err(first_err);
                    }
                }

                let ep = cfg
                    .masque_endpoints
                    .get(*endpoint_index)
                    .ok_or_else(|| "Invalid MASQUE endpoint index".to_string())?;
                if *http2 {
                    if let Ok(addr) = format!("{}:{}", ep.ip, ep.port).parse::<SocketAddr>() {
                        if TcpStream::connect_timeout(&addr, Duration::from_millis(1200)).is_err() {
                            return Err(format!(
                                "Cloudflare endpoint {}:{} is IP-blocked or unreachable on this network.",
                                ep.ip, ep.port
                            ));
                        }
                    }
                }
                usque::set_endpoint_v4(&usque_cfg, &ep.ip)?;
                let args = usque::build_nativetun_args(&usque_cfg, *http2, ep.port, &ep.sni);
                (usque_exe, args, false)
            }
            CandidatePlan::CustomRelay { relay_index } => {
                let sb_exe = assets.path_for("sing-box.exe");
                if !sb_exe.exists() {
                    return Err("sing-box.exe is missing from extracted vendor binaries".to_string());
                }
                let relays = cfg.all_relays();
                let relay_uri = relays
                    .get(*relay_index)
                    .or_else(|| relays.first())
                    .map(String::as_str)
                    .ok_or_else(|| "No custom relay URI configured".to_string())?;
                let sb_cfg = paths.data_dir.join("singbox_config.json");
                let isolate = cfg.valorant_isolate_torrents
                    && is_process_running("VALORANT-Win64-Shipping.exe");
                singbox::write_singbox_config(
                    &sb_cfg,
                    &singbox::SingboxOptions {
                        relay_uri,
                        traffic_only: cfg.traffic_only,
                        isolate_torrents: isolate,
                        hybrid_tether_interface: cfg.hybrid_tether_interface.as_deref(),
                    },
                )?;
                let args = vec![
                    "run".to_string(),
                    "-c".to_string(),
                    sb_cfg.to_string_lossy().to_string(),
                ];
                (sb_exe, args, false)
            }
            CandidatePlan::DirectDpi { ttl, fooling } => {
                let winws_exe = assets.path_for("winws.exe");
                if !winws_exe.exists() {
                    return Err("winws.exe is missing from extracted vendor binaries".to_string());
                }
                let args = winws::build_winws_args(assets.bin_dir(), *ttl, fooling, cfg.qbit_port);
                (winws_exe, args, true)
            }
        };

        let log_start_offset = fs::metadata(&paths.log_path).map(|m| m.len()).unwrap_or(0);

        let mut cmd = Command::new(&exe);
        cmd.current_dir(assets.bin_dir())
            .args(&args)
            .creation_flags(CREATE_NO_WINDOW);

        if let Some(f) = log_file() {
            if let Ok(f2) = f.try_clone() {
                cmd.stdout(Stdio::from(f));
                cmd.stderr(Stdio::from(f2));
            }
        } else {
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to start {}: {e}", exe.display()))?;
        self.job.assign(&child)?;

        let is_usque = matches!(plan, CandidatePlan::WarpMasque { .. });
        let max_wait = if uses_windivert {
            Duration::from_millis(1200)
        } else if is_usque {
            Duration::from_millis(4500)
        } else {
            Duration::from_millis(6000)
        };
        let poll_step = Duration::from_millis(250);
        let mut waited = Duration::ZERO;
        let mut masque_connected = false;
        while waited < max_wait {
            thread::sleep(poll_step);
            waited += poll_step;
            if let Ok(Some(status)) = child.try_wait() {
                let mut detail = String::new();
                if let Ok(mut f) = fs::File::open(&paths.log_path) {
                    if f.seek(SeekFrom::Start(log_start_offset)).is_ok() {
                        let mut tail = String::new();
                        let _ = f.read_to_string(&mut tail);
                        if let Some(last_line) = tail.lines().rev().find(|l| !l.trim().is_empty()) {
                            detail = format!(" ({})", last_line.trim());
                        }
                    }
                }
                return Err(format!(
                    "{} exited immediately with status {status}{detail}",
                    exe.file_name().unwrap_or_default().to_string_lossy()
                ));
            }

            if is_usque {
                if let Ok(mut f) = fs::File::open(&paths.log_path) {
                    if f.seek(SeekFrom::Start(log_start_offset)).is_ok() {
                        let mut tail = String::new();
                        let _ = f.read_to_string(&mut tail);
                        if tail.contains("Connected to MASQUE server") {
                            masque_connected = true;
                            thread::sleep(Duration::from_millis(350));
                            break;
                        }
                        if tail.contains("Failed to connect tunnel") {
                            let _ = child.kill();
                            let _ = child.wait();
                            return Err(
                                "MASQUE connection failed (campus firewall likely blocks Cloudflare WARP)."
                                    .to_string(),
                            );
                        }
                    }
                }
            } else if !uses_windivert && waited >= Duration::from_millis(1500) {
                if let Ok(out) = Command::new("netsh")
                    .args(["interface", "ipv4", "show", "addresses", "SidestepGT-TUN"])
                    .creation_flags(CREATE_NO_WINDOW)
                    .output()
                {
                    let txt = String::from_utf8_lossy(&out.stdout);
                    if txt.contains("IP Address") || txt.contains("DHCP") {
                        thread::sleep(Duration::from_millis(400));
                        break;
                    }
                }
            }
        }

        if is_usque && !masque_connected {
            let _ = child.kill();
            let _ = child.wait();
            return Err(
                "MASQUE handshake timed out (campus firewall blocks Cloudflare WARP endpoints)."
                    .to_string(),
            );
        }

        self.child = Some(child);
        self.uses_windivert = uses_windivert;
        self.active_label = plan.describe(cfg);
        Ok(())
    }
}

impl Drop for EngineHandle {
    fn drop(&mut self) {
        self.stop();
    }
}
