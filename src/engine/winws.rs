use std::path::Path;

pub fn build_winws_args(bin_dir: &Path, ttl: u8, fooling: &str, qbit_port: u16) -> Vec<String> {
    let ttl_clamped = ttl.clamp(1, 12);
    let mut udp_ports = vec![
        "443".to_string(),
        "3478".to_string(),
        "19302".to_string(),
        "6881".to_string(),
        "6969".to_string(),
        "50000-50100".to_string(),
    ];
    if !(50000..=50100).contains(&qbit_port) && qbit_port != 6881 && qbit_port != 6969 {
        udp_ports.push(qbit_port.to_string());
    }

    let mut args = vec![
        "--wf-tcp=80,443,2053,2083,2087,2096,2099,5222,5223,6969,1337,8080,8393-8400,8443"
            .to_string(),
        format!("--wf-udp={}", udp_ports.join(",")),
        "--filter-tcp=80,443,2053,2083,2087,2096,2099,5222,5223,6969,1337,8080,8393-8400,8443"
            .to_string(),
        "--dpi-desync=fake,multidisorder".to_string(),
        "--dpi-desync-split-pos=midsld".to_string(),
        format!("--dpi-desync-ttl={ttl_clamped}"),
        format!("--dpi-desync-fooling={fooling}"),
    ];

    let tls_bin = bin_dir.join("tls_clienthello_www_google_com.bin");
    if tls_bin.exists() {
        args.push(format!("--dpi-desync-fake-tls={}", tls_bin.to_string_lossy()));
    }

    args.extend([
        "--new".to_string(),
        "--filter-udp=443".to_string(),
        "--filter-l7=quic".to_string(),
        "--dpi-desync=fake".to_string(),
        format!("--dpi-desync-ttl={ttl_clamped}"),
        "--dpi-desync-repeats=6".to_string(),
    ]);

    let quic_bin = bin_dir.join("quic_initial_www_google_com.bin");
    if quic_bin.exists() {
        args.push(format!("--dpi-desync-fake-quic={}", quic_bin.to_string_lossy()));
    }

    args.extend([
        "--new".to_string(),
        "--filter-udp=3478,19302,50000-50100".to_string(),
        "--filter-l7=stun,discord".to_string(),
        "--dpi-desync=fake".to_string(),
        format!("--dpi-desync-ttl={ttl_clamped}"),
        "--dpi-desync-repeats=6".to_string(),
        "--new".to_string(),
        format!("--filter-udp=6881,6969,{qbit_port}"),
        "--filter-l7=dht".to_string(),
        "--dpi-desync=fake".to_string(),
        format!("--dpi-desync-ttl={ttl_clamped}"),
        "--dpi-desync-repeats=4".to_string(),
    ]);

    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_multi_rule_winws_args_with_clamped_ttl() {
        let args = build_winws_args(Path::new("C:\\bin"), 4, "badsum", 50600);
        assert!(args.iter().any(|a| a == "--dpi-desync-ttl=4"));
        assert!(args.iter().any(|a| a == "--dpi-desync-fooling=badsum"));
        assert!(args.iter().any(|a| a.contains("5223")));
        assert!(args.iter().any(|a| a == "--filter-l7=dht"));
        assert!(!args.iter().any(|a| a.contains("utp")));
        assert!(args.iter().any(|a| a == "--filter-l7=stun,discord"));
        assert_eq!(args.iter().filter(|a| *a == "--new").count(), 3);
    }
}
