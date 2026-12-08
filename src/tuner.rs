use crate::config::{BypassMode, Config, NetworkCacheEntry};
use crate::probe::latency::LatencyStats;
use crate::probe::{ProbeOutcome, ProbeReport};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CandidatePlan {
    WarpMasque { http2: bool, endpoint_index: usize },
    CustomRelay { relay_index: usize },
    DirectDpi { ttl: u8, fooling: String },
}

impl CandidatePlan {
    pub fn mode(&self) -> BypassMode {
        match self {
            CandidatePlan::WarpMasque { http2: false, .. } => BypassMode::WarpMasqueQuic,
            CandidatePlan::WarpMasque { http2: true, .. } => BypassMode::WarpMasqueHttp2,
            CandidatePlan::CustomRelay { .. } => BypassMode::CustomRelay,
            CandidatePlan::DirectDpi { .. } => BypassMode::DirectDpiOnly,
        }
    }

    pub fn is_low_jitter_tier(&self) -> bool {
        matches!(
            self,
            CandidatePlan::WarpMasque { http2: false, .. } | CandidatePlan::CustomRelay { .. }
        )
    }

    pub fn describe(&self, cfg: &Config) -> String {
        match self {
            CandidatePlan::WarpMasque {
                http2,
                endpoint_index,
            } => {
                let ep = cfg
                    .masque_endpoints
                    .get(*endpoint_index)
                    .map(|e| format!("{}:{} ({})", e.ip, e.port, e.sni))
                    .unwrap_or_else(|| "default".to_string());
                let proto = if *http2 { "HTTP/2 TCP 443" } else { "HTTP/3 QUIC" };
                format!("WARP MASQUE [{proto}] -> {ep}")
            }
            CandidatePlan::CustomRelay { relay_index } => {
                let total = cfg.all_relays().len().max(1);
                format!("Custom Relay #{}/{} (sing-box Traffic-Only TUN)", relay_index + 1, total)
            }
            CandidatePlan::DirectDpi { ttl, fooling } => {
                format!("Direct DPI (winws TTL={ttl}, fooling={fooling})")
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteBenchmarkStatus {
    Selected,
    Slower,
    Congested,
    Blocked,
}

impl RouteBenchmarkStatus {
    pub fn label(self) -> &'static str {
        match self {
            RouteBenchmarkStatus::Selected => "Selected",
            RouteBenchmarkStatus::Slower => "Slower",
            RouteBenchmarkStatus::Congested => "Congested",
            RouteBenchmarkStatus::Blocked => "Blocked",
        }
    }
}

#[derive(Debug, Clone)]
pub struct RouteBenchmarkEntry {
    pub label: String,
    pub latency: Option<LatencyStats>,
    pub status: RouteBenchmarkStatus,
}

#[derive(Debug, Clone)]
pub enum TuneResult {
    Found {
        plan: CandidatePlan,
        report: ProbeReport,
        latency: Option<LatencyStats>,
        partial: bool,
        benchmark_entries: Vec<RouteBenchmarkEntry>,
    },
    Failed {
        #[allow(dead_code)]
        last_report: Option<ProbeReport>,
        reason: String,
        benchmark_entries: Vec<RouteBenchmarkEntry>,
    },
    Cancelled,
}

pub fn build_candidate_ladder(
    cfg: &Config,
    cached: Option<&NetworkCacheEntry>,
    has_winws: bool,
) -> Vec<CandidatePlan> {
    let mut list = Vec::new();
    let relays = cfg.all_relays();

    if let Some(entry) = cached {
        let matches_mode = cfg.mode == BypassMode::Auto || cfg.mode == entry.winning_mode;
        if matches_mode {
            match entry.winning_mode {
                BypassMode::WarpMasqueQuic => list.push(CandidatePlan::WarpMasque {
                    http2: false,
                    endpoint_index: entry.endpoint_index.min(cfg.masque_endpoints.len().saturating_sub(1)),
                }),
                BypassMode::WarpMasqueHttp2 => list.push(CandidatePlan::WarpMasque {
                    http2: true,
                    endpoint_index: entry.endpoint_index.min(cfg.masque_endpoints.len().saturating_sub(1)),
                }),
                BypassMode::CustomRelay if !relays.is_empty() => {
                    list.push(CandidatePlan::CustomRelay {
                        relay_index: entry.endpoint_index.min(relays.len().saturating_sub(1)),
                    });
                }
                BypassMode::DirectDpiOnly if has_winws => {
                    list.push(CandidatePlan::DirectDpi {
                        ttl: entry.dpi_ttl.clamp(1, 12),
                        fooling: entry.dpi_fooling.clone(),
                    });
                }
                _ => {}
            }
        }
    }

    let mut push_unique = |plan: CandidatePlan| {
        if !list.contains(&plan) {
            list.push(plan);
        }
    };

    match cfg.mode {
        BypassMode::Auto => {
            for idx in 0..cfg.masque_endpoints.len() {
                push_unique(CandidatePlan::WarpMasque {
                    http2: false,
                    endpoint_index: idx,
                });
            }
            for idx in 0..relays.len() {
                push_unique(CandidatePlan::CustomRelay { relay_index: idx });
            }
            for idx in 0..cfg.masque_endpoints.len() {
                push_unique(CandidatePlan::WarpMasque {
                    http2: true,
                    endpoint_index: idx,
                });
            }
            // Note: Auto mode intentionally avoids falling back to DirectDpi (WinDivert64.sys)
            // because Riot Vanguard rejects active WinDivert drivers during Valorant gameplay.
        }
        BypassMode::WarpMasqueQuic => {
            for idx in 0..cfg.masque_endpoints.len() {
                push_unique(CandidatePlan::WarpMasque {
                    http2: false,
                    endpoint_index: idx,
                });
            }
        }
        BypassMode::WarpMasqueHttp2 => {
            for idx in 0..cfg.masque_endpoints.len() {
                push_unique(CandidatePlan::WarpMasque {
                    http2: true,
                    endpoint_index: idx,
                });
            }
        }
        BypassMode::CustomRelay => {
            for idx in 0..relays.len() {
                push_unique(CandidatePlan::CustomRelay { relay_index: idx });
            }
        }
        BypassMode::DirectDpiOnly => {
            if has_winws {
                for fooling in ["md5sig", "badsum", "badseq"] {
                    for ttl in 1..=12 {
                        push_unique(CandidatePlan::DirectDpi {
                            ttl,
                            fooling: fooling.to_string(),
                        });
                    }
                }
            }
        }
    }

    list
}

/// Evaluates candidate routes. When `benchmark_all_low_jitter` is true (ExitLag-style
/// Game Boost benchmark), tests all passing low-jitter routes (QUIC + Custom Relays)
/// and selects the one with the lowest ping/jitter/loss score.
pub fn run_tuning_ladder<S, P, L>(
    candidates: &[CandidatePlan],
    cfg: &Config,
    benchmark_all_low_jitter: bool,
    cancel: Option<&AtomicBool>,
    mut start_candidate: S,
    mut probe_fn: P,
    mut latency_fn: L,
) -> TuneResult
where
    S: FnMut(&CandidatePlan) -> Result<(), String>,
    P: FnMut() -> ProbeReport,
    L: FnMut() -> LatencyStats,
{
    let mut best_full: Option<(CandidatePlan, ProbeReport, LatencyStats)> = None;
    let mut best_partial: Option<(CandidatePlan, ProbeReport, Option<LatencyStats>)> = None;
    let mut last_report: Option<ProbeReport> = None;
    let mut last_error: Option<String> = None;
    let mut records: Vec<(CandidatePlan, Option<LatencyStats>, bool)> = Vec::new();

    for plan in candidates {
        if cancel.is_some_and(|f| f.load(Ordering::Relaxed)) {
            return TuneResult::Cancelled;
        }
        // Once we already found a passing low-jitter route, don't degrade into HTTP/2 fallback
        if best_full.is_some() && !plan.is_low_jitter_tier() {
            break;
        }

        if let Err(err) = start_candidate(plan) {
            last_error = Some(err);
            records.push((plan.clone(), None, false));
            continue;
        }

        if cancel.is_some_and(|f| f.load(Ordering::Relaxed)) {
            return TuneResult::Cancelled;
        }

        let report = probe_fn();
        if report.all_passed() {
            let stats = latency_fn();
            let replace = match &best_full {
                None => true,
                Some((_, _, prev_stats)) => stats.route_score() < prev_stats.route_score(),
            };
            if replace {
                best_full = Some((plan.clone(), report, stats.clone()));
            }
            records.push((plan.clone(), Some(stats), true));
            if !benchmark_all_low_jitter || !plan.is_low_jitter_tier() {
                break;
            }
            continue;
        }

        if report.game_and_web_passed() && best_partial.is_none() {
            let stats = latency_fn();
            records.push((plan.clone(), Some(stats.clone()), true));
            best_partial = Some((plan.clone(), report.clone(), Some(stats)));
        } else if report.tls == ProbeOutcome::Passed && best_partial.is_none() {
            records.push((plan.clone(), None, false));
            best_partial = Some((plan.clone(), report.clone(), None));
        } else {
            records.push((plan.clone(), None, false));
        }
        last_report = Some(report);
    }

    let finalize_entries = |winner: Option<&CandidatePlan>| -> Vec<RouteBenchmarkEntry> {
        records
            .iter()
            .map(|(plan, lat, passed)| {
                let status = if winner == Some(plan) {
                    RouteBenchmarkStatus::Selected
                } else if !*passed {
                    RouteBenchmarkStatus::Blocked
                } else if let Some(l) = lat {
                    if l.loss_pct > 0.0 || l.jitter_ms > 15.0 {
                        RouteBenchmarkStatus::Congested
                    } else {
                        RouteBenchmarkStatus::Slower
                    }
                } else {
                    RouteBenchmarkStatus::Slower
                };
                RouteBenchmarkEntry {
                    label: plan.describe(cfg),
                    latency: lat.clone(),
                    status,
                }
            })
            .collect()
    };

    if let Some((plan, report, stats)) = best_full {
        let benchmark_entries = finalize_entries(Some(&plan));
        // If benchmarking tested additional endpoints after the best one, re-activate the winner
        if benchmark_all_low_jitter {
            let _ = start_candidate(&plan);
        }
        return TuneResult::Found {
            plan,
            report,
            latency: Some(stats),
            partial: false,
            benchmark_entries,
        };
    }

    if let Some((plan, report, stats)) = best_partial {
        let benchmark_entries = finalize_entries(Some(&plan));
        if benchmark_all_low_jitter {
            let _ = start_candidate(&plan);
        }
        return TuneResult::Found {
            plan,
            report,
            latency: stats,
            partial: true,
            benchmark_entries,
        };
    }

    let benchmark_entries = finalize_entries(None);
    let reason = if let Some(rep) = &last_report {
        if rep.tls == ProbeOutcome::PortOrIpBlocked && rep.stun == ProbeOutcome::PortOrIpBlocked {
            "Campus firewall is blocking endpoints by IP/Port (import a port-443 custom relay URI or use USB-tether split)."
                .to_string()
        } else {
            format!("All bypass candidates failed ({})", rep.summary())
        }
    } else {
        last_error.unwrap_or_else(|| "No runnable bypass candidates configured.".to_string())
    };

    TuneResult::Failed {
        last_report,
        reason,
        benchmark_entries,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ladder_puts_cached_first_and_excludes_windivert_from_auto() {
        let mut cfg = Config::default();
        cfg.add_relay("vless://uuid@1.2.3.4:443".into());
        let cached = NetworkCacheEntry {
            winning_mode: BypassMode::WarpMasqueHttp2,
            endpoint_index: 1,
            dpi_ttl: 3,
            dpi_fooling: "badsum".into(),
        };

        let ladder = build_candidate_ladder(&cfg, Some(&cached), true);
        assert_eq!(
            ladder[0],
            CandidatePlan::WarpMasque {
                http2: true,
                endpoint_index: 1
            }
        );
        assert!(ladder.contains(&CandidatePlan::CustomRelay { relay_index: 0 }));
        assert!(!ladder.iter().any(|p| matches!(p, CandidatePlan::DirectDpi { .. })));

        let mut dpi_cfg = Config::default();
        dpi_cfg.mode = BypassMode::DirectDpiOnly;
        let dpi_ladder = build_candidate_ladder(&dpi_cfg, None, true);
        assert!(dpi_ladder.contains(&CandidatePlan::DirectDpi {
            ttl: 12,
            fooling: "badseq".into()
        }));
    }

    #[test]
    fn benchmark_picks_lowest_score_low_jitter_candidate() {
        let mut cfg = Config::default();
        cfg.add_relay("vless://uuid@1.2.3.4:443".into());
        let ladder = build_candidate_ladder(&cfg, None, false);

        let mut started = Vec::new();
        let res = run_tuning_ladder(
            &ladder,
            &cfg,
            true,
            None,
            |p| {
                started.push(p.clone());
                Ok(())
            },
            || ProbeReport {
                tls: ProbeOutcome::Passed,
                stun: ProbeOutcome::Passed,
                torrent: ProbeOutcome::Passed,
            },
            {
                let mut call = 0usize;
                move || {
                    call += 1;
                    // Candidate 1 is congested (high jitter), Candidate 4 (CustomRelay) is clean & fastest
                    if call == 1 {
                        LatencyStats {
                            avg_rtt_ms: 40.0,
                            min_rtt_ms: 25.0,
                            jitter_ms: 22.0,
                            loss_pct: 0.0,
                            samples: 5,
                        }
                    } else if call == 4 {
                        LatencyStats {
                            avg_rtt_ms: 28.0,
                            min_rtt_ms: 26.0,
                            jitter_ms: 1.0,
                            loss_pct: 0.0,
                            samples: 5,
                        }
                    } else {
                        LatencyStats {
                            avg_rtt_ms: 68.0,
                            min_rtt_ms: 60.0,
                            jitter_ms: 6.0,
                            loss_pct: 0.0,
                            samples: 5,
                        }
                    }
                }
            },
        );

        match res {
            TuneResult::Found {
                plan,
                latency,
                benchmark_entries,
                ..
            } => {
                assert_eq!(plan, CandidatePlan::CustomRelay { relay_index: 0 });
                assert_eq!(latency.unwrap().avg_rtt_ms, 28.0);
                assert_eq!(benchmark_entries.len(), 4);
                assert_eq!(benchmark_entries[0].status, RouteBenchmarkStatus::Congested);
                assert_eq!(benchmark_entries[1].status, RouteBenchmarkStatus::Slower);
                assert_eq!(benchmark_entries[3].status, RouteBenchmarkStatus::Selected);
                // Last start call should have re-activated the winning CustomRelay
                assert_eq!(
                    started.last().unwrap(),
                    &CandidatePlan::CustomRelay { relay_index: 0 }
                );
            }
            other => panic!("unexpected result: {other:?}"),
        }
    }

    #[test]
    fn tuning_stops_immediately_when_cancelled() {
        let cfg = Config::default();
        let ladder = build_candidate_ladder(&cfg, None, false);
        let cancel = AtomicBool::new(true);
        let mut started = 0usize;
        let res = run_tuning_ladder(
            &ladder,
            &cfg,
            false,
            Some(&cancel),
            |_| {
                started += 1;
                Ok(())
            },
            || ProbeReport {
                tls: ProbeOutcome::Passed,
                stun: ProbeOutcome::Passed,
                torrent: ProbeOutcome::Passed,
            },
            LatencyStats::unreachable,
        );
        assert!(matches!(res, TuneResult::Cancelled));
        assert_eq!(started, 0);
    }
}
