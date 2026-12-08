use crate::assets::AssetStore;
use crate::config::{
    current_network_key, list_physical_interfaces, AppPaths, BypassMode, Config, NetworkCacheEntry,
};
use crate::dns_relay::{ensure_dns_shield_if_needed, DnsShieldHandle};
use crate::elevate::is_process_running;
use crate::engine::EngineHandle;
use crate::probe::latency::{measure_stun_latency, LatencyStats};
use crate::probe::{run_full_probe, ProbeReport};
use crate::tuner::{
    build_candidate_ladder, run_tuning_ladder, CandidatePlan, RouteBenchmarkEntry, TuneResult,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayStatusKind {
    Stopped,
    Tuning,
    Connected,
    Warning,
}

#[derive(Debug, Clone)]
pub struct UiSnapshot {
    pub status: TrayStatusKind,
    pub is_connected: bool,
    pub headline: String,
    pub probe_line: String,
    pub active_transport: String,
    pub network_key: String,
    pub last_report: Option<ProbeReport>,
    pub latency: Option<LatencyStats>,
    pub previous_route: Option<String>,
    pub benchmark_results: Vec<RouteBenchmarkEntry>,
    pub valorant_active: bool,
    pub valorant_isolate_torrents: bool,
    pub hybrid_tether_interface: Option<String>,
    pub mode: BypassMode,
    pub has_custom_relay: bool,
    pub relay_count: usize,
    pub toast: Option<(String, String, bool)>, // (title, body, is_warning)
}

#[derive(Debug, Clone)]
pub enum SupervisorCmd {
    Toggle,
    SetMode(BypassMode),
    ProbeNow,
    RetuneNow,
    BenchmarkBestRoute,
    SetCustomRelay(String),
    ClearCustomRelay,
    ToggleValorantIsolate,
    CycleTetherInterface,
    Shutdown,
}

pub type SnapshotHandle = Arc<Mutex<UiSnapshot>>;

pub fn spawn_supervisor<F>(
    initial_cfg: Config,
    paths: AppPaths,
    assets: AssetStore,
    auto_connect: bool,
    on_ui_update: F,
) -> (
    Sender<SupervisorCmd>,
    SnapshotHandle,
    Arc<AtomicBool>,
    std::thread::JoinHandle<()>,
)
where
    F: Fn() + Send + 'static,
{
    let (tx, rx) = mpsc::channel::<SupervisorCmd>();
    let cancel_tuning = Arc::new(AtomicBool::new(false));
    let relays = initial_cfg.all_relays();
    let snapshot = Arc::new(Mutex::new(UiSnapshot {
        status: TrayStatusKind::Stopped,
        is_connected: false,
        headline: "Stopped".to_string(),
        probe_line: "Not connected".to_string(),
        active_transport: "None".to_string(),
        network_key: current_network_key(),
        last_report: None,
        latency: None,
        previous_route: None,
        benchmark_results: Vec::new(),
        valorant_active: is_process_running("VALORANT-Win64-Shipping.exe"),
        valorant_isolate_torrents: initial_cfg.valorant_isolate_torrents,
        hybrid_tether_interface: initial_cfg.hybrid_tether_interface.clone(),
        mode: initial_cfg.mode,
        has_custom_relay: !relays.is_empty(),
        relay_count: relays.len(),
        toast: None,
    }));

    let snap_clone = Arc::clone(&snapshot);
    let cancel_clone = Arc::clone(&cancel_tuning);
    let handle = std::thread::spawn(move || {
        supervisor_loop(
            initial_cfg,
            paths,
            assets,
            auto_connect,
            rx,
            snap_clone,
            cancel_clone,
            on_ui_update,
        );
    });

    (tx, snapshot, cancel_tuning, handle)
}

#[allow(clippy::too_many_arguments)]
fn push_snapshot<F: Fn()>(
    snapshot: &SnapshotHandle,
    notify: &F,
    status: TrayStatusKind,
    is_connected: bool,
    headline: impl Into<String>,
    probe_line: impl Into<String>,
    active_transport: impl Into<String>,
    last_report: Option<ProbeReport>,
    latency: Option<LatencyStats>,
    valorant_active: bool,
    cfg: &Config,
    toast: Option<(String, String, bool)>,
) {
    let relays = cfg.all_relays();
    if let Ok(mut guard) = snapshot.lock() {
        guard.status = status;
        guard.is_connected = is_connected;
        guard.headline = headline.into();
        guard.probe_line = probe_line.into();
        guard.active_transport = active_transport.into();
        guard.network_key = current_network_key();
        if last_report.is_some() || status == TrayStatusKind::Stopped {
            guard.last_report = last_report;
        }
        if latency.is_some() || status == TrayStatusKind::Stopped {
            guard.latency = latency;
        }
        guard.valorant_active = valorant_active;
        guard.valorant_isolate_torrents = cfg.valorant_isolate_torrents;
        guard.hybrid_tether_interface = cfg.hybrid_tether_interface.clone();
        guard.mode = cfg.mode;
        guard.has_custom_relay = !relays.is_empty();
        guard.relay_count = relays.len();
        if toast.is_some() {
            guard.toast = toast;
        }
    }
    notify();
}

fn measure_latency_for_cfg(cfg: &Config) -> LatencyStats {
    cfg.targets
        .udp_stun
        .first()
        .map(|t| measure_stun_latency(t, 5, Duration::from_millis(900)))
        .unwrap_or_else(LatencyStats::unreachable)
}

fn supervisor_loop<F: Fn()>(
    mut cfg: Config,
    paths: AppPaths,
    assets: AssetStore,
    auto_connect: bool,
    rx: Receiver<SupervisorCmd>,
    snapshot: SnapshotHandle,
    cancel_tuning: Arc<AtomicBool>,
    notify: F,
) {
    let mut engine = match EngineHandle::new() {
        Ok(e) => e,
        Err(err) => {
            push_snapshot(
                &snapshot,
                &notify,
                TrayStatusKind::Warning,
                false,
                "Engine Init Failed",
                &err.clone(),
                "None",
                None,
                None,
                false,
                &cfg,
                Some(("Sidestep-GT Error".into(), err, true)),
            );
            return;
        }
    };

    let mut desired_connected = auto_connect;
    let mut active_plan: Option<CandidatePlan> = None;
    let mut dns_shield: Option<DnsShieldHandle> = None;
    let mut last_probe_at = Instant::now();
    let mut last_valorant_active = is_process_running("VALORANT-Win64-Shipping.exe");
    let has_winws = AssetStore::is_embedded("winws.exe") || assets.path_for("winws.exe").exists();

    let connect_and_tune = |engine: &mut EngineHandle,
                            dns_shield: &mut Option<DnsShieldHandle>,
                            cfg: &mut Config,
                            active_plan: &mut Option<CandidatePlan>,
                            benchmark_all: bool,
                            announce: bool,
                            valo_active: bool|
     -> bool {
        if let Ok(mut guard) = snapshot.lock() {
            if !guard.active_transport.is_empty()
                && guard.active_transport != "None"
                && guard.active_transport != "Searching..."
            {
                let prev_lat = guard
                    .latency
                    .as_ref()
                    .filter(|l| l.is_usable())
                    .map(|l| format!(" ({:.0} ms, {:.1} ms jitter, {:.0}% loss)", l.avg_rtt_ms, l.jitter_ms, l.loss_pct))
                    .unwrap_or_default();
                guard.previous_route = Some(format!("{}{}", guard.active_transport, prev_lat));
            }
        }
        let tuning_msg = if benchmark_all {
            "Benchmarking ping & jitter across all routes..."
        } else {
            "Probing best Traffic-Only route"
        };
        push_snapshot(
            &snapshot,
            &notify,
            TrayStatusKind::Tuning,
            false,
            "Tuning / Connecting...",
            tuning_msg,
            "Searching...",
            None,
            None,
            valo_active,
            cfg,
            None,
        );

        let net_key = current_network_key();
        let cached = if benchmark_all {
            None
        } else {
            cfg.network_cache.get(&net_key).cloned()
        };
        let ladder = build_candidate_ladder(cfg, cached.as_ref(), has_winws);
        let prev_plan = active_plan.clone();
        let probe_timeout = Duration::from_secs(3);

        cancel_tuning.store(false, Ordering::Relaxed);
        let _ = ensure_dns_shield_if_needed(dns_shield, &paths.data_dir);
        let result = run_tuning_ladder(
            &ladder,
            cfg,
            benchmark_all,
            Some(cancel_tuning.as_ref()),
            |plan| engine.start_plan(plan, cfg, &paths, &assets),
            || run_full_probe(&cfg.targets, probe_timeout),
            || measure_latency_for_cfg(cfg),
        );

        match result {
            TuneResult::Cancelled => {
                engine.stop();
                if let Some(mut dns) = dns_shield.take() {
                    dns.stop();
                }
                *active_plan = None;
                push_snapshot(
                    &snapshot,
                    &notify,
                    TrayStatusKind::Stopped,
                    false,
                    "Stopped",
                    "Traffic-Only tunnel is off",
                    "None",
                    None,
                    None,
                    valo_active,
                    cfg,
                    None,
                );
                false
            }
            TuneResult::Found {
                plan,
                report,
                latency,
                partial,
                benchmark_entries,
            } => {
                if let Ok(mut guard) = snapshot.lock() {
                    guard.benchmark_results = benchmark_entries;
                }
                let mut desc = plan.describe(cfg);
                if dns_shield.is_some() {
                    desc.push_str(" + DNS Shield");
                }
                let (ttl, fooling) = match &plan {
                    CandidatePlan::DirectDpi { ttl, fooling } => (*ttl, fooling.clone()),
                    _ => (3, "badsum".to_string()),
                };
                let ep_idx = match &plan {
                    CandidatePlan::WarpMasque { endpoint_index, .. } => *endpoint_index,
                    CandidatePlan::CustomRelay { relay_index } => *relay_index,
                    _ => 0,
                };
                cfg.network_cache.insert(
                    net_key,
                    NetworkCacheEntry {
                        winning_mode: plan.mode(),
                        endpoint_index: ep_idx,
                        dpi_ttl: ttl,
                        dpi_fooling: fooling,
                    },
                );
                let _ = cfg.save(&paths.config_path);
                *active_plan = Some(plan);

                let status_kind = if partial {
                    TrayStatusKind::Warning
                } else {
                    TrayStatusKind::Connected
                };
                let headline = if partial {
                    format!("Partial: {desc}")
                } else {
                    format!("Connected: {desc}")
                };
                let lat_line = latency
                    .as_ref()
                    .map(|l| format!(" | {}", l.summary()))
                    .unwrap_or_default();
                let toast = if announce {
                    Some((
                        "Sidestep-GT Connected".to_string(),
                        format!("{desc}\n{}{lat_line}", report.summary()),
                        partial,
                    ))
                } else {
                    None
                };
                push_snapshot(
                    &snapshot,
                    &notify,
                    status_kind,
                    true,
                    headline,
                    report.summary(),
                    desc,
                    Some(report),
                    latency,
                    valo_active,
                    cfg,
                    toast,
                );
                true
            }
            TuneResult::Failed {
                last_report: _,
                reason,
                benchmark_entries,
            } => {
                if let Ok(mut guard) = snapshot.lock() {
                    guard.benchmark_results = benchmark_entries;
                }
                engine.stop();
                if let Some(prev) = prev_plan {
                    if engine.start_plan(&prev, cfg, &paths, &assets).is_ok() {
                        *active_plan = Some(prev.clone());
                        let prev_desc = prev.describe(cfg);
                        push_snapshot(
                            &snapshot,
                            &notify,
                            TrayStatusKind::Warning,
                            true,
                            format!("Restored: {prev_desc}"),
                            &reason,
                            prev_desc,
                            None,
                            None,
                            valo_active,
                            cfg,
                            Some((
                                "Sidestep-GT Warning".into(),
                                format!("Tuning failed; restored previous route. {reason}"),
                                true,
                            )),
                        );
                        return true;
                    }
                }
                *active_plan = None;
                if let Some(mut dns) = dns_shield.take() {
                    dns.stop();
                }
                let baseline_report = run_full_probe(&cfg.targets, Duration::from_secs(2));
                let diag_reason = if cfg.all_relays().is_empty() && cfg.mode != BypassMode::DirectDpiOnly {
                    format!(
                        "{reason} (Direct network: {} — add a port-443 Custom Relay or try Direct DPI Only for web/stores).",
                        baseline_report.summary()
                    )
                } else {
                    reason
                };
                push_snapshot(
                    &snapshot,
                    &notify,
                    TrayStatusKind::Warning,
                    false,
                    "Blocked / Connection Failed",
                    &diag_reason.clone(),
                    "None",
                    Some(baseline_report),
                    None,
                    valo_active,
                    cfg,
                    Some(("Sidestep-GT Blocked".into(), diag_reason, true)),
                );
                false
            }
        }
    };

    if desired_connected {
        desired_connected = connect_and_tune(
            &mut engine,
            &mut dns_shield,
            &mut cfg,
            &mut active_plan,
            false,
            true,
            last_valorant_active,
        );
        last_probe_at = Instant::now();
    }

    loop {
        let wait_for = if desired_connected {
            let interval = Duration::from_secs(cfg.probe_interval_secs.max(15));
            interval
                .saturating_sub(last_probe_at.elapsed())
                .min(Duration::from_secs(3))
        } else {
            Duration::from_secs(3)
        };

        match rx.recv_timeout(wait_for) {
            Ok(cmd) => match cmd {
                SupervisorCmd::Shutdown => {
                    engine.stop();
                    if let Some(mut dns) = dns_shield.take() {
                        dns.stop();
                    }
                    break;
                }
                SupervisorCmd::Toggle => {
                    if desired_connected {
                        desired_connected = false;
                        active_plan = None;
                        engine.stop();
                        if let Some(mut dns) = dns_shield.take() {
                            dns.stop();
                        }
                        push_snapshot(
                            &snapshot,
                            &notify,
                            TrayStatusKind::Stopped,
                            false,
                            "Stopped",
                            "Traffic-Only tunnel is off",
                            "None",
                            None,
                            None,
                            last_valorant_active,
                            &cfg,
                            None,
                        );
                    } else {
                        desired_connected = connect_and_tune(
                            &mut engine,
                            &mut dns_shield,
                            &mut cfg,
                            &mut active_plan,
                            false,
                            true,
                            last_valorant_active,
                        );
                        last_probe_at = Instant::now();
                    }
                }
                SupervisorCmd::SetMode(new_mode) => {
                    cfg.mode = new_mode;
                    let _ = cfg.save(&paths.config_path);
                    if desired_connected {
                        desired_connected = connect_and_tune(
                            &mut engine,
                            &mut dns_shield,
                            &mut cfg,
                            &mut active_plan,
                            false,
                            true,
                            last_valorant_active,
                        );
                        last_probe_at = Instant::now();
                    } else {
                        push_snapshot(
                            &snapshot,
                            &notify,
                            TrayStatusKind::Stopped,
                            false,
                            format!("Stopped (Mode: {})", new_mode.label()),
                            "Ready to connect",
                            "None",
                            None,
                            None,
                            last_valorant_active,
                            &cfg,
                            None,
                        );
                    }
                }
                SupervisorCmd::SetCustomRelay(uri) => {
                    cfg.add_relay(uri);
                    if cfg.mode != BypassMode::CustomRelay && cfg.mode != BypassMode::Auto {
                        cfg.mode = BypassMode::CustomRelay;
                    }
                    let _ = cfg.save(&paths.config_path);
                    desired_connected = connect_and_tune(
                        &mut engine,
                        &mut dns_shield,
                        &mut cfg,
                        &mut active_plan,
                        true,
                        true,
                        last_valorant_active,
                    );
                    last_probe_at = Instant::now();
                }
                SupervisorCmd::ClearCustomRelay => {
                    cfg.clear_relays();
                    if cfg.mode == BypassMode::CustomRelay {
                        cfg.mode = BypassMode::Auto;
                    }
                    let _ = cfg.save(&paths.config_path);
                    if desired_connected {
                        desired_connected = connect_and_tune(
                            &mut engine,
                            &mut dns_shield,
                            &mut cfg,
                            &mut active_plan,
                            false,
                            true,
                            last_valorant_active,
                        );
                        last_probe_at = Instant::now();
                    } else {
                        push_snapshot(
                            &snapshot,
                            &notify,
                            TrayStatusKind::Stopped,
                            false,
                            "Custom Relays Cleared",
                            "Ready to connect",
                            "None",
                            None,
                            None,
                            last_valorant_active,
                            &cfg,
                            None,
                        );
                    }
                }
                SupervisorCmd::RetuneNow => {
                    desired_connected = connect_and_tune(
                        &mut engine,
                        &mut dns_shield,
                        &mut cfg,
                        &mut active_plan,
                        false,
                        true,
                        last_valorant_active,
                    );
                    last_probe_at = Instant::now();
                }
                SupervisorCmd::BenchmarkBestRoute => {
                    desired_connected = connect_and_tune(
                        &mut engine,
                        &mut dns_shield,
                        &mut cfg,
                        &mut active_plan,
                        true,
                        true,
                        last_valorant_active,
                    );
                    last_probe_at = Instant::now();
                }
                SupervisorCmd::ProbeNow => {
                    let report: ProbeReport =
                        run_full_probe(&cfg.targets, Duration::from_secs(3));
                    let lat = measure_latency_for_cfg(&cfg);
                    let summary = report.summary();
                    let active_ok = desired_connected && engine.is_running();
                    let status_kind = if active_ok {
                        if report.all_passed() {
                            TrayStatusKind::Connected
                        } else {
                            TrayStatusKind::Warning
                        }
                    } else {
                        TrayStatusKind::Stopped
                    };
                    let head = if engine.active_label().is_empty() {
                        "Probe Result (Stopped)".to_string()
                    } else {
                        format!("Active: {}", engine.active_label())
                    };
                    let active_t = if engine.active_label().is_empty() {
                        "None".to_string()
                    } else {
                        engine.active_label().to_string()
                    };
                    push_snapshot(
                        &snapshot,
                        &notify,
                        status_kind,
                        active_ok,
                        head,
                        summary.clone(),
                        active_t,
                        Some(report.clone()),
                        Some(lat.clone()),
                        last_valorant_active,
                        &cfg,
                        Some((
                            "Sidestep-GT Probe".into(),
                            format!("{summary}\n{}", lat.summary()),
                            !report.all_passed(),
                        )),
                    );
                    last_probe_at = Instant::now();
                }
                SupervisorCmd::ToggleValorantIsolate => {
                    cfg.valorant_isolate_torrents = !cfg.valorant_isolate_torrents;
                    let _ = cfg.save(&paths.config_path);
                    if desired_connected
                        && matches!(active_plan, Some(CandidatePlan::CustomRelay { .. }))
                    {
                        if let Some(plan) = active_plan.clone() {
                            let _ = engine.start_plan(&plan, &cfg, &paths, &assets);
                        }
                    }
                    if let Ok(mut g) = snapshot.lock() {
                        g.valorant_isolate_torrents = cfg.valorant_isolate_torrents;
                    }
                    notify();
                }
                SupervisorCmd::CycleTetherInterface => {
                    let ifaces = list_physical_interfaces();
                    cfg.hybrid_tether_interface = match (&cfg.hybrid_tether_interface, ifaces.is_empty()) {
                        (_, true) => None,
                        (None, false) => Some(ifaces[0].clone()),
                        (Some(curr), false) => {
                            let pos = ifaces.iter().position(|x| x == curr);
                            match pos {
                                Some(i) if i + 1 < ifaces.len() => Some(ifaces[i + 1].clone()),
                                Some(_) => None,
                                None => Some(ifaces[0].clone()),
                            }
                        }
                    };
                    let _ = cfg.save(&paths.config_path);
                    if desired_connected
                        && matches!(active_plan, Some(CandidatePlan::CustomRelay { .. }))
                    {
                        if let Some(plan) = active_plan.clone() {
                            let _ = engine.start_plan(&plan, &cfg, &paths, &assets);
                        }
                    }
                    if let Ok(mut g) = snapshot.lock() {
                        g.hybrid_tether_interface = cfg.hybrid_tether_interface.clone();
                    }
                    notify();
                }
            },
            Err(RecvTimeoutError::Timeout) => {
                let valo_now = is_process_running("VALORANT-Win64-Shipping.exe");
                if valo_now != last_valorant_active {
                    last_valorant_active = valo_now;
                    if desired_connected
                        && cfg.valorant_isolate_torrents
                        && matches!(active_plan, Some(CandidatePlan::CustomRelay { .. }))
                    {
                        if let Some(plan) = active_plan.clone() {
                            let _ = engine.start_plan(&plan, &cfg, &paths, &assets);
                        }
                    }
                    if let Ok(mut g) = snapshot.lock() {
                        g.valorant_active = valo_now;
                    }
                    notify();
                }

                if !desired_connected {
                    continue;
                }
                let interval = Duration::from_secs(cfg.probe_interval_secs.max(15));
                if !engine.is_running() {
                    desired_connected = connect_and_tune(
                        &mut engine,
                        &mut dns_shield,
                        &mut cfg,
                        &mut active_plan,
                        false,
                        false,
                        last_valorant_active,
                    );
                    last_probe_at = Instant::now();
                } else if last_probe_at.elapsed() >= interval {
                    let _ = ensure_dns_shield_if_needed(&mut dns_shield, &paths.data_dir);
                    let report = run_full_probe(&cfg.targets, Duration::from_secs(3));
                    let lat = measure_latency_for_cfg(&cfg);
                    last_probe_at = Instant::now();
                    if report.game_and_web_passed() {
                        let status_kind = if report.all_passed() {
                            TrayStatusKind::Connected
                        } else {
                            TrayStatusKind::Warning
                        };
                        let active_label = if dns_shield.is_some() {
                            format!("{} + DNS Shield", engine.active_label())
                        } else {
                            engine.active_label().to_string()
                        };
                        push_snapshot(
                            &snapshot,
                            &notify,
                            status_kind,
                            true,
                            format!("Connected: {active_label}"),
                            report.summary(),
                            active_label,
                            Some(report),
                            Some(lat),
                            last_valorant_active,
                            &cfg,
                            None,
                        );
                    } else {
                        desired_connected = connect_and_tune(
                            &mut engine,
                            &mut dns_shield,
                            &mut cfg,
                            &mut active_plan,
                            false,
                            true,
                            last_valorant_active,
                        );
                    }
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                engine.stop();
                if let Some(mut dns) = dns_shield.take() {
                    dns.stop();
                }
                break;
            }
        }
    }
}
