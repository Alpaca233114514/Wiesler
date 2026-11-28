use crate::probes::ssh_env_key::{self, DEFAULT_SSH_KEY_ENV_VAR, EnvKeyStatus, EphemeralKeyGuard};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    fs,
    io::{BufRead, BufReader, Read},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const FRAME_START: &str = "__WIESLER_START__";
const FRAME_END: &str = "__WIESLER_END__";
const MAX_HISTORY_SAMPLES: usize = 60;
const MAX_FLOWS_RETURNED: usize = 200;
const MAX_STDERR_BYTES: usize = 16 * 1024;
const MAX_METRICS_BYTES: usize = 2 * 1024 * 1024;
const MIN_INTERVAL_SECS: u64 = 1;
const MAX_INTERVAL_SECS: u64 = 30;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RemoteTransport {
    SshStream,
    PrometheusHttp,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HostKeyPolicy {
    #[default]
    AcceptNew,
    Strict,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SshHostEntry {
    pub alias: String,
    pub host_name: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_file: Option<String>,
    pub proxy_jump: Option<String>,
    pub host_key_alias: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SshKeyEntry {
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActiveSshPeer {
    pub host: String,
    pub port: u16,
    pub process: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiscoveredProxyNode {
    pub name: String,
    pub proxy_type: String,
    pub host: String,
    pub active: bool,
    pub suggested_key: Option<String>,
    pub suggested_host_key_alias: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SshDiscoveryReport {
    pub ssh_available: bool,
    pub ssh_path: Option<String>,
    pub config_path: Option<String>,
    pub hosts: Vec<SshHostEntry>,
    pub keys: Vec<SshKeyEntry>,
    pub known_hosts: Vec<String>,
    pub active_peers: Vec<ActiveSshPeer>,
    pub proxy_nodes: Vec<DiscoveredProxyNode>,
    pub aws_regions: Vec<String>,
    pub env_key: EnvKeyStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RemoteFlowConfig {
    pub transport: RemoteTransport,
    #[serde(default)]
    pub host: String,
    #[serde(default = "default_ssh_port")]
    pub port: u16,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub identity_file: String,
    #[serde(default)]
    pub identity_env_var: String,
    #[serde(default)]
    pub jump_host: String,
    #[serde(default)]
    pub host_key_alias: String,
    #[serde(default)]
    pub host_key_policy: HostKeyPolicy,
    #[serde(default)]
    pub metrics_url: String,
    #[serde(default = "default_interval_secs")]
    pub interval_secs: u64,
}

fn default_ssh_port() -> u16 {
    22
}

fn default_interval_secs() -> u64 {
    2
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RemoteInterfaceStat {
    pub name: String,
    pub kind: String,
    pub is_loopback: bool,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
    pub rx_errors: u64,
    pub tx_errors: u64,
    pub rx_drops: u64,
    pub tx_drops: u64,
    pub rx_bps: Option<f64>,
    pub tx_bps: Option<f64>,
    pub rx_pps: Option<f64>,
    pub tx_pps: Option<f64>,
    pub drop_delta: u64,
    pub error_delta: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RemoteFlowEntry {
    pub id: String,
    pub protocol: String,
    pub state: String,
    pub role: String,
    pub local_addr: String,
    pub local_port: u16,
    pub remote_addr: String,
    pub remote_port: u16,
    pub process: Option<String>,
    pub pid: Option<u32>,
    pub recv_q: u64,
    pub send_q: u64,
    pub rx_bytes: Option<u64>,
    pub tx_bytes: Option<u64>,
    pub rx_bps: Option<f64>,
    pub tx_bps: Option<f64>,
    pub rtt_ms: Option<f64>,
    pub retrans_total: Option<u64>,
    pub retrans_delta: Option<u64>,
    pub cwnd: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RelaySegmentQuality {
    pub active_flows: usize,
    pub rx_bps: Option<f64>,
    pub tx_bps: Option<f64>,
    pub median_rtt_ms: Option<f64>,
    pub p90_rtt_ms: Option<f64>,
    pub rtt_jitter_ms: Option<f64>,
    pub retrans_delta: u64,
    pub send_q_bytes: u64,
    pub recv_q_bytes: u64,
    pub score: Option<u32>,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RemoteRelayQuality {
    pub score: Option<u32>,
    pub grade: String,
    pub tone: String,
    pub bottleneck: String,
    pub headline: String,
    pub detail: String,
    pub suggestion: String,
    pub inbound: RelaySegmentQuality,
    pub outbound: RelaySegmentQuality,
    pub ssh_rtt_ms: Option<f64>,
    pub frame_jitter_ms: Option<f64>,
    pub relay_symmetry_ratio: Option<f64>,
    pub nic_drop_delta: u64,
    pub nic_error_delta: u64,
    pub tcp_retrans_ratio_pct: Option<f64>,
    pub stack_score: Option<u32>,
    pub transport_score: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RemoteTcpSummary {
    pub established: u64,
    pub retrans_segs_total: Option<u64>,
    pub out_segs_total: Option<u64>,
    pub in_segs_total: Option<u64>,
    pub in_errs_total: Option<u64>,
    pub retrans_ratio_pct: Option<f64>,
    pub median_rtt_ms: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RemoteRatePoint {
    pub observed_at_ms: u64,
    pub rx_bps: Option<f64>,
    pub tx_bps: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RemoteFlowSnapshot {
    pub running: bool,
    pub status: String,
    pub transport: Option<RemoteTransport>,
    pub target_label: String,
    pub flow_visibility: String,
    pub hostname: Option<String>,
    pub kernel: Option<String>,
    pub observed_at_ms: Option<u64>,
    pub sample_count: u64,
    pub interval_secs: u64,
    pub total_rx_bps: Option<f64>,
    pub total_tx_bps: Option<f64>,
    pub total_rx_bytes: u64,
    pub total_tx_bytes: u64,
    pub interfaces: Vec<RemoteInterfaceStat>,
    pub flows: Vec<RemoteFlowEntry>,
    pub tcp_summary: Option<RemoteTcpSummary>,
    pub relay_quality: Option<RemoteRelayQuality>,
    pub history: Vec<RemoteRatePoint>,
    pub warning: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RawInterfaceCounter {
    pub name: String,
    pub rx_bytes: u64,
    pub rx_packets: u64,
    pub rx_errors: u64,
    pub rx_drops: u64,
    pub tx_bytes: u64,
    pub tx_packets: u64,
    pub tx_errors: u64,
    pub tx_drops: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RawFlowCounter {
    pub protocol: String,
    pub state: String,
    pub local_addr: String,
    pub local_port: u16,
    pub remote_addr: String,
    pub remote_port: u16,
    pub process: Option<String>,
    pub pid: Option<u32>,
    pub recv_q: u64,
    pub send_q: u64,
    pub rx_bytes: Option<u64>,
    pub tx_bytes: Option<u64>,
    pub rtt_ms: Option<f64>,
    pub retrans_total: Option<u64>,
    pub cwnd: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RawTcpSnmp {
    pub curr_estab: Option<u64>,
    pub in_segs: Option<u64>,
    pub out_segs: Option<u64>,
    pub retrans_segs: Option<u64>,
    pub in_errs: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RawRemoteSample {
    pub observed_at_ms: u64,
    pub monotonic_ms: Option<u64>,
    pub hostname: Option<String>,
    pub kernel: Option<String>,
    pub flow_visibility: String,
    pub interfaces: Vec<RawInterfaceCounter>,
    pub flows: Vec<RawFlowCounter>,
    pub tcp_snmp: RawTcpSnmp,
    pub warning: Option<String>,
}

fn now_utc_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn ssh_binary() -> &'static str {
    if cfg!(windows) { "ssh.exe" } else { "ssh" }
}

fn curl_binary() -> &'static str {
    if cfg!(windows) { "curl.exe" } else { "curl" }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn resolve_executable(name: &str) -> Option<String> {
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate.display().to_string());
            }
        }
    }
    #[cfg(windows)]
    {
        if name.eq_ignore_ascii_case("ssh.exe") {
            let sys = PathBuf::from(r"C:\Windows\System32\OpenSSH\ssh.exe");
            if sys.is_file() {
                return Some(sys.display().to_string());
            }
        }
    }
    None
}

fn is_private_key_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".pub")
        || lower.ends_with(".bak")
        || lower.ends_with(".old")
        || lower.ends_with(".tmp")
        || lower.starts_with("known_hosts")
        || lower.starts_with("authorized_keys")
        || lower == "config"
        || lower == "environment"
    {
        return false;
    }
    lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.starts_with("id_ed25519")
        || lower.starts_with("id_rsa")
        || lower.starts_with("id_ecdsa")
}

/// 解析 `~/.ssh/known_hosts` 中未哈希的主机/IP 列表（仅作自动补全建议，跳过哈希项与吊销项）。
/// Parse unhashed host/IP entries from `~/.ssh/known_hosts` for Host/HostKeyAlias autocomplete.
pub fn parse_known_hosts(content: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('@') {
            continue;
        }
        let Some(first) = line.split_whitespace().next() else {
            continue;
        };
        if first.starts_with('|') {
            continue;
        }
        for token in first.split(',') {
            let cleaned = if let Some(rest) = token.strip_prefix('[') {
                rest.split_once(']').map(|(h, _)| h).unwrap_or(token)
            } else {
                token
            };
            if is_safe_host_token(cleaned) && !out.iter().any(|h| h == cleaned) {
                out.push(cleaned.to_string());
            }
        }
    }
    out.truncate(48);
    out
}

fn discover_ssh_keys(ssh_dir: &std::path::Path) -> Vec<SshKeyEntry> {
    let Ok(entries) = fs::read_dir(ssh_dir) else {
        return Vec::new();
    };
    let mut keys = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !is_private_key_filename(name) {
            continue;
        }
        keys.push(SshKeyEntry {
            name: name.to_string(),
            path: path.display().to_string(),
        });
    }
    // 将 .pem 和常用 id_ed25519 排在前面方便一键选取。
    // Sort .pem and id_ed25519 keys first for quick selection.
    keys.sort_by(|a, b| {
        let rank = |n: &str| {
            let l = n.to_ascii_lowercase();
            if l.ends_with(".pem") {
                0
            } else if l.starts_with("id_ed25519") {
                1
            } else {
                2
            }
        };
        rank(&a.name)
            .cmp(&rank(&b.name))
            .then_with(|| a.name.cmp(&b.name))
    });
    keys.truncate(32);
    keys
}

fn discover_active_ssh_peers(snap: Option<&crate::sockets::SocketSnapshot>) -> Vec<ActiveSshPeer> {
    let Some(snap) = snap else {
        return Vec::new();
    };
    let mut peers: Vec<ActiveSshPeer> = Vec::new();
    for sock in &snap.sockets {
        let proc_name = snap
            .processes
            .get(&sock.pid)
            .cloned()
            .or_else(|| (!sock.process.is_empty()).then(|| sock.process.clone()));
        let is_ssh_proc = proc_name
            .as_deref()
            .is_some_and(|p| p.eq_ignore_ascii_case("ssh.exe") || p.eq_ignore_ascii_case("ssh"));
        if sock.remote_port != 22 && !is_ssh_proc {
            continue;
        }
        if sock.remote_ip == "127.0.0.1"
            || sock.remote_ip == "::1"
            || !is_safe_host_token(&sock.remote_ip)
        {
            continue;
        }
        if peers
            .iter()
            .any(|p| p.host == sock.remote_ip && p.port == sock.remote_port)
        {
            continue;
        }
        peers.push(ActiveSshPeer {
            host: sock.remote_ip.clone(),
            port: sock.remote_port,
            process: proc_name,
        });
    }
    peers.truncate(12);
    peers
}

fn clean_yaml_scalar(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return inner.trim().to_string();
    }
    if let Some(inner) = trimmed
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
    {
        return inner.trim().to_string();
    }
    trimmed
        .split(" #")
        .next()
        .unwrap_or(trimmed)
        .trim()
        .trim_matches(['"', '\''])
        .to_string()
}

fn is_non_local_host(host: &str) -> bool {
    if !is_safe_host_token(host)
        || host.eq_ignore_ascii_case("localhost")
        || host == "0.0.0.0"
        || host == "::"
        || host == "::1"
        || host.starts_with("127.")
    {
        return false;
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return !ip.is_loopback() && !ip.is_unspecified();
    }
    true
}

/// 从本地 Clash/Mihomo 运行配置中仅提取节点名、协议类型与服务器地址（绝不读取任何密钥、密码或 UUID）。
/// Extract only proxy node name, type, and server host from local Clash/Mihomo YAML (never reading credentials).
pub fn parse_proxy_nodes_from_yaml(content: &str) -> Vec<(String, String, String)> {
    let mut nodes: Vec<(String, String, String)> = Vec::new();
    let mut in_proxies = false;
    let mut cur_name = String::new();
    let mut cur_type = String::new();
    let mut cur_server = String::new();

    let flush_cur = |nodes: &mut Vec<(String, String, String)>,
                     name: &mut String,
                     ptype: &mut String,
                     server: &mut String| {
        if !server.is_empty() && is_non_local_host(server) {
            let label = if name.is_empty() {
                server.clone()
            } else {
                name.clone()
            };
            nodes.push((label, ptype.clone(), server.clone()));
        }
        name.clear();
        ptype.clear();
        server.clear();
    };

    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let is_top_level = !raw_line.starts_with([' ', '\t']);
        if is_top_level {
            if trimmed == "proxies:" {
                in_proxies = true;
                continue;
            }
            if in_proxies {
                flush_cur(&mut nodes, &mut cur_name, &mut cur_type, &mut cur_server);
                in_proxies = false;
            }
            continue;
        }
        if !in_proxies {
            continue;
        }

        if let Some(inline_rest) = trimmed.strip_prefix('-').map(str::trim) {
            flush_cur(&mut nodes, &mut cur_name, &mut cur_type, &mut cur_server);
            if let Some(body) = inline_rest.strip_prefix('{') {
                let body = body.rsplit_once('}').map(|(left, _)| left).unwrap_or(body);
                for part in body.split(',') {
                    if let Some((k, v)) = part.split_once(':') {
                        let key = k.trim();
                        let val = clean_yaml_scalar(v);
                        if key == "name" {
                            cur_name = val;
                        } else if key == "type" {
                            cur_type = val;
                        } else if key == "server" {
                            cur_server = val;
                        }
                    }
                }
                flush_cur(&mut nodes, &mut cur_name, &mut cur_type, &mut cur_server);
                continue;
            }
            if let Some((k, v)) = inline_rest.split_once(':') {
                let key = k.trim();
                let val = clean_yaml_scalar(v);
                if key == "name" {
                    cur_name = val;
                } else if key == "type" {
                    cur_type = val;
                } else if key == "server" {
                    cur_server = val;
                }
            }
            continue;
        }

        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim();
            if key == "name" && cur_name.is_empty() {
                cur_name = clean_yaml_scalar(v);
            } else if key == "type" && cur_type.is_empty() {
                cur_type = clean_yaml_scalar(v);
            } else if key == "server" && cur_server.is_empty() {
                cur_server = clean_yaml_scalar(v);
            }
        }
    }
    flush_cur(&mut nodes, &mut cur_name, &mut cur_type, &mut cur_server);
    nodes
}

/// 仅从 `~/.aws/config` 读取区域提示（绝不读取 `~/.aws/credentials`）。
/// Read region hints from `~/.aws/config` read-only (never touching `~/.aws/credentials`).
pub fn parse_aws_config_regions(content: &str) -> Vec<String> {
    let mut regions: Vec<String> = Vec::new();
    for raw_line in content.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if let Some((k, v)) = line.split_once('=')
            && k.trim().eq_ignore_ascii_case("region")
        {
            let region = v.trim();
            if !region.is_empty()
                && region.len() <= 32
                && region
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-')
                && !regions.iter().any(|r| r == region)
            {
                regions.push(region.to_string());
            }
        }
    }
    regions
}

fn suggest_cloud_key_for_ip(keys: &[SshKeyEntry], aws_regions: &[String]) -> Option<String> {
    for region in aws_regions {
        let needle = format!("lightsaildefaultkey-{region}");
        if let Some(k) = keys
            .iter()
            .find(|k| k.name.to_ascii_lowercase().contains(&needle))
        {
            return Some(k.path.clone());
        }
    }
    if let Some(k) = keys
        .iter()
        .find(|k| k.name.to_ascii_lowercase().contains("lightsail"))
    {
        return Some(k.path.clone());
    }
    let pems: Vec<&SshKeyEntry> = keys
        .iter()
        .filter(|k| k.name.to_ascii_lowercase().ends_with(".pem"))
        .collect();
    if pems.len() == 1 {
        return Some(pems[0].path.clone());
    }
    None
}

fn suggest_host_key_alias_for_ip(host: &str, known_hosts: &[String]) -> Option<String> {
    let ip: std::net::Ipv4Addr = host.parse().ok()?;
    if known_hosts.iter().any(|k| k == host) {
        return None;
    }
    let first_octet = ip.octets()[0];
    let matches: Vec<&String> = known_hosts
        .iter()
        .filter(|entry| {
            entry
                .parse::<std::net::Ipv4Addr>()
                .ok()
                .is_some_and(|kh| kh.octets()[0] == first_octet)
        })
        .collect();
    // 仅当同一云网段（/8）存在唯一已知指纹 IP 时才自动建议 HostKeyAlias，避免错配。
    // Suggest HostKeyAlias only when a single unambiguous known_hosts IP shares the same /8 cloud prefix.
    if matches.len() == 1 {
        Some(matches[0].clone())
    } else {
        None
    }
}

fn discover_proxy_nodes(
    snap: Option<&crate::sockets::SocketSnapshot>,
    keys: &[SshKeyEntry],
    known_hosts: &[String],
    aws_regions: &[String],
) -> Vec<DiscoveredProxyNode> {
    let mut active_proxy_ips: std::collections::HashSet<String> = std::collections::HashSet::new();
    if let Some(snap) = snap {
        for sock in &snap.sockets {
            let proc_name = snap
                .processes
                .get(&sock.pid)
                .map(|s| s.as_str())
                .unwrap_or(sock.process.as_str())
                .to_ascii_lowercase();
            if proc_name.contains("mihomo")
                || proc_name.contains("clash")
                || proc_name.contains("sing-box")
                || proc_name.contains("xray")
                || proc_name.contains("v2ray")
            {
                active_proxy_ips.insert(sock.remote_ip.clone());
            }
        }
    }

    let mut config_paths: Vec<PathBuf> = Vec::new();
    if let Some(appdata) = std::env::var_os("APPDATA") {
        let base = PathBuf::from(appdata);
        config_paths.push(
            base.join("io.github.clash-verge-rev.clash-verge-rev")
                .join("clash-verge.yaml"),
        );
        config_paths.push(base.join("clash-verge").join("clash-verge.yaml"));
    }
    if let Some(home) = home_dir() {
        config_paths.push(home.join(".config").join("mihomo").join("config.yaml"));
        config_paths.push(home.join(".config").join("clash").join("config.yaml"));
    }

    let mut by_host: HashMap<String, (String, String)> = HashMap::new();
    for path in config_paths {
        if !path.is_file() {
            continue;
        }
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        for (name, ptype, host) in parse_proxy_nodes_from_yaml(&content) {
            by_host
                .entry(host)
                .and_modify(|(existing_name, _)| {
                    if name.len() < existing_name.len() {
                        *existing_name = name.clone();
                    }
                })
                .or_insert((name, ptype));
        }
    }

    let mut out: Vec<DiscoveredProxyNode> = by_host
        .into_iter()
        .map(|(host, (name, proxy_type))| {
            let active = active_proxy_ips.contains(&host);
            let is_raw_ipv4 = host.parse::<std::net::Ipv4Addr>().is_ok();
            let suggested_key = if is_raw_ipv4 {
                suggest_cloud_key_for_ip(keys, aws_regions)
            } else {
                None
            };
            let suggested_host_key_alias = if is_raw_ipv4 {
                suggest_host_key_alias_for_ip(&host, known_hosts)
            } else {
                None
            };
            DiscoveredProxyNode {
                name,
                proxy_type,
                host,
                active,
                suggested_key,
                suggested_host_key_alias,
            }
        })
        .collect();

    // 活跃代理节点与直连 IP 自建 VPS 排在最前，方便一键监控。
    // Rank active proxy endpoints and direct-IP self-hosted VPS nodes first.
    out.sort_by(|a, b| {
        let a_ip = a.host.parse::<std::net::IpAddr>().is_ok();
        let b_ip = b.host.parse::<std::net::IpAddr>().is_ok();
        b.active
            .cmp(&a.active)
            .then_with(|| b_ip.cmp(&a_ip))
            .then_with(|| a.name.cmp(&b.name))
    });
    out.truncate(8);
    out
}

/// 扫描本机 `~/.ssh/config`、`~/.ssh/` 私钥文件、`known_hosts`、活跃 SSH 连接及本地代理节点（全程只读，绝不读取任何密钥正文）。
/// Inspect `~/.ssh/config`, key filenames, `known_hosts`, active local SSH peers, and local proxy servers read-only (never reading secrets).
pub fn discover_ssh_config() -> SshDiscoveryReport {
    let ssh_path = resolve_executable(ssh_binary());
    let ssh_available = ssh_path.is_some();
    let home = home_dir();
    let ssh_dir = home.as_ref().map(|h| h.join(".ssh"));
    let (config_path, mut hosts, keys, known_hosts) = match ssh_dir {
        Some(dir) if dir.is_dir() => {
            let cfg_file = dir.join("config");
            let (cfg_path, mut parsed_hosts) = if cfg_file.is_file() {
                let list = fs::read_to_string(&cfg_file)
                    .map(|c| parse_ssh_config(&c))
                    .unwrap_or_default();
                (Some(cfg_file.display().to_string()), list)
            } else {
                (None, Vec::new())
            };
            // 同步扫描 `~/.ssh/config.d/` 子配置目录。
            let conf_d = dir.join("config.d");
            if let Ok(entries) = fs::read_dir(&conf_d) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_file()
                        && let Ok(text) = fs::read_to_string(&p)
                    {
                        for h in parse_ssh_config(&text) {
                            if !parsed_hosts.iter().any(|e| e.alias == h.alias) {
                                parsed_hosts.push(h);
                            }
                        }
                    }
                }
            }
            let found_keys = discover_ssh_keys(&dir);
            let known_file = dir.join("known_hosts");
            let found_known = fs::read_to_string(&known_file)
                .map(|c| parse_known_hosts(&c))
                .unwrap_or_default();
            (cfg_path, parsed_hosts, found_keys, found_known)
        }
        _ => (None, Vec::new(), Vec::new(), Vec::new()),
    };
    hosts.truncate(64);
    let aws_regions = home
        .as_ref()
        .map(|h| h.join(".aws").join("config"))
        .and_then(|p| fs::read_to_string(p).ok())
        .map(|c| parse_aws_config_regions(&c))
        .unwrap_or_default();
    let sys_snap = crate::sockets::collect_system().ok();
    let active_peers = discover_active_ssh_peers(sys_snap.as_ref());
    let proxy_nodes = discover_proxy_nodes(sys_snap.as_ref(), &keys, &known_hosts, &aws_regions);
    let env_key = ssh_env_key::inspect_env_key_status(DEFAULT_SSH_KEY_ENV_VAR);
    SshDiscoveryReport {
        ssh_available,
        ssh_path,
        config_path,
        hosts,
        keys,
        known_hosts,
        active_peers,
        proxy_nodes,
        aws_regions,
        env_key,
    }
}

pub fn parse_ssh_config(content: &str) -> Vec<SshHostEntry> {
    let mut entries: Vec<SshHostEntry> = Vec::new();
    let mut current_indices: Vec<usize> = Vec::new();

    for raw_line in content.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let (key, value) = match split_ssh_kv(line) {
            Some(pair) => pair,
            None => continue,
        };
        if key.eq_ignore_ascii_case("host") {
            current_indices.clear();
            for token in value.split_whitespace() {
                if token.contains('*') || token.contains('?') || token.starts_with('!') {
                    continue;
                }
                if !is_safe_host_token(token) {
                    continue;
                }
                if let Some(existing) = entries.iter().position(|e| e.alias == token) {
                    current_indices.push(existing);
                } else {
                    entries.push(SshHostEntry {
                        alias: token.to_string(),
                        host_name: None,
                        user: None,
                        port: None,
                        identity_file: None,
                        proxy_jump: None,
                        host_key_alias: None,
                    });
                    current_indices.push(entries.len() - 1);
                }
            }
            continue;
        }
        if key.eq_ignore_ascii_case("match") {
            current_indices.clear();
            continue;
        }
        for &idx in &current_indices {
            let entry = &mut entries[idx];
            if key.eq_ignore_ascii_case("hostname") && entry.host_name.is_none() {
                entry.host_name = Some(value.to_string());
            } else if key.eq_ignore_ascii_case("user") && entry.user.is_none() {
                entry.user = Some(value.to_string());
            } else if key.eq_ignore_ascii_case("port") && entry.port.is_none() {
                entry.port = value.parse::<u16>().ok().filter(|&p| p > 0);
            } else if key.eq_ignore_ascii_case("identityfile") && entry.identity_file.is_none() {
                entry.identity_file = Some(value.trim_matches('"').to_string());
            } else if key.eq_ignore_ascii_case("proxyjump") && entry.proxy_jump.is_none() {
                entry.proxy_jump = Some(value.to_string());
            } else if key.eq_ignore_ascii_case("hostkeyalias") && entry.host_key_alias.is_none() {
                entry.host_key_alias = Some(value.to_string());
            }
        }
    }
    entries.truncate(64);
    entries
}

fn split_ssh_kv(line: &str) -> Option<(&str, &str)> {
    let mut split_at = None;
    for (i, ch) in line.char_indices() {
        if ch.is_whitespace() || ch == '=' {
            split_at = Some(i);
            break;
        }
    }
    let idx = split_at?;
    let key = line[..idx].trim();
    let rest = line[idx..]
        .trim_start_matches(|c: char| c.is_whitespace() || c == '=')
        .trim();
    if key.is_empty() || rest.is_empty() {
        return None;
    }
    Some((key, rest))
}

fn has_control_chars(value: &str) -> bool {
    value.chars().any(|c| c.is_control())
}

fn is_safe_host_token(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 255
        && !host.starts_with('-')
        && !has_control_chars(host)
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']'))
}

fn is_safe_user_token(user: &str) -> bool {
    !user.is_empty()
        && user.len() <= 64
        && !user.starts_with('-')
        && !has_control_chars(user)
        && user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

fn is_safe_jump_token(jump: &str) -> bool {
    !jump.is_empty()
        && jump.len() <= 255
        && !jump.starts_with('-')
        && !has_control_chars(jump)
        && jump.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '@' | ',' | '[' | ']')
        })
}

fn is_safe_identity_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 512
        && !path.starts_with('-')
        && !has_control_chars(path)
        && !path.contains('\0')
}

pub fn clamp_interval(secs: u64) -> u64 {
    secs.clamp(MIN_INTERVAL_SECS, MAX_INTERVAL_SECS)
}

/// 严格校验远端采集配置，拒绝任何命令注入、选项注入或 URL 内嵌凭据。
/// Strictly validate remote config, rejecting option/command injection or inline credentials.
pub fn validate_config(config: &RemoteFlowConfig) -> Result<RemoteFlowConfig, String> {
    let mut clean = config.clone();
    clean.interval_secs = clamp_interval(if clean.interval_secs == 0 {
        default_interval_secs()
    } else {
        clean.interval_secs
    });
    match clean.transport {
        RemoteTransport::SshStream => {
            clean.host = clean.host.trim().to_string();
            clean.user = clean.user.trim().to_string();
            clean.identity_file = clean.identity_file.trim().to_string();
            clean.identity_env_var = clean.identity_env_var.trim().to_string();
            clean.jump_host = clean.jump_host.trim().to_string();
            clean.host_key_alias = clean.host_key_alias.trim().to_string();
            if !is_safe_host_token(&clean.host) {
                return Err(
                    "请输入有效的服务器主机名、IP 或 SSH 配置别名（不能以 - 开头或包含空格）"
                        .into(),
                );
            }
            if clean.port == 0 {
                return Err("SSH 端口必须在 1–65535 之间".into());
            }
            if !clean.user.is_empty() && !is_safe_user_token(&clean.user) {
                return Err("SSH 用户名包含不支持的字符".into());
            }
            if !clean.identity_file.is_empty() && !is_safe_identity_path(&clean.identity_file) {
                return Err("私钥文件路径无效".into());
            }
            if !clean.identity_env_var.is_empty() {
                ssh_env_key::validate_env_var_name(&clean.identity_env_var)?;
            }
            if !clean.jump_host.is_empty() && !is_safe_jump_token(&clean.jump_host) {
                return Err("跳板机（ProxyJump）格式无效".into());
            }
            if !clean.host_key_alias.is_empty() && !is_safe_host_token(&clean.host_key_alias) {
                return Err("HostKeyAlias 格式无效".into());
            }
        }
        RemoteTransport::PrometheusHttp => {
            clean.metrics_url = clean.metrics_url.trim().to_string();
            validate_metrics_url(&clean.metrics_url)?;
        }
    }
    Ok(clean)
}

pub fn validate_metrics_url(url: &str) -> Result<(), String> {
    if url.is_empty() || url.len() > 1024 || url.starts_with('-') || has_control_chars(url) {
        return Err("请输入有效的 HTTP/HTTPS 指标地址".into());
    }
    if url.chars().any(char::is_whitespace) {
        return Err("指标地址不能包含空格".into());
    }
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .ok_or_else(|| "指标地址仅支持 http:// 或 https:// 协议".to_string())?;
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() {
        return Err("指标地址缺少主机名或端口".into());
    }
    if authority.contains('@') {
        return Err("禁止在指标 URL 中内嵌凭据（user:pass@host）".into());
    }
    Ok(())
}

/// 生成远端只读采样 POSIX sh 脚本：单条 SSH 会话按固定间隔持续输出内核计数与活跃连接。
/// Build a read-only POSIX sh loop streaming kernel interface counters and socket telemetry over one SSH session.
pub fn build_remote_probe_script(interval_secs: u64) -> String {
    let interval = clamp_interval(interval_secs);
    // 不在跨 Windows ssh.exe 命令行中依赖双引号包裹含空格变量，避免远端 sh 拆词导致 META 错位。
    // Avoid double-quoted spaced shell vars across Windows ssh.exe -> remote sh to prevent word splitting.
    format!(
        "H=$(hostname 2>/dev/null || uname -n 2>/dev/null || echo unknown); \
K=$(uname -r 2>/dev/null || echo Linux); \
HAS_SS=0; command -v ss >/dev/null 2>&1 && HAS_SS=1; \
while true; do \
printf '{FRAME_START}\\n'; \
printf 'META\\t%s\\tLinux_%s\\t' $H $K; \
cat /proc/uptime 2>/dev/null || echo '0 0'; \
printf 'SEC:DEV\\n'; \
cat /proc/net/dev 2>/dev/null; \
printf 'SEC:SNMP\\n'; \
cat /proc/net/snmp 2>/dev/null; \
if [ $HAS_SS -eq 1 ]; then \
printf 'SEC:SS_TCP\\n'; \
ss -tinp state established 2>/dev/null || ss -tin state established 2>/dev/null; \
printf 'SEC:SS_UDP\\n'; \
(ss -unp state established 2>/dev/null || ss -un state established 2>/dev/null) | head -n 80; \
else \
printf 'SEC:PROC_TCP\\n'; \
cat /proc/net/tcp 2>/dev/null; \
printf 'SEC:PROC_TCP6\\n'; \
cat /proc/net/tcp6 2>/dev/null; \
fi; \
printf '{FRAME_END}\\n' || exit 0; \
sleep {interval} || exit 0; \
done"
    )
}

/// 构造 OpenSSH 参数：强制 BatchMode=yes（禁用命令行密码）并保持主机指纹校验。
/// Construct OpenSSH args with BatchMode=yes (key/agent only) and strict/accept-new host key checking.
pub fn build_ssh_arguments(config: &RemoteFlowConfig) -> Vec<String> {
    let host_key_mode = match config.host_key_policy {
        HostKeyPolicy::AcceptNew => "accept-new",
        HostKeyPolicy::Strict => "yes",
    };
    let mut args = vec![
        "-T".to_string(),
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        "-o".to_string(),
        "ConnectTimeout=6".to_string(),
        "-o".to_string(),
        "ServerAliveInterval=5".to_string(),
        "-o".to_string(),
        "ServerAliveCountMax=2".to_string(),
        "-o".to_string(),
        "ClearAllForwardings=yes".to_string(),
        "-o".to_string(),
        format!("StrictHostKeyChecking={host_key_mode}"),
    ];
    if !config.host_key_alias.is_empty() {
        args.push("-o".to_string());
        args.push(format!("HostKeyAlias={}", config.host_key_alias));
    }
    if config.port != 22 {
        args.push("-p".to_string());
        args.push(config.port.to_string());
    }
    if !config.identity_file.is_empty() {
        args.push("-i".to_string());
        args.push(config.identity_file.clone());
    }
    if !config.jump_host.is_empty() {
        args.push("-J".to_string());
        args.push(config.jump_host.clone());
    }
    let destination = if config.user.is_empty() {
        config.host.clone()
    } else {
        format!("{}@{}", config.user, config.host)
    };
    args.push("--".to_string());
    args.push(destination);
    args.push(build_remote_probe_script(config.interval_secs));
    args
}

pub fn build_curl_metrics_arguments(url: &str) -> Vec<String> {
    [
        "-q",
        "--silent",
        "--show-error",
        "--fail",
        "--connect-timeout",
        "4",
        "--max-time",
        "6",
        "--max-filesize",
        &MAX_METRICS_BYTES.to_string(),
        "--proto",
        "=http,https",
        "--proxy",
        "",
        "--noproxy",
        "*",
        url,
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

pub fn classify_interface(name: &str) -> (&'static str, bool) {
    if name == "lo" || name.starts_with("lo:") {
        return ("loopback", true);
    }
    if name.starts_with("docker")
        || name.starts_with("br-")
        || name.starts_with("veth")
        || name.starts_with("virbr")
        || name.starts_with("cni")
        || name.starts_with("flannel")
        || name.starts_with("cali")
    {
        return ("container", false);
    }
    if name.starts_with("wg")
        || name.starts_with("tun")
        || name.starts_with("tap")
        || name.starts_with("tailscale")
        || name.starts_with("utun")
    {
        return ("tunnel", false);
    }
    if name.starts_with("wl") {
        return ("wifi", false);
    }
    ("ethernet", false)
}

pub fn parse_proc_net_dev(text: &str) -> Vec<RawInterfaceCounter> {
    let mut out = Vec::new();
    for line in text.lines() {
        let Some((left, right)) = line.split_once(':') else {
            continue;
        };
        let name = left.trim();
        if name.is_empty() || name.contains('|') {
            continue;
        }
        let nums: Vec<u64> = right
            .split_whitespace()
            .filter_map(|t| t.parse::<u64>().ok())
            .collect();
        if nums.len() < 12 {
            continue;
        }
        out.push(RawInterfaceCounter {
            name: name.to_string(),
            rx_bytes: nums[0],
            rx_packets: nums[1],
            rx_errors: nums[2],
            rx_drops: nums[3],
            tx_bytes: nums[8],
            tx_packets: nums[9],
            tx_errors: nums[10],
            tx_drops: nums[11],
        });
    }
    out
}

pub fn parse_proc_net_snmp(text: &str) -> RawTcpSnmp {
    let mut snmp = RawTcpSnmp::default();
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i + 1 < lines.len() {
        if lines[i].starts_with("Tcp:") && lines[i + 1].starts_with("Tcp:") {
            let headers: Vec<&str> = lines[i].split_whitespace().skip(1).collect();
            let values: Vec<&str> = lines[i + 1].split_whitespace().skip(1).collect();
            for (k, v) in headers.iter().zip(values.iter()) {
                if let Ok(num) = v.parse::<u64>() {
                    match *k {
                        "CurrEstab" => snmp.curr_estab = Some(num),
                        "InSegs" => snmp.in_segs = Some(num),
                        "OutSegs" => snmp.out_segs = Some(num),
                        "RetransSegs" => snmp.retrans_segs = Some(num),
                        "InErrs" => snmp.in_errs = Some(num),
                        _ => {}
                    }
                }
            }
            break;
        }
        i += 1;
    }
    snmp
}

pub fn split_endpoint(token: &str) -> Option<(String, u16)> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (host_raw, port_raw) = if let Some(rest) = trimmed.strip_prefix('[') {
        let (addr, after) = rest.split_once("]:")?;
        (addr, after)
    } else {
        trimmed.rsplit_once(':')?
    };
    let port = port_raw.parse::<u16>().ok()?;
    let host_no_iface = host_raw.split('%').next().unwrap_or(host_raw);
    let host = host_no_iface
        .strip_prefix("::ffff:")
        .unwrap_or(host_no_iface)
        .to_string();
    Some((host, port))
}

fn parse_ss_users(fragment: &str) -> (Option<String>, Option<u32>) {
    let Some(idx) = fragment.find("users:((") else {
        return (None, None);
    };
    let rest = &fragment[idx + 8..];
    let process = rest
        .strip_prefix('"')
        .and_then(|s| s.split_once('"'))
        .map(|(name, _)| name.to_string())
        .filter(|s| !s.is_empty());
    let pid = rest.find("pid=").and_then(|p| {
        let digits: String = rest[p + 4..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        digits.parse::<u32>().ok()
    });
    (process, pid)
}

fn parse_tcp_info_tokens(text: &str, flow: &mut RawFlowCounter) {
    for token in text.split_whitespace() {
        if let Some(val) = token.strip_prefix("bytes_sent:") {
            if let Ok(n) = val.parse::<u64>() {
                flow.tx_bytes = Some(n);
            }
        } else if let Some(val) = token.strip_prefix("bytes_acked:") {
            if flow.tx_bytes.is_none()
                && let Ok(n) = val.parse::<u64>()
            {
                flow.tx_bytes = Some(n);
            }
        } else if let Some(val) = token.strip_prefix("bytes_received:") {
            if let Ok(n) = val.parse::<u64>() {
                flow.rx_bytes = Some(n);
            }
        } else if let Some(val) = token.strip_prefix("rtt:") {
            let first = val.split('/').next().unwrap_or(val);
            if let Ok(ms) = first.parse::<f64>()
                && ms.is_finite()
                && ms >= 0.0
            {
                flow.rtt_ms = Some(ms);
            }
        } else if let Some(val) = token.strip_prefix("retrans:") {
            let total_part = val.split('/').nth(1).unwrap_or(val);
            if let Ok(n) = total_part.parse::<u64>() {
                flow.retrans_total = Some(n);
            }
        } else if let Some(val) = token.strip_prefix("cwnd:")
            && let Ok(n) = val.parse::<u32>()
        {
            flow.cwnd = Some(n);
        }
    }
}

/// 解析 `ss -tinp state established`（同时兼容双行默认输出与单行 `-O` 输出）。
/// Parse `ss -tinp state established` output in both standard two-line and `-O` single-line formats.
pub fn parse_ss_output(text: &str, protocol: &str) -> Vec<RawFlowCounter> {
    let mut flows: Vec<RawFlowCounter> = Vec::new();
    for raw_line in text.lines() {
        if raw_line.trim().is_empty() {
            continue;
        }
        // 以空白缩进开头的续行包含内核 tcp_info 指标。
        // Indented continuation lines carry kernel tcp_info metrics for the preceding socket.
        if raw_line.starts_with(' ') || raw_line.starts_with('\t') {
            if let Some(last) = flows.last_mut() {
                parse_tcp_info_tokens(raw_line, last);
            }
            continue;
        }
        let trimmed = raw_line.trim();
        if trimmed.starts_with("Recv-Q")
            || trimmed.starts_with("State")
            || trimmed.starts_with("Netid")
        {
            continue;
        }
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        if tokens.len() < 4 {
            continue;
        }
        // `ss -tinp state established` 输出列为: Recv-Q Send-Q Local Peer [users:...]
        // 若带 State 列则为: ESTAB Recv-Q Send-Q Local Peer [users:...]
        let (state, recv_q, send_q, local_idx, peer_idx) =
            if tokens[0].chars().all(|c| c.is_ascii_digit()) {
                (
                    "ESTAB".to_string(),
                    tokens[0].parse::<u64>().unwrap_or(0),
                    tokens[1].parse::<u64>().unwrap_or(0),
                    2usize,
                    3usize,
                )
            } else if tokens.len() >= 5 && tokens[1].chars().all(|c| c.is_ascii_digit()) {
                (
                    tokens[0].to_string(),
                    tokens[1].parse::<u64>().unwrap_or(0),
                    tokens[2].parse::<u64>().unwrap_or(0),
                    3usize,
                    4usize,
                )
            } else {
                continue;
            };
        if tokens.len() <= peer_idx {
            continue;
        }
        let Some((local_addr, local_port)) = split_endpoint(tokens[local_idx]) else {
            continue;
        };
        let Some((remote_addr, remote_port)) = split_endpoint(tokens[peer_idx]) else {
            continue;
        };
        let (process, pid) = parse_ss_users(trimmed);
        let mut flow = RawFlowCounter {
            protocol: protocol.to_string(),
            state,
            local_addr,
            local_port,
            remote_addr,
            remote_port,
            process,
            pid,
            recv_q,
            send_q,
            rx_bytes: None,
            tx_bytes: None,
            rtt_ms: None,
            retrans_total: None,
            cwnd: None,
        };
        // 若是 `-O` 单行输出，同一行后半段也会携带 tcp_info。
        if tokens.len() > peer_idx + 1 {
            parse_tcp_info_tokens(&tokens[peer_idx + 1..].join(" "), &mut flow);
        }
        flows.push(flow);
    }
    flows
}

fn decode_proc_ipv4(hex: &str) -> Option<String> {
    if hex.len() != 8 {
        return None;
    }
    let val = u32::from_str_radix(hex, 16).ok()?;
    let bytes = val.to_le_bytes();
    Some(format!(
        "{}.{}.{}.{}",
        bytes[0], bytes[1], bytes[2], bytes[3]
    ))
}

fn decode_proc_ipv6(hex: &str) -> Option<String> {
    if hex.len() != 32 {
        return None;
    }
    let mut octets = [0u8; 16];
    for word_idx in 0..4 {
        let slice = &hex[word_idx * 8..(word_idx + 1) * 8];
        let word = u32::from_str_radix(slice, 16).ok()?;
        let le = word.to_le_bytes();
        octets[word_idx * 4..word_idx * 4 + 4].copy_from_slice(&le);
    }
    let addr = std::net::Ipv6Addr::from(octets);
    if let Some(v4) = addr.to_ipv4_mapped() {
        Some(v4.to_string())
    } else {
        Some(addr.to_string())
    }
}

pub fn parse_proc_net_tcp(text: &str, is_v6: bool) -> Vec<RawFlowCounter> {
    let mut flows = Vec::new();
    for line in text.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 || cols[3] != "01" {
            continue;
        }
        let Some((l_ip_hex, l_port_hex)) = cols[1].split_once(':') else {
            continue;
        };
        let Some((r_ip_hex, r_port_hex)) = cols[2].split_once(':') else {
            continue;
        };
        let local_addr = if is_v6 {
            decode_proc_ipv6(l_ip_hex)
        } else {
            decode_proc_ipv4(l_ip_hex)
        };
        let remote_addr = if is_v6 {
            decode_proc_ipv6(r_ip_hex)
        } else {
            decode_proc_ipv4(r_ip_hex)
        };
        let (Some(local_addr), Some(remote_addr)) = (local_addr, remote_addr) else {
            continue;
        };
        let (Ok(local_port), Ok(remote_port)) = (
            u16::from_str_radix(l_port_hex, 16),
            u16::from_str_radix(r_port_hex, 16),
        ) else {
            continue;
        };
        flows.push(RawFlowCounter {
            protocol: "TCP".to_string(),
            state: "ESTAB".to_string(),
            local_addr,
            local_port,
            remote_addr,
            remote_port,
            process: None,
            pid: None,
            recv_q: 0,
            send_q: 0,
            rx_bytes: None,
            tx_bytes: None,
            rtt_ms: None,
            retrans_total: None,
            cwnd: None,
        });
    }
    flows
}

pub fn parse_ssh_frame(frame_text: &str, observed_at_ms: u64) -> Result<RawRemoteSample, String> {
    let mut hostname = None;
    let mut kernel = None;
    let mut monotonic_ms = None;
    let mut section = "";
    let mut dev_buf = String::new();
    let mut snmp_buf = String::new();
    let mut ss_tcp_buf = String::new();
    let mut ss_udp_buf = String::new();
    let mut proc_tcp_buf = String::new();
    let mut proc_tcp6_buf = String::new();
    let mut used_ss = false;

    for line in frame_text.lines() {
        if let Some(meta) = line.strip_prefix("META\t") {
            let parts: Vec<&str> = meta.split('\t').collect();
            if let Some(h) = parts.first().map(|s| s.trim()).filter(|s| !s.is_empty()) {
                hostname = Some(h.to_string());
            }
            if let Some(k) = parts.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                kernel = Some(k.replace('_', " "));
            }
            if let Some(up) = parts.get(2)
                && let Some(secs) = up
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse::<f64>().ok())
                && secs.is_finite()
                && secs > 0.0
            {
                monotonic_ms = Some((secs * 1000.0).round() as u64);
            }
            continue;
        }
        if let Some(sec) = line.strip_prefix("SEC:") {
            section = sec.trim();
            if section == "SS_TCP" {
                used_ss = true;
            }
            continue;
        }
        match section {
            "DEV" => {
                dev_buf.push_str(line);
                dev_buf.push('\n');
            }
            "SNMP" => {
                snmp_buf.push_str(line);
                snmp_buf.push('\n');
            }
            "SS_TCP" => {
                ss_tcp_buf.push_str(line);
                ss_tcp_buf.push('\n');
            }
            "SS_UDP" => {
                ss_udp_buf.push_str(line);
                ss_udp_buf.push('\n');
            }
            "PROC_TCP" => {
                proc_tcp_buf.push_str(line);
                proc_tcp_buf.push('\n');
            }
            "PROC_TCP6" => {
                proc_tcp6_buf.push_str(line);
                proc_tcp6_buf.push('\n');
            }
            _ => {}
        }
    }

    let interfaces = parse_proc_net_dev(&dev_buf);
    let tcp_snmp = parse_proc_net_snmp(&snmp_buf);
    let mut flows = if used_ss {
        let mut all = parse_ss_output(&ss_tcp_buf, "TCP");
        all.extend(parse_ss_output(&ss_udp_buf, "UDP"));
        all
    } else {
        let mut all = parse_proc_net_tcp(&proc_tcp_buf, false);
        all.extend(parse_proc_net_tcp(&proc_tcp6_buf, true));
        all
    };

    let has_per_flow_bytes = flows
        .iter()
        .any(|f| f.rx_bytes.is_some() || f.tx_bytes.is_some());
    let has_process = flows.iter().any(|f| f.process.is_some());
    let (flow_visibility, warning) = if used_ss && has_per_flow_bytes {
        let note = if !flows.is_empty() && !has_process {
            Some("当前 SSH 用户未取得全部进程名（仅显示自身进程或省略进程列），网卡与逐连接字节计数不受影响".into())
        } else {
            None
        };
        ("full_ss".to_string(), note)
    } else if used_ss {
        (
            "connections_no_bytes".to_string(),
            Some("远端内核未返回每连接字节计数，已展示网卡速率与活跃连接端点".into()),
        )
    } else {
        (
            "proc_tcp_fallback".to_string(),
            Some(
                "远端未安装 iproute2 `ss`，已自动降级为 `/proc/net/tcp` 端点采集（无逐连接速率）"
                    .into(),
            ),
        )
    };

    if interfaces.is_empty() && flows.is_empty() {
        return Err("远端未返回有效的 Linux `/proc/net/dev` 网络数据".into());
    }
    flows.truncate(MAX_FLOWS_RETURNED * 2);

    Ok(RawRemoteSample {
        observed_at_ms,
        monotonic_ms,
        hostname,
        kernel,
        flow_visibility,
        interfaces,
        flows,
        tcp_snmp,
        warning,
    })
}

fn parse_prom_labels(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut rest = raw.trim();
    while !rest.is_empty() {
        let Some((k, after_eq)) = rest.split_once('=') else {
            break;
        };
        let key = k.trim().trim_start_matches(',').trim();
        let after_quote = match after_eq.trim_start().strip_prefix('"') {
            Some(s) => s,
            None => break,
        };
        let mut val = String::new();
        let mut escaped = false;
        let mut consumed = 0;
        for (i, ch) in after_quote.char_indices() {
            consumed = i + ch.len_utf8();
            if escaped {
                match ch {
                    'n' => val.push('\n'),
                    '"' => val.push('"'),
                    '\\' => val.push('\\'),
                    other => val.push(other),
                }
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                break;
            } else {
                val.push(ch);
            }
        }
        if !key.is_empty() {
            map.insert(key.to_string(), val);
        }
        rest = after_quote[consumed..]
            .trim_start()
            .trim_start_matches(',')
            .trim();
    }
    map
}

fn parse_prom_value(token: &str) -> Option<u64> {
    let v = token.parse::<f64>().ok()?;
    if !v.is_finite() || v < 0.0 {
        return None;
    }
    Some(v.round() as u64)
}

/// 解析 Prometheus `node_exporter` 文本格式网络指标（支持标准计数器与科学计数法）。
/// Parse Prometheus `node_exporter` text exposition metrics into normalized network counters.
pub fn parse_prometheus_metrics(
    text: &str,
    observed_at_ms: u64,
    monotonic_ms: u64,
) -> Result<RawRemoteSample, String> {
    let mut by_dev: HashMap<String, RawInterfaceCounter> = HashMap::new();
    let mut tcp_snmp = RawTcpSnmp::default();
    let mut hostname = None;
    let mut kernel = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (metric_name, labels, value_str) = if let Some(brace_start) = line.find('{') {
            let Some(brace_end) = line[brace_start + 1..].find('}') else {
                continue;
            };
            let end_idx = brace_start + 1 + brace_end;
            let name = line[..brace_start].trim();
            let label_str = &line[brace_start + 1..end_idx];
            let val = line[end_idx + 1..].split_whitespace().next().unwrap_or("");
            (name, parse_prom_labels(label_str), val)
        } else {
            let mut parts = line.split_whitespace();
            let Some(name) = parts.next() else { continue };
            let Some(val) = parts.next() else { continue };
            (name, HashMap::new(), val)
        };

        if metric_name == "node_uname_info" {
            if let Some(n) = labels.get("nodename").filter(|s| !s.is_empty()) {
                hostname = Some(n.clone());
            }
            if let Some(rel) = labels.get("release").filter(|s| !s.is_empty()) {
                let sys = labels.get("sysname").map(String::as_str).unwrap_or("Linux");
                kernel = Some(format!("{sys} {rel}"));
            }
            continue;
        }

        let Some(num) = parse_prom_value(value_str) else {
            continue;
        };

        match metric_name {
            "node_netstat_Tcp_CurrEstab" => tcp_snmp.curr_estab = Some(num),
            "node_netstat_Tcp_InSegs" => tcp_snmp.in_segs = Some(num),
            "node_netstat_Tcp_OutSegs" => tcp_snmp.out_segs = Some(num),
            "node_netstat_Tcp_RetransSegs" => tcp_snmp.retrans_segs = Some(num),
            "node_netstat_Tcp_InErrs" => tcp_snmp.in_errs = Some(num),
            "node_network_receive_bytes_total"
            | "node_network_transmit_bytes_total"
            | "node_network_receive_packets_total"
            | "node_network_transmit_packets_total"
            | "node_network_receive_errs_total"
            | "node_network_transmit_errs_total"
            | "node_network_receive_drop_total"
            | "node_network_transmit_drop_total" => {
                let Some(device) = labels.get("device").filter(|s| !s.is_empty()) else {
                    continue;
                };
                let entry = by_dev
                    .entry(device.clone())
                    .or_insert_with(|| RawInterfaceCounter {
                        name: device.clone(),
                        rx_bytes: 0,
                        rx_packets: 0,
                        rx_errors: 0,
                        rx_drops: 0,
                        tx_bytes: 0,
                        tx_packets: 0,
                        tx_errors: 0,
                        tx_drops: 0,
                    });
                match metric_name {
                    "node_network_receive_bytes_total" => entry.rx_bytes = num,
                    "node_network_transmit_bytes_total" => entry.tx_bytes = num,
                    "node_network_receive_packets_total" => entry.rx_packets = num,
                    "node_network_transmit_packets_total" => entry.tx_packets = num,
                    "node_network_receive_errs_total" => entry.rx_errors = num,
                    "node_network_transmit_errs_total" => entry.tx_errors = num,
                    "node_network_receive_drop_total" => entry.rx_drops = num,
                    "node_network_transmit_drop_total" => entry.tx_drops = num,
                    _ => {}
                }
            }
            _ => {}
        }
    }

    if by_dev.is_empty() {
        return Err(
            "指标端点未返回 `node_network_*` 网卡流量指标（请确认目标为 node_exporter `/metrics`）"
                .into(),
        );
    }

    let mut interfaces: Vec<RawInterfaceCounter> = by_dev.into_values().collect();
    interfaces.sort_by(|a, b| a.name.cmp(&b.name));

    Ok(RawRemoteSample {
        observed_at_ms,
        monotonic_ms: Some(monotonic_ms),
        hostname,
        kernel,
        flow_visibility: "interface_only".to_string(),
        interfaces,
        flows: Vec::new(),
        tcp_snmp,
        warning: Some("Prometheus node_exporter 仅提供网卡与协议栈级指标，不提供逐连接明细".into()),
    })
}

fn flow_identity(flow: &RawFlowCounter) -> String {
    format!(
        "{}:{}:{}:{}:{}",
        flow.protocol, flow.local_addr, flow.local_port, flow.remote_addr, flow.remote_port
    )
}

type FlowPrevCounters = (Option<u64>, Option<u64>, Option<u64>);

fn classify_flow_role(
    protocol: &str,
    local_port: u16,
    remote_port: u16,
    ssh_port: u16,
) -> &'static str {
    if protocol == "TCP" && (local_port == ssh_port || local_port == 22) {
        return "ssh_control";
    }
    // Linux 默认临时端口起始于 32768；服务端监听低端口且远端为高位临时端口即视为入站转发流。
    // Treat listening service ports (< 32768 and lower than peer port) as inbound relay flows.
    if protocol == "TCP" && local_port < 32768 && local_port < remote_port {
        return "inbound";
    }
    "outbound"
}

fn percentile_sorted(sorted: &[f64], pct: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    let idx = ((sorted.len() - 1) as f64 * pct).round() as usize;
    sorted.get(idx.min(sorted.len() - 1)).copied()
}

fn rolling_jitter_ms(series: &VecDeque<f64>) -> Option<f64> {
    if series.len() < 2 {
        return None;
    }
    let mut diff_sum = 0.0;
    for i in 1..series.len() {
        diff_sum += (series[i] - series[i - 1]).abs();
    }
    Some(diff_sum / (series.len() - 1) as f64)
}

fn score_inbound_segment(
    median_rtt: Option<f64>,
    jitter_ms: Option<f64>,
    retrans_delta: u64,
    send_q_bytes: u64,
) -> Option<u32> {
    let rtt = median_rtt?;
    // 针对跨境中转入站段校准：160–320ms 跨境属常见物理延迟，避免误判为 0 分断链，仍严惩抖动、重传与队列积压。
    // Cross-border-aware curve: realistic 160–320ms RTT stays moderate while jitter, retrans, and Send-Q are penalized.
    let rtt_base = if rtt <= 60.0 {
        98.0
    } else if rtt <= 160.0 {
        98.0 - (rtt - 60.0) * 0.14
    } else if rtt <= 320.0 {
        84.0 - (rtt - 160.0) * 0.12
    } else if rtt <= 500.0 {
        64.8 - (rtt - 320.0) * 0.18
    } else {
        (32.4 - (rtt - 500.0) * 0.06).max(8.0)
    };
    let jitter_pen = match jitter_ms {
        Some(j) if j > 30.0 => (11.0 + (j - 30.0) * 0.35).min(25.0),
        Some(j) if j > 8.0 => (j - 8.0) * 0.5,
        _ => 0.0,
    };
    let retrans_pen = (retrans_delta as f64 * 3.0).min(24.0);
    let queue_pen = if send_q_bytes >= 262_144 {
        22.0
    } else if send_q_bytes >= 65_536 {
        12.0
    } else if send_q_bytes >= 16_384 {
        5.0
    } else {
        0.0
    };
    Some(
        (rtt_base - jitter_pen - retrans_pen - queue_pen)
            .clamp(0.0, 100.0)
            .round() as u32,
    )
}

fn score_outbound_segment(
    median_rtt: Option<f64>,
    jitter_ms: Option<f64>,
    retrans_delta: u64,
    send_q_bytes: u64,
) -> Option<u32> {
    let rtt = median_rtt?;
    let rtt_base = if rtt <= 25.0 {
        99.0
    } else if rtt <= 80.0 {
        99.0 - (rtt - 25.0) * 0.22
    } else if rtt <= 200.0 {
        86.9 - (rtt - 80.0) * 0.28
    } else {
        (53.3 - (rtt - 200.0) * 0.15).max(10.0)
    };
    let jitter_pen = match jitter_ms {
        Some(j) if j > 25.0 => (10.0 + (j - 25.0) * 0.4).min(25.0),
        Some(j) if j > 6.0 => (j - 6.0) * 0.52,
        _ => 0.0,
    };
    let retrans_pen = (retrans_delta as f64 * 3.5).min(26.0);
    let queue_pen = if send_q_bytes >= 262_144 {
        22.0
    } else if send_q_bytes >= 65_536 {
        12.0
    } else if send_q_bytes >= 16_384 {
        5.0
    } else {
        0.0
    };
    Some(
        (rtt_base - jitter_pen - retrans_pen - queue_pen)
            .clamp(0.0, 100.0)
            .round() as u32,
    )
}

fn segment_status_label(score: Option<u32>, active_flows: usize) -> String {
    if active_flows == 0 {
        return "无活跃流".into();
    }
    match score {
        None => "等待采样".into(),
        Some(s) if s >= 85 => "通畅".into(),
        Some(s) if s >= 70 => "平稳".into(),
        Some(s) if s >= 55 => "轻度拥塞".into(),
        Some(_) => "拥塞/波动".into(),
    }
}

fn relay_grade(score: u32) -> (&'static str, &'static str) {
    if score >= 90 {
        ("S", "ok")
    } else if score >= 75 {
        ("A", "ok")
    } else if score >= 55 {
        ("B", "warn")
    } else if score >= 35 {
        ("C", "warn")
    } else {
        ("D", "danger")
    }
}

#[derive(Debug)]
pub struct RemoteFlowEngine {
    running: bool,
    status: String,
    transport: Option<RemoteTransport>,
    target_label: String,
    ssh_port: u16,
    interval_secs: u64,
    prev_clock_ms: Option<u64>,
    prev_interfaces: HashMap<String, RawInterfaceCounter>,
    prev_flows: HashMap<String, FlowPrevCounters>,
    prev_snmp: Option<RawTcpSnmp>,
    inbound_rtt_window: VecDeque<f64>,
    outbound_rtt_window: VecDeque<f64>,
    frame_dt_error_window: VecDeque<f64>,
    history: VecDeque<RemoteRatePoint>,
    latest: Option<RemoteFlowSnapshot>,
    sample_count: u64,
    error: Option<String>,
}

impl Default for RemoteFlowEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl RemoteFlowEngine {
    pub fn new() -> Self {
        Self {
            running: false,
            status: "idle".to_string(),
            transport: None,
            target_label: String::new(),
            ssh_port: default_ssh_port(),
            interval_secs: default_interval_secs(),
            prev_clock_ms: None,
            prev_interfaces: HashMap::new(),
            prev_flows: HashMap::new(),
            prev_snmp: None,
            inbound_rtt_window: VecDeque::new(),
            outbound_rtt_window: VecDeque::new(),
            frame_dt_error_window: VecDeque::new(),
            history: VecDeque::new(),
            latest: None,
            sample_count: 0,
            error: None,
        }
    }

    pub fn begin_session(&mut self, config: &RemoteFlowConfig) {
        self.running = true;
        self.status = "connecting".to_string();
        self.transport = Some(config.transport.clone());
        self.ssh_port = config.port;
        self.target_label = match config.transport {
            RemoteTransport::SshStream => {
                if config.user.is_empty() {
                    format!("{}:{}", config.host, config.port)
                } else {
                    format!("{}@{}:{}", config.user, config.host, config.port)
                }
            }
            RemoteTransport::PrometheusHttp => config.metrics_url.clone(),
        };
        self.interval_secs = config.interval_secs;
        self.prev_clock_ms = None;
        self.prev_interfaces.clear();
        self.prev_flows.clear();
        self.prev_snmp = None;
        self.inbound_rtt_window.clear();
        self.outbound_rtt_window.clear();
        self.frame_dt_error_window.clear();
        self.history.clear();
        self.latest = None;
        self.sample_count = 0;
        self.error = None;
    }

    pub fn mark_error(&mut self, message: String, still_running: bool) {
        self.running = still_running;
        self.status = if still_running { "retrying" } else { "error" }.to_string();
        self.error = Some(message);
        // 异常中断后下次采样重新建基线，不跨缺口平摊速率。
        // Rebaseline counters after an error so gaps never distort rates.
        self.prev_clock_ms = None;
    }

    pub fn mark_stopped(&mut self) {
        self.running = false;
        self.status = "stopped".to_string();
        self.prev_clock_ms = None;
    }

    pub fn ingest(&mut self, sample: RawRemoteSample) -> RemoteFlowSnapshot {
        let clock_ms = sample.monotonic_ms.unwrap_or(sample.observed_at_ms);
        let max_gap_ms = (self.interval_secs.saturating_mul(3).max(10)) * 1000;
        let dt_secs = self.prev_clock_ms.and_then(|prev| {
            if clock_ms > prev && (clock_ms - prev) <= max_gap_ms {
                Some((clock_ms - prev) as f64 / 1000.0)
            } else {
                None
            }
        });

        let mut interfaces = Vec::with_capacity(sample.interfaces.len());
        let mut next_if_map = HashMap::with_capacity(sample.interfaces.len());
        let mut total_rx_bps: Option<f64> = None;
        let mut total_tx_bps: Option<f64> = None;
        let mut total_rx_bytes: u64 = 0;
        let mut total_tx_bytes: u64 = 0;

        for raw in sample.interfaces {
            let (kind, is_loopback) = classify_interface(&raw.name);
            let prev = self.prev_interfaces.get(&raw.name);
            let (rx_bps, tx_bps, rx_pps, tx_pps, drop_delta, error_delta) =
                if let (Some(dt), Some(p)) = (dt_secs, prev) {
                    let rx_b = raw.rx_bytes.checked_sub(p.rx_bytes).map(|d| d as f64 / dt);
                    let tx_b = raw.tx_bytes.checked_sub(p.tx_bytes).map(|d| d as f64 / dt);
                    let rx_p = raw
                        .rx_packets
                        .checked_sub(p.rx_packets)
                        .map(|d| d as f64 / dt);
                    let tx_p = raw
                        .tx_packets
                        .checked_sub(p.tx_packets)
                        .map(|d| d as f64 / dt);
                    let drops = raw
                        .rx_drops
                        .saturating_sub(p.rx_drops)
                        .saturating_add(raw.tx_drops.saturating_sub(p.tx_drops));
                    let errs = raw
                        .rx_errors
                        .saturating_sub(p.rx_errors)
                        .saturating_add(raw.tx_errors.saturating_sub(p.tx_errors));
                    (rx_b, tx_b, rx_p, tx_p, drops, errs)
                } else {
                    (None, None, None, None, 0, 0)
                };

            if !is_loopback {
                total_rx_bytes = total_rx_bytes.saturating_add(raw.rx_bytes);
                total_tx_bytes = total_tx_bytes.saturating_add(raw.tx_bytes);
                if let Some(v) = rx_bps {
                    total_rx_bps = Some(total_rx_bps.unwrap_or(0.0) + v);
                }
                if let Some(v) = tx_bps {
                    total_tx_bps = Some(total_tx_bps.unwrap_or(0.0) + v);
                }
            }

            interfaces.push(RemoteInterfaceStat {
                name: raw.name.clone(),
                kind: kind.to_string(),
                is_loopback,
                rx_bytes: raw.rx_bytes,
                tx_bytes: raw.tx_bytes,
                rx_packets: raw.rx_packets,
                tx_packets: raw.tx_packets,
                rx_errors: raw.rx_errors,
                tx_errors: raw.tx_errors,
                rx_drops: raw.rx_drops,
                tx_drops: raw.tx_drops,
                rx_bps,
                tx_bps,
                rx_pps,
                tx_pps,
                drop_delta,
                error_delta,
            });
            next_if_map.insert(raw.name.clone(), raw);
        }

        // 优先将活跃的非回环网卡排在前面。
        // Sort active non-loopback interfaces first for clear visibility.
        interfaces.sort_by(|a, b| {
            a.is_loopback
                .cmp(&b.is_loopback)
                .then_with(|| {
                    let rate_b = b.rx_bps.unwrap_or(0.0) + b.tx_bps.unwrap_or(0.0);
                    let rate_a = a.rx_bps.unwrap_or(0.0) + a.tx_bps.unwrap_or(0.0);
                    rate_b.total_cmp(&rate_a)
                })
                .then_with(|| (b.rx_bytes + b.tx_bytes).cmp(&(a.rx_bytes + a.tx_bytes)))
                .then_with(|| a.name.cmp(&b.name))
        });

        let mut flows = Vec::with_capacity(sample.flows.len());
        let mut next_flow_map = HashMap::with_capacity(sample.flows.len());
        let mut rtts = Vec::new();

        for raw in sample.flows {
            let id = flow_identity(&raw);
            let prev = self.prev_flows.get(&id);
            let (rx_bps, tx_bps, retrans_delta) = if let (Some(dt), Some(p)) = (dt_secs, prev) {
                let rx = match (raw.rx_bytes, p.0) {
                    (Some(cur), Some(old)) => cur.checked_sub(old).map(|d| d as f64 / dt),
                    _ => None,
                };
                let tx = match (raw.tx_bytes, p.1) {
                    (Some(cur), Some(old)) => cur.checked_sub(old).map(|d| d as f64 / dt),
                    _ => None,
                };
                let r_delta = match (raw.retrans_total, p.2) {
                    (Some(cur), Some(old)) => cur.checked_sub(old),
                    _ => None,
                };
                (rx, tx, r_delta)
            } else {
                (None, None, None)
            };

            if let Some(rtt) = raw.rtt_ms {
                rtts.push(rtt);
            }
            let role = classify_flow_role(
                &raw.protocol,
                raw.local_port,
                raw.remote_port,
                self.ssh_port,
            );
            next_flow_map.insert(id.clone(), (raw.rx_bytes, raw.tx_bytes, raw.retrans_total));
            flows.push(RemoteFlowEntry {
                id,
                protocol: raw.protocol,
                state: raw.state,
                role: role.to_string(),
                local_addr: raw.local_addr,
                local_port: raw.local_port,
                remote_addr: raw.remote_addr,
                remote_port: raw.remote_port,
                process: raw.process,
                pid: raw.pid,
                recv_q: raw.recv_q,
                send_q: raw.send_q,
                rx_bytes: raw.rx_bytes,
                tx_bytes: raw.tx_bytes,
                rx_bps,
                tx_bps,
                rtt_ms: raw.rtt_ms,
                retrans_total: raw.retrans_total,
                retrans_delta,
                cwnd: raw.cwnd,
            });
        }

        // 在截断前基于全量活跃连接计算入站/出站转发分段质量，确保归因不丢尾流。
        // Compute inbound/outbound relay quality before truncating flows for UI display.
        if let Some(dt) = dt_secs {
            let expected_ms = self.interval_secs as f64 * 1000.0;
            let dt_err = (dt * 1000.0 - expected_ms).abs();
            self.frame_dt_error_window.push_back(dt_err);
            while self.frame_dt_error_window.len() > 20 {
                self.frame_dt_error_window.pop_front();
            }
        }
        let frame_jitter_ms = if self.frame_dt_error_window.is_empty() {
            None
        } else {
            Some(
                self.frame_dt_error_window.iter().sum::<f64>()
                    / self.frame_dt_error_window.len() as f64,
            )
        };

        let mut in_rtts = Vec::new();
        let mut out_rtts = Vec::new();
        let mut ssh_rtts = Vec::new();
        let (mut in_cnt, mut out_cnt) = (0usize, 0usize);
        let (mut in_rx, mut in_tx, mut out_rx, mut out_tx) =
            (None::<f64>, None::<f64>, None::<f64>, None::<f64>);
        let (mut in_retrans, mut out_retrans) = (0u64, 0u64);
        let (mut in_sq, mut in_rq, mut out_sq, mut out_rq) = (0u64, 0u64, 0u64, 0u64);

        for f in &flows {
            match f.role.as_str() {
                "inbound" => {
                    in_cnt += 1;
                    if let Some(r) = f.rtt_ms {
                        in_rtts.push(r);
                    }
                    if let Some(v) = f.rx_bps {
                        in_rx = Some(in_rx.unwrap_or(0.0) + v);
                    }
                    if let Some(v) = f.tx_bps {
                        in_tx = Some(in_tx.unwrap_or(0.0) + v);
                    }
                    in_retrans = in_retrans.saturating_add(f.retrans_delta.unwrap_or(0));
                    in_sq = in_sq.saturating_add(f.send_q);
                    in_rq = in_rq.saturating_add(f.recv_q);
                }
                "outbound" => {
                    out_cnt += 1;
                    if let Some(r) = f.rtt_ms {
                        out_rtts.push(r);
                    }
                    if let Some(v) = f.rx_bps {
                        out_rx = Some(out_rx.unwrap_or(0.0) + v);
                    }
                    if let Some(v) = f.tx_bps {
                        out_tx = Some(out_tx.unwrap_or(0.0) + v);
                    }
                    out_retrans = out_retrans.saturating_add(f.retrans_delta.unwrap_or(0));
                    out_sq = out_sq.saturating_add(f.send_q);
                    out_rq = out_rq.saturating_add(f.recv_q);
                }
                "ssh_control" => {
                    if let Some(r) = f.rtt_ms {
                        ssh_rtts.push(r);
                    }
                }
                _ => {}
            }
        }
        in_rtts.sort_by(f64::total_cmp);
        out_rtts.sort_by(f64::total_cmp);
        ssh_rtts.sort_by(f64::total_cmp);

        let in_med = percentile_sorted(&in_rtts, 0.5);
        let in_p90 = percentile_sorted(&in_rtts, 0.9);
        let out_med = percentile_sorted(&out_rtts, 0.5);
        let out_p90 = percentile_sorted(&out_rtts, 0.9);
        let ssh_rtt_ms = percentile_sorted(&ssh_rtts, 0.5);

        if let Some(m) = in_med {
            self.inbound_rtt_window.push_back(m);
            while self.inbound_rtt_window.len() > 20 {
                self.inbound_rtt_window.pop_front();
            }
        }
        if let Some(m) = out_med {
            self.outbound_rtt_window.push_back(m);
            while self.outbound_rtt_window.len() > 20 {
                self.outbound_rtt_window.pop_front();
            }
        }
        let in_jitter = rolling_jitter_ms(&self.inbound_rtt_window);
        let out_jitter = rolling_jitter_ms(&self.outbound_rtt_window);

        let in_score = score_inbound_segment(in_med, in_jitter, in_retrans, in_sq);
        let out_score = score_outbound_segment(out_med, out_jitter, out_retrans, out_sq);

        let inbound_seg = RelaySegmentQuality {
            active_flows: in_cnt,
            rx_bps: in_rx,
            tx_bps: in_tx,
            median_rtt_ms: in_med,
            p90_rtt_ms: in_p90,
            rtt_jitter_ms: in_jitter,
            retrans_delta: in_retrans,
            send_q_bytes: in_sq,
            recv_q_bytes: in_rq,
            score: in_score,
            status: segment_status_label(in_score, in_cnt),
        };
        let outbound_seg = RelaySegmentQuality {
            active_flows: out_cnt,
            rx_bps: out_rx,
            tx_bps: out_tx,
            median_rtt_ms: out_med,
            p90_rtt_ms: out_p90,
            rtt_jitter_ms: out_jitter,
            retrans_delta: out_retrans,
            send_q_bytes: out_sq,
            recv_q_bytes: out_rq,
            score: out_score,
            status: segment_status_label(out_score, out_cnt),
        };

        let nic_drop_delta: u64 = interfaces
            .iter()
            .filter(|i| !i.is_loopback)
            .map(|i| i.drop_delta)
            .sum();
        let nic_error_delta: u64 = interfaces
            .iter()
            .filter(|i| !i.is_loopback)
            .map(|i| i.error_delta)
            .sum();

        let in_total_rate = in_rx.unwrap_or(0.0) + in_tx.unwrap_or(0.0);
        let out_total_rate = out_rx.unwrap_or(0.0) + out_tx.unwrap_or(0.0);
        let relay_symmetry_ratio = if in_total_rate >= 256.0 && out_total_rate >= 256.0 {
            Some(out_total_rate / in_total_rate)
        } else {
            None
        };

        flows.sort_by(|a, b| {
            let rate_b = b.rx_bps.unwrap_or(0.0) + b.tx_bps.unwrap_or(0.0);
            let rate_a = a.rx_bps.unwrap_or(0.0) + a.tx_bps.unwrap_or(0.0);
            rate_b
                .total_cmp(&rate_a)
                .then_with(|| {
                    let tot_b = b
                        .rx_bytes
                        .unwrap_or(0)
                        .saturating_add(b.tx_bytes.unwrap_or(0));
                    let tot_a = a
                        .rx_bytes
                        .unwrap_or(0)
                        .saturating_add(a.tx_bytes.unwrap_or(0));
                    tot_b.cmp(&tot_a)
                })
                .then_with(|| a.id.cmp(&b.id))
        });
        flows.truncate(MAX_FLOWS_RETURNED);

        let median_rtt_ms = if rtts.is_empty() {
            None
        } else {
            rtts.sort_by(f64::total_cmp);
            let mid = rtts.len() / 2;
            Some(if rtts.len() % 2 == 1 {
                rtts[mid]
            } else {
                (rtts[mid - 1] + rtts[mid]) / 2.0
            })
        };

        let retrans_ratio_pct = match (dt_secs, self.prev_snmp.as_ref()) {
            (Some(_), Some(prev)) => {
                match (
                    sample.tcp_snmp.retrans_segs,
                    prev.retrans_segs,
                    sample.tcp_snmp.out_segs,
                    prev.out_segs,
                ) {
                    (Some(r_cur), Some(r_old), Some(o_cur), Some(o_old)) => {
                        let dr = r_cur.saturating_sub(r_old);
                        let dout = o_cur.saturating_sub(o_old);
                        if dout > 0 {
                            Some((dr as f64 * 100.0) / dout as f64)
                        } else {
                            Some(0.0)
                        }
                    }
                    _ => None,
                }
            }
            _ => None,
        };

        let tcp_count_from_flows = flows.iter().filter(|f| f.protocol == "TCP").count() as u64;
        let tcp_summary = Some(RemoteTcpSummary {
            established: sample.tcp_snmp.curr_estab.unwrap_or(tcp_count_from_flows),
            retrans_segs_total: sample.tcp_snmp.retrans_segs,
            out_segs_total: sample.tcp_snmp.out_segs,
            in_segs_total: sample.tcp_snmp.in_segs,
            in_errs_total: sample.tcp_snmp.in_errs,
            retrans_ratio_pct,
            median_rtt_ms,
        });

        let stack_score = if dt_secs.is_some() || retrans_ratio_pct.is_some() {
            let mut s = 98.0;
            if let Some(r) = retrans_ratio_pct {
                if r > 5.0 {
                    s -= (33.0 + (r - 5.0) * 4.5).min(55.0);
                } else if r > 2.0 {
                    s -= 9.0 + (r - 2.0) * 8.0;
                } else if r > 0.5 {
                    s -= (r - 0.5) * 6.0;
                }
            }
            s -= (nic_drop_delta as f64 * 6.0).min(35.0);
            s -= (nic_error_delta as f64 * 10.0).min(40.0);
            Some(s.clamp(0.0, 100.0).round() as u32)
        } else {
            None
        };

        let transport_score = if matches!(self.transport, Some(RemoteTransport::SshStream))
            && (ssh_rtt_ms.is_some() || frame_jitter_ms.is_some())
        {
            let mut s = 96.0;
            if let Some(j) = frame_jitter_ms {
                if j > 500.0 {
                    s -= (15.2 + (j - 500.0) * 0.02).min(35.0);
                } else if j > 120.0 {
                    s -= (j - 120.0) * 0.04;
                }
            }
            if let Some(rtt) = ssh_rtt_ms
                && rtt > 350.0
            {
                s -= ((rtt - 350.0) * 0.08).min(25.0);
            }
            Some(s.clamp(0.0, 100.0).round() as u32)
        } else {
            None
        };

        let mut weighted_parts: Vec<(f64, f64)> = Vec::new();
        if let Some(s) = in_score {
            weighted_parts.push((s as f64, 0.35));
        }
        if let Some(s) = out_score {
            weighted_parts.push((s as f64, 0.30));
        }
        if let Some(s) = stack_score {
            weighted_parts.push((s as f64, 0.20));
        }
        if let Some(s) = transport_score {
            weighted_parts.push((s as f64, 0.15));
        }

        let relay_score = if weighted_parts.is_empty() {
            None
        } else {
            let wsum: f64 = weighted_parts.iter().map(|(_, w)| *w).sum();
            let mut val: f64 = weighted_parts.iter().map(|(s, w)| s * w).sum::<f64>() / wsum;
            if nic_drop_delta >= 10 || nic_error_delta >= 5 {
                val = val.min(52.0);
            }
            if retrans_ratio_pct.is_some_and(|r| r >= 5.0) {
                val = val.min(58.0);
            }
            Some(val.clamp(1.0, 100.0).round() as u32)
        };

        let (grade_str, tone_str) = relay_score.map(relay_grade).unwrap_or(("—", "neutral"));

        let (bottleneck, headline, detail, suggestion) = if sample.flow_visibility
            == "interface_only"
        {
            if nic_drop_delta > 0 || nic_error_delta > 0 {
                (
                    "SERVER_NIC_DROPS",
                    "服务器网卡出现新增丢包或错包".to_string(),
                    format!("本采样周期网卡新增丢包 {nic_drop_delta}、错包 {nic_error_delta}。"),
                    "检查服务器带宽限额、ENA 限速或宿主机拥塞。".to_string(),
                )
            } else if retrans_ratio_pct.is_some_and(|r| r >= 3.0) {
                (
                    "TCP_RETRANS_ELEVATED",
                    format!(
                        "服务器 TCP 重传率偏高（{:.2}%）",
                        retrans_ratio_pct.unwrap_or(0.0)
                    ),
                    "Prometheus 模式可观测到协议栈重传上升，但无法拆分入站与出站连接。".to_string(),
                    "切换至 SSH 持久流模式可进一步定位是跨境入站还是服务器出站拥塞。".to_string(),
                )
            } else {
                (
                    "INTERFACE_ONLY",
                    "网卡与协议栈指标平稳".to_string(),
                    "当前为 Prometheus 接口级采样，未见新增丢包或异常重传。".to_string(),
                    "如需按入站/出站转发段精细归因，请使用 SSH 持久流模式。".to_string(),
                )
            }
        } else if nic_drop_delta >= 5 || nic_error_delta >= 3 {
            (
                "SERVER_NIC_DROPS",
                "服务器网卡发生丢包/错包".to_string(),
                format!("非回环网卡本轮新增丢包 {nic_drop_delta}、错包 {nic_error_delta}。"),
                "检查实例网络突发积分、MTU 与驱动队列状态。".to_string(),
            )
        } else if out_score.is_some_and(|s| s < 55) {
            (
                "SERVER_EGRESS_DEGRADED",
                "服务器出站转发段拥塞或高延迟".to_string(),
                format!(
                    "出站中位 RTT {:.1}ms，重传增量 {}，Send-Q {}B。",
                    out_med.unwrap_or(0.0),
                    out_retrans,
                    out_sq
                ),
                "问题位于服务器访问目标站的出站链路，建议检查服务器 DNS、路由或上游机房连通性。"
                    .to_string(),
            )
        } else if in_score.is_some_and(|s| s < 65) && out_score.is_none_or(|s| s >= 75) {
            (
                "CLIENT_TO_SERVER_CONGESTION",
                "客户端→服务器入站转发段拥塞，服务器出站正常".to_string(),
                format!(
                    "入站中位 RTT {:.1}ms（重传 +{}，Send-Q {}B），而服务器出站中位 RTT 仅 {:.1}ms。",
                    in_med.unwrap_or(0.0),
                    in_retrans,
                    in_sq,
                    out_med.unwrap_or(0.0)
                ),
                "瓶颈位于本地运营商到服务器的跨境回程/去程，服务器自身出网健康，可优先尝试切换中转线路或避开高峰时段。".to_string(),
            )
        } else if retrans_ratio_pct.is_some_and(|r| r >= 3.0) {
            (
                "TCP_RETRANS_ELEVATED",
                format!(
                    "服务器 TCP 瞬时重传率偏高（{:.2}%）",
                    retrans_ratio_pct.unwrap_or(0.0)
                ),
                format!(
                    "入站中位 RTT {}、出站中位 RTT {}。",
                    in_med
                        .map(|v| format!("{v:.1}ms"))
                        .unwrap_or_else(|| "—".into()),
                    out_med
                        .map(|v| format!("{v:.1}ms"))
                        .unwrap_or_else(|| "—".into())
                ),
                "持续观察重传集中在入站还是出站段，结合本地 ICMP 判断是否为跨境波动。".to_string(),
            )
        } else if relay_score.is_none() {
            (
                "WAITING",
                "等待连续帧完成分段差分".to_string(),
                "已收到基线快照，下一帧将输出转发质量分与瓶颈归因。".to_string(),
                "保持采集 2–4 秒即可看到完整分段评分。".to_string(),
            )
        } else {
            (
                "HEALTHY",
                "SSH 转发链路各段平稳".to_string(),
                format!(
                    "入站 {}（{} 条）· 出站 {}（{} 条）· TCP 重传 {}。",
                    in_med
                        .map(|v| format!("{v:.1}ms"))
                        .unwrap_or_else(|| "—".into()),
                    in_cnt,
                    out_med
                        .map(|v| format!("{v:.1}ms"))
                        .unwrap_or_else(|| "—".into()),
                    out_cnt,
                    retrans_ratio_pct
                        .map(|v| format!("{v:.2}%"))
                        .unwrap_or_else(|| "等待差分".into())
                ),
                "当前服务器入出站转发与协议栈无明显瓶颈，可结合首页总网络分持续跟踪。".to_string(),
            )
        };

        let relay_quality = Some(RemoteRelayQuality {
            score: relay_score,
            grade: grade_str.to_string(),
            tone: tone_str.to_string(),
            bottleneck: bottleneck.to_string(),
            headline,
            detail,
            suggestion,
            inbound: inbound_seg,
            outbound: outbound_seg,
            ssh_rtt_ms,
            frame_jitter_ms,
            relay_symmetry_ratio,
            nic_drop_delta,
            nic_error_delta,
            tcp_retrans_ratio_pct: retrans_ratio_pct,
            stack_score,
            transport_score,
        });

        self.prev_clock_ms = Some(clock_ms);
        self.prev_interfaces = next_if_map;
        self.prev_flows = next_flow_map;
        self.prev_snmp = Some(sample.tcp_snmp);
        self.sample_count = self.sample_count.saturating_add(1);
        self.status = "live".to_string();
        self.error = None;

        self.history.push_back(RemoteRatePoint {
            observed_at_ms: sample.observed_at_ms,
            rx_bps: total_rx_bps,
            tx_bps: total_tx_bps,
        });
        while self.history.len() > MAX_HISTORY_SAMPLES {
            self.history.pop_front();
        }

        let snap = RemoteFlowSnapshot {
            running: self.running,
            status: self.status.clone(),
            transport: self.transport.clone(),
            target_label: self.target_label.clone(),
            flow_visibility: sample.flow_visibility,
            hostname: sample.hostname,
            kernel: sample.kernel,
            observed_at_ms: Some(sample.observed_at_ms),
            sample_count: self.sample_count,
            interval_secs: self.interval_secs,
            total_rx_bps,
            total_tx_bps,
            total_rx_bytes,
            total_tx_bytes,
            interfaces,
            flows,
            tcp_summary,
            relay_quality,
            history: self.history.iter().cloned().collect(),
            warning: sample.warning,
            error: None,
        };
        self.latest = Some(snap.clone());
        snap
    }

    pub fn snapshot(&self) -> RemoteFlowSnapshot {
        if let Some(mut snap) = self.latest.clone() {
            snap.running = self.running;
            snap.status = self.status.clone();
            snap.error = self.error.clone();
            snap
        } else {
            RemoteFlowSnapshot {
                running: self.running,
                status: self.status.clone(),
                transport: self.transport.clone(),
                target_label: self.target_label.clone(),
                flow_visibility: "idle".to_string(),
                hostname: None,
                kernel: None,
                observed_at_ms: None,
                sample_count: self.sample_count,
                interval_secs: self.interval_secs,
                total_rx_bps: None,
                total_tx_bps: None,
                total_rx_bytes: 0,
                total_tx_bytes: 0,
                interfaces: Vec::new(),
                flows: Vec::new(),
                tcp_summary: None,
                relay_quality: None,
                history: self.history.iter().cloned().collect(),
                warning: None,
                error: self.error.clone(),
            }
        }
    }
}

fn summarize_ssh_stderr(stderr_text: &str, exit_code: Option<i32>) -> String {
    let lower = stderr_text.to_ascii_lowercase();
    if lower.contains("permission denied") || lower.contains("authentication failed") {
        return "SSH 密钥认证失败：请确认已配置免密公钥、~/.ssh/config 或本机 ssh-agent".into();
    }
    if lower.contains("host key verification failed")
        || lower.contains("remote host identification has changed")
    {
        return "SSH 主机指纹校验失败：请检查 known_hosts 是否存在变更或中间人风险".into();
    }
    if lower.contains("connection refused") {
        return "SSH 连接被拒绝：请检查服务器地址、端口及 sshd 服务状态".into();
    }
    if lower.contains("timed out") || lower.contains("operation timed out") {
        return "SSH 连接超时：请检查网络连通性、防火墙或跳板机配置".into();
    }
    if lower.contains("could not resolve hostname") || lower.contains("name or service not known") {
        return "无法解析服务器主机名：请检查域名或 ~/.ssh/config 别名".into();
    }
    let first_line = stderr_text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    if !first_line.is_empty() {
        let clipped: String = first_line.chars().take(180).collect();
        return format!("SSH 连接结束：{clipped}");
    }
    match exit_code {
        Some(code) => format!("SSH 会话异常退出（退出码 {code}）"),
        None => "SSH 会话已断开".into(),
    }
}

fn fetch_prometheus_text(url: &str) -> Result<String, String> {
    let mut command = Command::new(curl_binary());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let output = command
        .args(build_curl_metrics_arguments(url))
        .output()
        .map_err(|_| "无法启动系统 curl 拉取指标".to_string())?;
    if !output.status.success() {
        return Err(match output.status.code() {
            Some(28) => "指标拉取超时".into(),
            Some(35 | 60) => "指标端点 TLS 证书验证失败".into(),
            Some(6) => "指标端点域名解析失败".into(),
            Some(7) => "无法连接到指标端点（连接被拒绝或不可达）".into(),
            Some(22) => "指标端点返回 HTTP 错误状态".into(),
            Some(63) => "指标响应超过 2 MiB 上限".into(),
            Some(code) => format!("指标拉取失败（curl {code}）"),
            None => "指标拉取被中断".into(),
        });
    }
    String::from_utf8(output.stdout).map_err(|_| "指标端点返回的不是有效 UTF-8 文本".to_string())
}

struct ActiveWorker {
    stop_flag: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    ephemeral_key: Arc<Mutex<Option<EphemeralKeyGuard>>>,
    thread: Option<JoinHandle<()>>,
}

impl ActiveWorker {
    fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.child.lock()
            && let Some(mut child) = guard.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Ok(mut key_guard) = self.ephemeral_key.lock()
            && let Some(mut k) = key_guard.take()
        {
            k.burn();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ActiveWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Default)]
pub struct RemoteFlowManager {
    engine: Arc<Mutex<RemoteFlowEngine>>,
    worker: Option<ActiveWorker>,
}

impl RemoteFlowManager {
    pub fn new() -> Self {
        ssh_env_key::sweep_stale_ephemeral_keys();
        Self {
            engine: Arc::new(Mutex::new(RemoteFlowEngine::new())),
            worker: None,
        }
    }

    pub fn snapshot(&self) -> RemoteFlowSnapshot {
        self.engine
            .lock()
            .map(|e| e.snapshot())
            .unwrap_or_else(|_| RemoteFlowEngine::new().snapshot())
    }

    pub fn stop(&mut self) -> RemoteFlowSnapshot {
        if let Some(mut worker) = self.worker.take() {
            worker.stop();
        }
        if let Ok(mut engine) = self.engine.lock() {
            engine.mark_stopped();
            return engine.snapshot();
        }
        self.snapshot()
    }

    pub fn start(&mut self, raw_config: RemoteFlowConfig) -> Result<RemoteFlowSnapshot, String> {
        let config = validate_config(&raw_config)?;
        if let Some(mut worker) = self.worker.take() {
            worker.stop();
        }
        if let Ok(mut engine) = self.engine.lock() {
            engine.begin_session(&config);
        }
        let stop_flag = Arc::new(AtomicBool::new(false));
        let child_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        let ephem_slot: Arc<Mutex<Option<EphemeralKeyGuard>>> = Arc::new(Mutex::new(None));
        let engine_ref = Arc::clone(&self.engine);

        let handle = match config.transport {
            RemoteTransport::SshStream => {
                // 若指定环境变量私钥，强制校验带盐 DPAPI 密文并短暂落地仅所有者可读临时文件，握手首帧后立即覆零销毁。
                // When identity_env_var is set, decrypt salted DPAPI env key into an owner-only ephemeral file and burn on first frame.
                let mut effective_cfg = config.clone();
                if !config.identity_env_var.is_empty() {
                    let guard = ssh_env_key::materialize_env_key(&config.identity_env_var)
                        .inspect_err(|err| {
                            if let Ok(mut eng) = self.engine.lock() {
                                eng.mark_error(err.clone(), false);
                            }
                        })?;
                    let ephem_path = guard
                        .path()
                        .ok_or_else(|| "临时私钥路径无效".to_string())?
                        .display()
                        .to_string();
                    effective_cfg.identity_file = ephem_path;
                    if let Ok(mut slot) = ephem_slot.lock() {
                        *slot = Some(guard);
                    }
                }

                let mut cmd = Command::new(ssh_binary());
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    cmd.creation_flags(0x08000000);
                }
                let mut child = cmd
                    .args(build_ssh_arguments(&effective_cfg))
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .map_err(|e| {
                        if let Ok(mut slot) = ephem_slot.lock()
                            && let Some(mut k) = slot.take()
                        {
                            k.burn();
                        }
                        if let Ok(mut eng) = self.engine.lock() {
                            eng.mark_error(format!("无法启动系统 OpenSSH 客户端：{e}"), false);
                        }
                        format!("无法启动系统 OpenSSH 客户端（{e}）")
                    })?;

                let stdout = child
                    .stdout
                    .take()
                    .ok_or_else(|| "无法读取 SSH 标准输出管道".to_string())?;
                let stderr = child.stderr.take();
                if let Ok(mut slot) = child_slot.lock() {
                    *slot = Some(child);
                }

                let stop_reader = Arc::clone(&stop_flag);
                let child_for_wait = Arc::clone(&child_slot);
                let ephem_for_reader = Arc::clone(&ephem_slot);
                thread::spawn(move || {
                    let burn_ephem = |slot: &Arc<Mutex<Option<EphemeralKeyGuard>>>| {
                        if let Ok(mut guard) = slot.lock()
                            && let Some(mut k) = guard.take()
                        {
                            k.burn();
                        }
                    };
                    let stderr_handle = stderr.map(|mut err_pipe| {
                        thread::spawn(move || {
                            let mut buf = Vec::new();
                            let mut limited = (&mut err_pipe).take(MAX_STDERR_BYTES as u64);
                            let _ = limited.read_to_end(&mut buf);
                            String::from_utf8_lossy(&buf).into_owned()
                        })
                    });

                    let mut reader = BufReader::new(stdout);
                    let mut line = String::new();
                    let mut in_frame = false;
                    let mut frame_buf = String::new();

                    loop {
                        if stop_reader.load(Ordering::SeqCst) {
                            break;
                        }
                        line.clear();
                        match reader.read_line(&mut line) {
                            Ok(0) => break,
                            Ok(_) => {
                                let trimmed = line.trim_end_matches(['\r', '\n']);
                                if trimmed == FRAME_START {
                                    // 收到首帧即说明 SSH 认证已完成，立即覆零销毁临时私钥文件。
                                    burn_ephem(&ephem_for_reader);
                                    in_frame = true;
                                    frame_buf.clear();
                                } else if trimmed == FRAME_END {
                                    if in_frame {
                                        let observed = now_utc_ms();
                                        match parse_ssh_frame(&frame_buf, observed) {
                                            Ok(sample) => {
                                                if let Ok(mut eng) = engine_ref.lock() {
                                                    eng.ingest(sample);
                                                }
                                            }
                                            Err(err) => {
                                                if let Ok(mut eng) = engine_ref.lock() {
                                                    eng.mark_error(err, true);
                                                }
                                            }
                                        }
                                        in_frame = false;
                                        frame_buf.clear();
                                    }
                                } else if in_frame && frame_buf.len() < MAX_METRICS_BYTES {
                                    frame_buf.push_str(trimmed);
                                    frame_buf.push('\n');
                                }
                            }
                            Err(_) => break,
                        }
                    }

                    burn_ephem(&ephem_for_reader);
                    let exit_code = child_for_wait
                        .lock()
                        .ok()
                        .and_then(|mut slot| slot.take())
                        .and_then(|mut c| c.wait().ok())
                        .and_then(|status| status.code());
                    let stderr_text = stderr_handle
                        .and_then(|h| h.join().ok())
                        .unwrap_or_default();

                    if !stop_reader.load(Ordering::SeqCst)
                        && let Ok(mut eng) = engine_ref.lock()
                    {
                        eng.mark_error(summarize_ssh_stderr(&stderr_text, exit_code), false);
                    }
                })
            }
            RemoteTransport::PrometheusHttp => {
                let stop_poller = Arc::clone(&stop_flag);
                let url = config.metrics_url.clone();
                let interval = Duration::from_secs(config.interval_secs);
                thread::spawn(move || {
                    let started = Instant::now();
                    while !stop_poller.load(Ordering::SeqCst) {
                        let observed = now_utc_ms();
                        let mono = started.elapsed().as_millis() as u64;
                        match fetch_prometheus_text(&url)
                            .and_then(|body| parse_prometheus_metrics(&body, observed, mono))
                        {
                            Ok(sample) => {
                                if !stop_poller.load(Ordering::SeqCst)
                                    && let Ok(mut eng) = engine_ref.lock()
                                {
                                    eng.ingest(sample);
                                }
                            }
                            Err(err) => {
                                if !stop_poller.load(Ordering::SeqCst)
                                    && let Ok(mut eng) = engine_ref.lock()
                                {
                                    eng.mark_error(err, true);
                                }
                            }
                        }
                        // 分片睡眠，确保点击停止后 100ms 内退出后台线程。
                        // Sleep in short slices so stop() finishes promptly.
                        let wake = Instant::now() + interval;
                        while !stop_poller.load(Ordering::SeqCst) && Instant::now() < wake {
                            thread::sleep(Duration::from_millis(100));
                        }
                    }
                })
            }
        };

        self.worker = Some(ActiveWorker {
            stop_flag,
            child: child_slot,
            ephemeral_key: ephem_slot,
            thread: Some(handle),
        });
        Ok(self.snapshot())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ssh_config_aliases_and_skips_wildcards() {
        let cfg = r#"
# comment
Host *
    ServerAliveInterval 60

Host prod-edge staging-eu
    HostName 203.0.113.10
    User ops
    Port 2222
    IdentityFile "~/.ssh/id_ed25519"
    ProxyJump bastion.example.net
    HostKeyAlias legacy-edge-ip

Host !ignored-box
    HostName 198.51.100.5
"#;
        let hosts = parse_ssh_config(cfg);
        assert_eq!(hosts.len(), 2);
        assert_eq!(hosts[0].alias, "prod-edge");
        assert_eq!(hosts[0].host_name.as_deref(), Some("203.0.113.10"));
        assert_eq!(hosts[0].user.as_deref(), Some("ops"));
        assert_eq!(hosts[0].port, Some(2222));
        assert_eq!(hosts[0].identity_file.as_deref(), Some("~/.ssh/id_ed25519"));
        assert_eq!(hosts[0].proxy_jump.as_deref(), Some("bastion.example.net"));
        assert_eq!(hosts[0].host_key_alias.as_deref(), Some("legacy-edge-ip"));
        assert_eq!(hosts[1].alias, "staging-eu");

        let known = parse_known_hosts(
            "# comment\n\
             |1|hashed== ssh-ed25519 AAAA\n\
             3.25.239.76 ssh-ed25519 BBBB\n\
             [edge.example.net]:2222,203.0.113.5 ssh-ed25519 CCCC\n\
             @revoked old.example.net ssh-rsa DDDD\n",
        );
        assert_eq!(
            known,
            vec!["3.25.239.76", "edge.example.net", "203.0.113.5"]
        );
        assert!(is_private_key_filename(
            "LightsailDefaultKey-ap-southeast-2.pem"
        ));
        assert!(is_private_key_filename("id_ed25519"));
        assert!(!is_private_key_filename("id_ed25519.pub"));
        assert!(!is_private_key_filename("known_hosts"));
    }

    #[test]
    fn validates_configs_and_blocks_option_injection_and_inline_creds() {
        let bad_ssh = RemoteFlowConfig {
            transport: RemoteTransport::SshStream,
            host: "-oProxyCommand=calc".into(),
            port: 22,
            user: "root".into(),
            identity_file: String::new(),
            identity_env_var: String::new(),
            jump_host: String::new(),
            host_key_alias: String::new(),
            host_key_policy: HostKeyPolicy::AcceptNew,
            metrics_url: String::new(),
            interval_secs: 2,
        };
        assert!(validate_config(&bad_ssh).is_err());

        let bad_url = RemoteFlowConfig {
            transport: RemoteTransport::PrometheusHttp,
            host: String::new(),
            port: 22,
            user: String::new(),
            identity_file: String::new(),
            identity_env_var: String::new(),
            jump_host: String::new(),
            host_key_alias: String::new(),
            host_key_policy: HostKeyPolicy::AcceptNew,
            metrics_url: "http://admin:secret@127.0.0.1:9100/metrics".into(),
            interval_secs: 2,
        };
        assert!(validate_config(&bad_url).is_err());

        let ok_ssh = RemoteFlowConfig {
            host: "edge-01.example.net".into(),
            port: 2200,
            user: "ubuntu".into(),
            host_key_alias: "old-edge-key".into(),
            ..bad_ssh
        };
        let clean = validate_config(&ok_ssh).unwrap();
        let args = build_ssh_arguments(&clean);
        assert!(args.contains(&"BatchMode=yes".to_string()));
        assert!(args.contains(&"StrictHostKeyChecking=accept-new".to_string()));
        assert!(args.contains(&"HostKeyAlias=old-edge-key".to_string()));
        assert!(args.contains(&"--".to_string()));
        assert!(args.contains(&"ubuntu@edge-01.example.net".to_string()));
        assert!(!args.iter().any(|a| a.contains("StrictHostKeyChecking=no")));
    }

    #[test]
    fn parses_proc_net_dev_snmp_and_ss_two_line_output() {
        let frame = "\
META\tedge-sg-01\tLinux 6.8.0\t1234.50 456.00
SEC:DEV
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo: 1000 10 0 0 0 0 0 0 1000 10 0 0 0 0 0 0
  eth0: 500000 400 1 2 0 0 0 0 250000 300 0 1 0 0 0 0
SEC:SNMP
Tcp: RtoAlgorithm RtoMin RtoMax MaxConn ActiveOpens PassiveOpens AttemptFails EstabResets CurrEstab InSegs OutSegs RetransSegs InErrs OutRsts InCsumErrors
Tcp: 1 200 120000 -1 12 34 0 0 8 9000 10000 50 1 2 0
SEC:SS_TCP
Recv-Q Send-Q Local Address:Port Peer Address:Port Process
0 0 10.0.0.5:443 203.0.113.88:52010 users:((\"nginx\",pid=1024,fd=12))
\t cubic wscale:7,7 rto:228 rtt:24.5/3.2 cwnd:10 bytes_sent:80000 bytes_acked:79000 bytes_received:120000 retrans:0/2
0 0 [::ffff:10.0.0.5]:22 [::ffff:198.51.100.7]:61001 users:((\"sshd\",pid=401,fd=4))
\t cubic rtt:12.0/1.5 bytes_sent:4000 bytes_received:2000
SEC:SS_UDP
Recv-Q Send-Q Local Address:Port Peer Address:Port Process
0 0 10.0.0.5:51820 198.51.100.9:51820 users:((\"wireguard\",pid=9,fd=3))
";
        let sample = parse_ssh_frame(frame, 10_000).unwrap();
        assert_eq!(sample.hostname.as_deref(), Some("edge-sg-01"));
        assert_eq!(sample.monotonic_ms, Some(1_234_500));
        assert_eq!(sample.interfaces.len(), 2);
        assert_eq!(sample.tcp_snmp.curr_estab, Some(8));
        assert_eq!(sample.tcp_snmp.retrans_segs, Some(50));
        assert_eq!(sample.flows.len(), 3);
        assert_eq!(sample.flows[0].process.as_deref(), Some("nginx"));
        assert_eq!(sample.flows[0].pid, Some(1024));
        assert_eq!(sample.flows[0].tx_bytes, Some(80_000));
        assert_eq!(sample.flows[0].rx_bytes, Some(120_000));
        assert_eq!(sample.flows[0].rtt_ms, Some(24.5));
        assert_eq!(sample.flows[0].retrans_total, Some(2));
        assert_eq!(sample.flows[1].remote_addr, "198.51.100.7");
        assert_eq!(sample.flows[2].protocol, "UDP");
    }

    #[test]
    fn engine_computes_differential_rates_and_rebaselines_gaps_and_rollbacks() {
        let mut engine = RemoteFlowEngine::new();
        let cfg = RemoteFlowConfig {
            transport: RemoteTransport::SshStream,
            host: "edge-01".into(),
            port: 22,
            user: "ops".into(),
            identity_file: String::new(),
            identity_env_var: String::new(),
            jump_host: String::new(),
            host_key_alias: String::new(),
            host_key_policy: HostKeyPolicy::AcceptNew,
            metrics_url: String::new(),
            interval_secs: 2,
        };
        engine.begin_session(&cfg);

        let make_sample = |mono_ms: u64,
                           rx: u64,
                           tx: u64,
                           flow_rx: u64,
                           flow_tx: u64,
                           retrans: u64,
                           out_segs: u64| RawRemoteSample {
            observed_at_ms: mono_ms,
            monotonic_ms: Some(mono_ms),
            hostname: Some("edge-01".into()),
            kernel: Some("Linux 6.8".into()),
            flow_visibility: "full_ss".into(),
            interfaces: vec![
                RawInterfaceCounter {
                    name: "lo".into(),
                    rx_bytes: rx * 10,
                    rx_packets: 100,
                    rx_errors: 0,
                    rx_drops: 0,
                    tx_bytes: tx * 10,
                    tx_packets: 100,
                    tx_errors: 0,
                    tx_drops: 0,
                },
                RawInterfaceCounter {
                    name: "eth0".into(),
                    rx_bytes: rx,
                    rx_packets: 200,
                    rx_errors: 0,
                    rx_drops: 1,
                    tx_bytes: tx,
                    tx_packets: 150,
                    tx_errors: 0,
                    tx_drops: 0,
                },
            ],
            flows: vec![RawFlowCounter {
                protocol: "TCP".into(),
                state: "ESTAB".into(),
                local_addr: "10.0.0.5".into(),
                local_port: 443,
                remote_addr: "203.0.113.88".into(),
                remote_port: 50000,
                process: Some("nginx".into()),
                pid: Some(100),
                recv_q: 0,
                send_q: 0,
                rx_bytes: Some(flow_rx),
                tx_bytes: Some(flow_tx),
                rtt_ms: Some(18.0),
                retrans_total: Some(1),
                cwnd: Some(10),
            }],
            tcp_snmp: RawTcpSnmp {
                curr_estab: Some(5),
                in_segs: Some(1000),
                out_segs: Some(out_segs),
                retrans_segs: Some(retrans),
                in_errs: Some(0),
            },
            warning: None,
        };

        let first = engine.ingest(make_sample(10_000, 1000, 500, 100, 50, 10, 1000));
        assert_eq!(first.total_rx_bps, None);
        assert_eq!(first.flows[0].rx_bps, None);

        let second = engine.ingest(make_sample(12_000, 5000, 2500, 2100, 1050, 12, 1200));
        // Non-loopback only: eth0 delta = 4000B / 2s = 2000 B/s
        assert_eq!(second.total_rx_bps, Some(2000.0));
        assert_eq!(second.total_tx_bps, Some(1000.0));
        assert_eq!(second.flows[0].rx_bps, Some(1000.0));
        assert_eq!(second.flows[0].tx_bps, Some(500.0));
        assert_eq!(
            second.tcp_summary.as_ref().unwrap().retrans_ratio_pct,
            Some(1.0)
        );

        // Large gap (> 10s) must rebaseline without fabricating rates
        let gapped = engine.ingest(make_sample(30_000, 9000, 4500, 4100, 2050, 13, 1400));
        assert_eq!(gapped.total_rx_bps, None);

        // Counter rollback must produce None instead of underflow
        let rolled = engine.ingest(make_sample(32_000, 100, 100, 10, 10, 13, 1500));
        assert_eq!(rolled.total_rx_bps, None);
    }

    #[test]
    fn parses_prometheus_node_exporter_metrics() {
        let body = r#"
# HELP node_network_receive_bytes_total Network device statistic receive_bytes.
# TYPE node_network_receive_bytes_total counter
node_uname_info{nodename="prod-hk-01",release="6.6.12",sysname="Linux"} 1
node_network_receive_bytes_total{device="eth0"} 1.5e+06
node_network_transmit_bytes_total{device="eth0"} 750000
node_network_receive_packets_total{device="eth0"} 1200
node_network_transmit_packets_total{device="eth0"} 900
node_network_receive_drop_total{device="eth0"} 3
node_netstat_Tcp_CurrEstab 42
node_netstat_Tcp_OutSegs 50000
node_netstat_Tcp_RetransSegs 25
"#;
        let sample = parse_prometheus_metrics(body, 20_000, 1000).unwrap();
        assert_eq!(sample.hostname.as_deref(), Some("prod-hk-01"));
        assert_eq!(sample.kernel.as_deref(), Some("Linux 6.6.12"));
        assert_eq!(sample.flow_visibility, "interface_only");
        assert_eq!(sample.interfaces.len(), 1);
        assert_eq!(sample.interfaces[0].rx_bytes, 1_500_000);
        assert_eq!(sample.interfaces[0].tx_bytes, 750_000);
        assert_eq!(sample.interfaces[0].rx_drops, 3);
        assert_eq!(sample.tcp_snmp.curr_estab, Some(42));
    }

    #[test]
    fn parses_proc_net_tcp_fallback_v4_and_v6() {
        let v4 = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0500000A:01BB 587100CB:C350 01 00000000:00000000 00:00000000 00000000     0        0 12345
   1: 00000000:0016 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 12346
";
        let flows = parse_proc_net_tcp(v4, false);
        assert_eq!(flows.len(), 1);
        assert_eq!(flows[0].local_addr, "10.0.0.5");
        assert_eq!(flows[0].local_port, 443);
        assert_eq!(flows[0].remote_addr, "203.0.113.88");
        assert_eq!(flows[0].remote_port, 50000);
    }

    #[test]
    fn relay_quality_separates_inbound_congestion_from_fast_server_egress() {
        let mut engine = RemoteFlowEngine::new();
        let cfg = RemoteFlowConfig {
            transport: RemoteTransport::SshStream,
            host: "relay-syd".into(),
            port: 22,
            user: "admin".into(),
            identity_file: String::new(),
            identity_env_var: String::new(),
            jump_host: String::new(),
            host_key_alias: String::new(),
            host_key_policy: HostKeyPolicy::Strict,
            metrics_url: String::new(),
            interval_secs: 2,
        };
        engine.begin_session(&cfg);

        let build = |mono_ms: u64,
                     in_rx: u64,
                     in_tx: u64,
                     in_rtt: f64,
                     in_ret: u64,
                     in_sq: u64,
                     out_rx: u64,
                     out_tx: u64,
                     out_rtt: f64,
                     nic_drops: u64| RawRemoteSample {
            observed_at_ms: mono_ms,
            monotonic_ms: Some(mono_ms),
            hostname: Some("relay-syd".into()),
            kernel: Some("Linux 6.12".into()),
            flow_visibility: "full_ss".into(),
            interfaces: vec![RawInterfaceCounter {
                name: "ens5".into(),
                rx_bytes: in_rx + out_rx,
                rx_packets: 500,
                rx_errors: 0,
                rx_drops: nic_drops,
                tx_bytes: in_tx + out_tx,
                tx_packets: 500,
                tx_errors: 0,
                tx_drops: 0,
            }],
            flows: vec![
                RawFlowCounter {
                    protocol: "TCP".into(),
                    state: "ESTAB".into(),
                    local_addr: "172.26.0.5".into(),
                    local_port: 443,
                    remote_addr: "198.51.100.10".into(),
                    remote_port: 41000,
                    process: None,
                    pid: None,
                    recv_q: 0,
                    send_q: in_sq,
                    rx_bytes: Some(in_rx),
                    tx_bytes: Some(in_tx),
                    rtt_ms: Some(in_rtt),
                    retrans_total: Some(in_ret),
                    cwnd: Some(10),
                },
                RawFlowCounter {
                    protocol: "TCP".into(),
                    state: "ESTAB".into(),
                    local_addr: "172.26.0.5".into(),
                    local_port: 48120,
                    remote_addr: "203.0.113.20".into(),
                    remote_port: 443,
                    process: None,
                    pid: None,
                    recv_q: 0,
                    send_q: 0,
                    rx_bytes: Some(out_rx),
                    tx_bytes: Some(out_tx),
                    rtt_ms: Some(out_rtt),
                    retrans_total: Some(0),
                    cwnd: Some(18),
                },
                RawFlowCounter {
                    protocol: "TCP".into(),
                    state: "ESTAB".into(),
                    local_addr: "172.26.0.5".into(),
                    local_port: 22,
                    remote_addr: "198.51.100.10".into(),
                    remote_port: 51000,
                    process: Some("sshd".into()),
                    pid: Some(12),
                    recv_q: 0,
                    send_q: 0,
                    rx_bytes: Some(1000),
                    tx_bytes: Some(2000),
                    rtt_ms: Some(280.0),
                    retrans_total: Some(0),
                    cwnd: Some(10),
                },
            ],
            tcp_snmp: RawTcpSnmp {
                curr_estab: Some(3),
                in_segs: Some(2000),
                out_segs: Some(2000 + mono_ms / 10),
                retrans_segs: Some(10 + in_ret),
                in_errs: Some(0),
            },
            warning: None,
        };

        let _ = engine.ingest(build(10_000, 1000, 1000, 310.0, 2, 0, 1000, 1000, 1.5, 0));
        let congested = engine.ingest(build(
            12_000, 5000, 5000, 380.0, 8, 80_000, 5000, 5000, 1.8, 0,
        ));
        let rq = congested.relay_quality.as_ref().unwrap();
        assert_eq!(rq.bottleneck, "CLIENT_TO_SERVER_CONGESTION");
        assert!(rq.inbound.score.unwrap() < 60);
        assert!(rq.outbound.score.unwrap() >= 90);
        assert!(
            rq.relay_symmetry_ratio
                .is_some_and(|r| (r - 1.0).abs() < 0.05)
        );

        let dropped = engine.ingest(build(14_000, 9000, 9000, 200.0, 8, 0, 9000, 9000, 1.8, 12));
        let rq_drop = dropped.relay_quality.as_ref().unwrap();
        assert_eq!(rq_drop.bottleneck, "SERVER_NIC_DROPS");
        assert!(rq_drop.score.unwrap() <= 52);
    }

    #[test]
    #[ignore = "requires live SSH target via WIESLER_LIVE_SSH_* env vars"]
    fn live_ssh_stream_acceptance() {
        let host = std::env::var("WIESLER_LIVE_SSH_HOST").expect("WIESLER_LIVE_SSH_HOST");
        let user = std::env::var("WIESLER_LIVE_SSH_USER").unwrap_or_default();
        let mut identity_file = std::env::var("WIESLER_LIVE_SSH_KEY").unwrap_or_default();
        let mut identity_env_var = std::env::var("WIESLER_LIVE_SSH_KEY_ENV").unwrap_or_default();
        // 若指定 WIESLER_LIVE_SSH_USE_SALTED_ENV=1，则在测试进程内用随机盐+DPAPI加密私钥进环境变量，验证零明文路径握手与阅后即焚。
        if std::env::var("WIESLER_LIVE_SSH_USE_SALTED_ENV")
            .ok()
            .as_deref()
            == Some("1")
            && !identity_file.is_empty()
        {
            let var_name = "WIESLER_LIVE_SALTED_KEY_TEST";
            let status = ssh_env_key::encrypt_file_to_env(&identity_file, var_name, false)
                .expect("salted DPAPI encrypt");
            assert!(status.encrypted_valid);
            identity_file.clear();
            identity_env_var = var_name.to_string();
        }
        let host_key_alias = std::env::var("WIESLER_LIVE_SSH_HOSTKEY_ALIAS").unwrap_or_default();
        let mut manager = RemoteFlowManager::new();
        let cfg = RemoteFlowConfig {
            transport: RemoteTransport::SshStream,
            host,
            port: 22,
            user,
            identity_file,
            identity_env_var,
            jump_host: String::new(),
            host_key_alias,
            host_key_policy: HostKeyPolicy::Strict,
            metrics_url: String::new(),
            interval_secs: 2,
        };
        manager.start(cfg).unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut snap = manager.snapshot();
        while Instant::now() < deadline && snap.sample_count < 3 && snap.error.is_none() {
            thread::sleep(Duration::from_millis(200));
            snap = manager.snapshot();
        }
        let stopped = manager.stop();
        assert!(snap.error.is_none(), "live ssh error: {:?}", snap.error);
        assert!(snap.sample_count >= 2, "expected >=2 frames: {snap:?}");
        assert!(snap.total_rx_bps.is_some());
        assert!(snap.total_tx_bps.is_some());
        assert!(!stopped.running);

        let tcp = snap.tcp_summary.as_ref();
        println!(
            "LIVE_OK host={:?} kernel={:?} frames={} visibility={} rx_bps={:.1} tx_bps={:.1} rx_total={} tx_total={} estab={:?} med_rtt={:?} retrans_pct={:?} flows={} warn={:?}",
            snap.hostname,
            snap.kernel,
            snap.sample_count,
            snap.flow_visibility,
            snap.total_rx_bps.unwrap_or(0.0),
            snap.total_tx_bps.unwrap_or(0.0),
            snap.total_rx_bytes,
            snap.total_tx_bytes,
            tcp.map(|t| t.established),
            tcp.and_then(|t| t.median_rtt_ms),
            tcp.and_then(|t| t.retrans_ratio_pct),
            snap.flows.len(),
            snap.warning
        );
        if let Some(rq) = snap.relay_quality.as_ref() {
            println!(
                "RELAY_QUALITY score={:?} grade={} bottleneck={} headline={} in_score={:?}(med={:?},p90={:?},j={:?},cnt={},sq={}) out_score={:?}(med={:?},p90={:?},cnt={}) stack={:?} trans={:?}(ssh_rtt={:?},fj={:?},sym={:?})",
                rq.score,
                rq.grade,
                rq.bottleneck,
                rq.headline,
                rq.inbound.score,
                rq.inbound.median_rtt_ms,
                rq.inbound.p90_rtt_ms,
                rq.inbound.rtt_jitter_ms,
                rq.inbound.active_flows,
                rq.inbound.send_q_bytes,
                rq.outbound.score,
                rq.outbound.median_rtt_ms,
                rq.outbound.p90_rtt_ms,
                rq.outbound.active_flows,
                rq.stack_score,
                rq.transport_score,
                rq.ssh_rtt_ms,
                rq.frame_jitter_ms,
                rq.relay_symmetry_ratio
            );
        }
        for iface in &snap.interfaces {
            println!(
                "IF name={} kind={} rx_bps={:.1} tx_bps={:.1} rx_pps={:.1} tx_pps={:.1} rx_bytes={} tx_bytes={} drops={} errs={} drop_d={}",
                iface.name,
                iface.kind,
                iface.rx_bps.unwrap_or(0.0),
                iface.tx_bps.unwrap_or(0.0),
                iface.rx_pps.unwrap_or(0.0),
                iface.tx_pps.unwrap_or(0.0),
                iface.rx_bytes,
                iface.tx_bytes,
                iface.rx_drops + iface.tx_drops,
                iface.rx_errors + iface.tx_errors,
                iface.drop_delta
            );
        }
        let inbound_443 = snap.flows.iter().filter(|f| f.local_port == 443).count();
        let outbound_443 = snap
            .flows
            .iter()
            .filter(|f| f.remote_port == 443 && f.local_port != 443)
            .count();
        let ssh_22 = snap.flows.iter().filter(|f| f.local_port == 22).count();
        let udp_cnt = snap.flows.iter().filter(|f| f.protocol == "UDP").count();
        println!(
            "FLOW_BREAKDOWN total={} inbound_443={} outbound_443={} ssh_22={} udp={}",
            snap.flows.len(),
            inbound_443,
            outbound_443,
            ssh_22,
            udp_cnt
        );
        for f in snap.flows.iter().take(6) {
            let role = if f.local_port == 443 {
                "IN:443"
            } else if f.local_port == 22 {
                "SSH:22"
            } else {
                "OUT"
            };
            println!(
                "TOP_FLOW role={} proto={} lport={} rport={} rx_bps={:?} tx_bps={:?} rx_b={:?} tx_b={:?} rtt={:?} retrans={:?}",
                role,
                f.protocol,
                f.local_port,
                f.remote_port,
                f.rx_bps.map(|v| v.round()),
                f.tx_bps.map(|v| v.round()),
                f.rx_bytes,
                f.tx_bytes,
                f.rtt_ms,
                f.retrans_total
            );
        }
    }

    #[test]
    fn parses_proxy_nodes_without_secrets_and_correlates_cloud_key_and_alias() {
        let yaml = r#"
external-controller: 127.0.0.1:9097
secret: super-secret-never-read
proxies:
  - name: "VPS-Reality-443"
    type: vless
    server: 3.107.70.164
    port: 443
    uuid: 11111111-2222-3333-4444-555555555555
  - { name: "Relay-SG01", type: trojan, server: relay.example.com, password: "nope" }
  - name: "Local-Test"
    type: socks5
    server: 127.0.0.1
proxy-groups:
  - name: PROXY
"#;
        let nodes = parse_proxy_nodes_from_yaml(yaml);
        assert_eq!(nodes.len(), 2);
        assert_eq!(
            nodes[0],
            (
                "VPS-Reality-443".to_string(),
                "vless".to_string(),
                "3.107.70.164".to_string()
            )
        );
        assert_eq!(
            nodes[1],
            (
                "Relay-SG01".to_string(),
                "trojan".to_string(),
                "relay.example.com".to_string()
            )
        );

        let regions = parse_aws_config_regions("[profile AWSVPS]\nregion = ap-southeast-2\n");
        assert_eq!(regions, vec!["ap-southeast-2".to_string()]);

        let keys = vec![
            SshKeyEntry {
                name: "id_ed25519".into(),
                path: "/tmp/id_ed25519".into(),
            },
            SshKeyEntry {
                name: "LightsailDefaultKey-ap-southeast-2.pem".into(),
                path: "/tmp/LightsailDefaultKey-ap-southeast-2.pem".into(),
            },
        ];
        assert_eq!(
            suggest_cloud_key_for_ip(&keys, &regions).as_deref(),
            Some("/tmp/LightsailDefaultKey-ap-southeast-2.pem")
        );
        assert_eq!(
            suggest_host_key_alias_for_ip(
                "3.107.70.164",
                &["54.66.111.171".into(), "3.25.239.76".into()]
            )
            .as_deref(),
            Some("3.25.239.76")
        );
    }
}
