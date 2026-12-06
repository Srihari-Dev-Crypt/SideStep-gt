use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct ParsedUri {
    pub scheme: String,
    pub userinfo: String,
    pub host: String,
    pub port: u16,
    pub params: HashMap<String, String>,
    #[allow(dead_code)]
    pub tag: String,
}

pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(val) = u8::from_str_radix(&input[i + 1..i + 3], 16) {
                out.push(val);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

pub fn decode_base64_str(input: &str) -> Result<String, String> {
    let clean: String = input
        .trim()
        .chars()
        .filter(|&c| c != '\r' && c != '\n')
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            other => other,
        })
        .collect();
    let pad = (4 - (clean.len() % 4)) % 4;
    let padded = format!("{clean}{}", "=".repeat(pad));

    let mut out = Vec::new();
    let table = |b: u8| -> Result<u8, String> {
        match b {
            b'A'..=b'Z' => Ok(b - b'A'),
            b'a'..=b'z' => Ok(b - b'a' + 26),
            b'0'..=b'9' => Ok(b - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err("Invalid base64 character".to_string()),
        }
    };

    let bytes = padded.as_bytes();
    if bytes.len() % 4 != 0 {
        return Err("Invalid base64 length".to_string());
    }
    for chunk in bytes.chunks_exact(4) {
        let a = table(chunk[0])?;
        let b = table(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = table(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = table(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
    }
    String::from_utf8(out).map_err(|_| "Base64 payload is not UTF-8".to_string())
}

pub fn parse_proxy_uri(raw: &str) -> Result<ParsedUri, String> {
    let trimmed = raw.trim();
    let (scheme, rest) = trimmed
        .split_once("://")
        .ok_or_else(|| "URI must contain scheme://".to_string())?;
    let scheme = scheme.to_ascii_lowercase();

    let (without_frag, tag) = match rest.split_once('#') {
        Some((l, r)) => (l, percent_decode(r)),
        None => (rest, String::new()),
    };

    let (authority_and_path, query) = match without_frag.split_once('?') {
        Some((l, r)) => (l, r),
        None => (without_frag, ""),
    };

    let authority = authority_and_path.split('/').next().unwrap_or(authority_and_path);

    let (userinfo, hostport) = if let Some((u, hp)) = authority.rsplit_once('@') {
        (percent_decode(u), hp)
    } else if scheme == "ss" {
        // SIP002 or legacy ss://base64(method:pass@host:port)
        let decoded = decode_base64_str(authority)?;
        let (u, hp) = decoded
            .rsplit_once('@')
            .ok_or_else(|| "Invalid ss:// URI format".to_string())?;
        return Ok(ParsedUri {
            scheme,
            userinfo: u.to_string(),
            host: hp.rsplit_once(':').map(|x| x.0).unwrap_or(hp).to_string(),
            port: hp
                .rsplit_once(':')
                .and_then(|x| x.1.parse::<u16>().ok())
                .unwrap_or(8388),
            params: parse_query(query),
            tag,
        });
    } else {
        return Err("URI missing userinfo@host:port".to_string());
    };

    let (host, port_str) = if hostport.starts_with('[') {
        let end = hostport
            .find(']')
            .ok_or_else(|| "Unclosed IPv6 host".to_string())?;
        let h = &hostport[1..end];
        let p = hostport[end + 1..]
            .strip_prefix(':')
            .ok_or_else(|| "Missing port".to_string())?;
        (h.to_string(), p)
    } else {
        let (h, p) = hostport
            .rsplit_once(':')
            .ok_or_else(|| "Missing :port".to_string())?;
        (h.to_string(), p)
    };

    let port = port_str
        .parse::<u16>()
        .map_err(|_| format!("Invalid port '{port_str}'"))?;

    Ok(ParsedUri {
        scheme,
        userinfo,
        host,
        port,
        params: parse_query(query),
        tag,
    })
}

fn parse_query(query: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        if let Some((k, v)) = pair.split_once('=') {
            map.insert(percent_decode(k), percent_decode(v));
        } else {
            map.insert(percent_decode(pair), String::new());
        }
    }
    map
}

pub fn uri_to_singbox_outbound(raw_uri: &str) -> Result<Value, String> {
    let u = parse_proxy_uri(raw_uri)?;
    match u.scheme.as_str() {
        "vless" => {
            let security = u.params.get("security").map(|s| s.as_str()).unwrap_or("tls");
            let sni = u
                .params
                .get("sni")
                .cloned()
                .unwrap_or_else(|| u.host.clone());
            let fp = u
                .params
                .get("fp")
                .cloned()
                .unwrap_or_else(|| "chrome".to_string());

            let mut out = json!({
                "type": "vless",
                "tag": "proxy",
                "server": u.host,
                "server_port": u.port,
                "uuid": u.userinfo,
            });

            if let Some(flow) = u.params.get("flow").filter(|f| !f.is_empty()) {
                out["flow"] = json!(flow);
            }

            if security == "reality" {
                let pbk = u
                    .params
                    .get("pbk")
                    .cloned()
                    .ok_or_else(|| "VLESS Reality URI missing pbk parameter".to_string())?;
                let sid = u.params.get("sid").cloned().unwrap_or_default();
                out["tls"] = json!({
                    "enabled": true,
                    "server_name": sni,
                    "utls": { "enabled": true, "fingerprint": fp },
                    "reality": {
                        "enabled": true,
                        "public_key": pbk,
                        "short_id": sid
                    }
                });
            } else if security == "tls" {
                let insecure = u.params.get("allowInsecure").map(|v| v == "1" || v == "true").unwrap_or(false);
                out["tls"] = json!({
                    "enabled": true,
                    "server_name": sni,
                    "insecure": insecure,
                    "utls": { "enabled": true, "fingerprint": fp }
                });
            }

            if let Some(net) = u.params.get("type").map(|s| s.as_str()) {
                if net == "ws" {
                    let path = u.params.get("path").cloned().unwrap_or_else(|| "/".to_string());
                    let host_hdr = u.params.get("host").cloned().unwrap_or(sni);
                    out["transport"] = json!({
                        "type": "ws",
                        "path": path,
                        "headers": { "Host": host_hdr }
                    });
                } else if net == "grpc" {
                    let svc = u
                        .params
                        .get("serviceName")
                        .cloned()
                        .unwrap_or_default();
                    out["transport"] = json!({
                        "type": "grpc",
                        "service_name": svc
                    });
                }
            }
            Ok(out)
        }
        "trojan" => {
            let sni = u
                .params
                .get("sni")
                .cloned()
                .unwrap_or_else(|| u.host.clone());
            let insecure = u.params.get("allowInsecure").map(|v| v == "1" || v == "true").unwrap_or(false);
            Ok(json!({
                "type": "trojan",
                "tag": "proxy",
                "server": u.host,
                "server_port": u.port,
                "password": u.userinfo,
                "tls": {
                    "enabled": true,
                    "server_name": sni,
                    "insecure": insecure
                }
            }))
        }
        "hy2" | "hysteria2" => {
            let sni = u
                .params
                .get("sni")
                .cloned()
                .unwrap_or_else(|| u.host.clone());
            let insecure = u.params.get("insecure").map(|v| v == "1" || v == "true").unwrap_or(false);
            Ok(json!({
                "type": "hysteria2",
                "tag": "proxy",
                "server": u.host,
                "server_port": u.port,
                "password": u.userinfo,
                "tls": {
                    "enabled": true,
                    "server_name": sni,
                    "insecure": insecure
                }
            }))
        }
        "ss" => {
            let creds = if u.userinfo.contains(':') {
                u.userinfo
            } else {
                decode_base64_str(&u.userinfo)?
            };
            let (method, password) = creds
                .split_once(':')
                .ok_or_else(|| "Invalid Shadowsocks credentials".to_string())?;
            Ok(json!({
                "type": "shadowsocks",
                "tag": "proxy",
                "server": u.host,
                "server_port": u.port,
                "method": method,
                "password": password
            }))
        }
        other => Err(format!("Unsupported URI scheme '{other}' (supported: vless, trojan, hy2, ss)")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_vless_reality_uri() {
        let uri = "vless://11111111-2222-3333-4444-555555555555@203.0.113.10:443?security=reality&encryption=none&pbk=TESTPUBKEY&fp=chrome&type=tcp&flow=xtls-rprx-vision&sni=www.microsoft.com&sid=abcd#Campus";
        let out = uri_to_singbox_outbound(uri).unwrap();
        assert_eq!(out["type"], "vless");
        assert_eq!(out["server"], "203.0.113.10");
        assert_eq!(out["server_port"], 443);
        assert_eq!(out["tls"]["reality"]["public_key"], "TESTPUBKEY");
        assert_eq!(out["tls"]["server_name"], "www.microsoft.com");
    }

    #[test]
    fn parses_sip002_ss_uri() {
        // "aes-256-gcm:secret" -> "YWVzLTI1Ni1nY206c2VjcmV0"
        let uri = "ss://YWVzLTI1Ni1nY206c2VjcmV0@198.51.100.5:8388#MySS";
        let out = uri_to_singbox_outbound(uri).unwrap();
        assert_eq!(out["type"], "shadowsocks");
        assert_eq!(out["method"], "aes-256-gcm");
        assert_eq!(out["password"], "secret");
    }
}
