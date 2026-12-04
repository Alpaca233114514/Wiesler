use crate::probes::rf::{WifiHealth, collect_local_wifi, now_epoch_ms};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, sync::mpsc::SyncSender};

const IF_TYPE_ETHERNET_CSMACD: u32 = 6;
const IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;
const IF_TYPE_PROP_VIRTUAL: u32 = 53;
const IF_TYPE_IEEE80211: u32 = 71;
const IF_TYPE_TUNNEL: u32 = 131;
const IF_TYPE_WWANPP: u32 = 243;
const IF_TYPE_WWANPP2: u32 = 244;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SystemNetworkSnapshot {
    pub observed_at_ms: u64,
    pub connected: bool,
    pub transport_kind: String,
    pub transport_label: String,
    pub is_wifi: bool,
    pub is_ethernet: bool,
    pub is_vpn: bool,
    pub interface_name: Option<String>,
    pub interface_description: Option<String>,
    pub local_ips: Vec<String>,
    pub gateways: Vec<String>,
    pub dns_servers: Vec<String>,
    pub mtu: Option<u32>,
    pub link_speed_mbps: Option<f64>,
    pub wifi: Option<WifiHealth>,
    pub fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterSnapshot {
    pub name: String,
    pub description: String,
    pub if_type: u32,
    pub oper_up: bool,
    pub ipv4_index: u32,
    pub mtu: Option<u32>,
    pub receive_link_speed_bps: Option<u64>,
    pub local_ips: Vec<String>,
    pub gateways: Vec<String>,
    pub dns_servers: Vec<String>,
}

fn is_routable_ip(raw: &str) -> bool {
    let Ok(ip) = raw.trim().parse::<std::net::IpAddr>() else {
        return false;
    };
    match ip {
        std::net::IpAddr::V4(v4) => {
            !v4.is_unspecified() && !v4.is_loopback() && !v4.is_link_local()
        }
        std::net::IpAddr::V6(v6) => {
            let seg0 = v6.segments()[0];
            let is_link_local = (seg0 & 0xffc0) == 0xfe80;
            !v6.is_unspecified() && !v6.is_loopback() && !is_link_local
        }
    }
}

fn is_virtual_host_adapter(adapter: &AdapterSnapshot) -> bool {
    if adapter.if_type == IF_TYPE_SOFTWARE_LOOPBACK {
        return true;
    }
    let hay = format!(
        "{} {}",
        adapter.name.to_ascii_lowercase(),
        adapter.description.to_ascii_lowercase()
    );
    [
        "vethernet",
        "wsl",
        "vmware network adapter vmnet",
        "virtualbox host-only",
        "loopback",
        "teredo",
        "isatap",
        "6to4",
        "bluetooth",
        "wi-fi direct",
        "npcap",
        "kernel debug",
    ]
    .iter()
    .any(|token| hay.contains(token))
}

fn is_vpn_adapter(adapter: &AdapterSnapshot) -> bool {
    if adapter.if_type == IF_TYPE_TUNNEL || adapter.if_type == IF_TYPE_PROP_VIRTUAL {
        return !is_virtual_host_adapter(adapter);
    }
    let hay = format!(
        "{} {}",
        adapter.name.to_ascii_lowercase(),
        adapter.description.to_ascii_lowercase()
    );
    [
        "wintun",
        "wireguard",
        "mihomo",
        "clash",
        "sing-box",
        "tailscale",
        "zerotier",
        "openvpn",
        "tap-windows",
        "anyconnect",
        "globalprotect",
        "nordlynx",
        "mullvad",
        "virtual private",
        " vpn",
        "vpn ",
    ]
    .iter()
    .any(|token| hay.contains(token))
        || adapter.name.eq_ignore_ascii_case("meta")
        || adapter.name.eq_ignore_ascii_case("vpn")
        || adapter.name.to_ascii_lowercase().starts_with("tun")
}

fn is_wifi_adapter(adapter: &AdapterSnapshot) -> bool {
    adapter.if_type == IF_TYPE_IEEE80211 && !is_virtual_host_adapter(adapter)
}

fn is_cellular_adapter(adapter: &AdapterSnapshot) -> bool {
    matches!(adapter.if_type, IF_TYPE_WWANPP | IF_TYPE_WWANPP2) && !is_virtual_host_adapter(adapter)
}

fn is_ethernet_adapter(adapter: &AdapterSnapshot) -> bool {
    adapter.if_type == IF_TYPE_ETHERNET_CSMACD
        && !is_vpn_adapter(adapter)
        && !is_virtual_host_adapter(adapter)
}

fn adapter_has_uplink(adapter: &AdapterSnapshot, wifi: Option<&WifiHealth>) -> bool {
    let routable = adapter.local_ips.iter().any(|ip| is_routable_ip(ip));
    if !adapter.gateways.is_empty() && routable {
        return true;
    }
    if is_wifi_adapter(adapter) && wifi.is_some_and(|w| w.available) {
        return true;
    }
    routable && !adapter.dns_servers.is_empty()
}

fn canonical_sorted(values: &[String]) -> String {
    let set: BTreeSet<&str> = values
        .iter()
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .collect();
    set.into_iter().collect::<Vec<_>>().join(",")
}

/// 综合活跃网卡、默认路由索引与 Wi-Fi 状态生成稳定快照与变更指纹。
/// Combine active adapters, best-route index, and Wi-Fi telemetry into a deterministic network snapshot.
pub fn summarize_adapters(
    adapters: &[AdapterSnapshot],
    best_if_index: Option<u32>,
    wifi: Option<WifiHealth>,
    observed_at_ms: u64,
) -> SystemNetworkSnapshot {
    let active: Vec<&AdapterSnapshot> = adapters
        .iter()
        .filter(|a| a.oper_up && a.if_type != IF_TYPE_SOFTWARE_LOOPBACK)
        .collect();

    let active_vpn: Option<&AdapterSnapshot> = active
        .iter()
        .copied()
        .filter(|a| is_vpn_adapter(a))
        .find(|a| {
            best_if_index.is_some_and(|idx| idx != 0 && a.ipv4_index == idx)
                || a.local_ips.iter().any(|ip| is_routable_ip(ip))
                || !a.gateways.is_empty()
        });
    let is_vpn = active_vpn.is_some();

    let wifi_ref = wifi.as_ref().filter(|w| w.available);

    // 优先选择具备真实网关/可路由地址的物理网卡，防止 WSL/Hyper-V/Clash TUN 在断网后伪装在线。
    // Prefer physical adapters with real uplinks so local TUN or hypervisor switches cannot mask offline state.
    let mut physical_candidates: Vec<&AdapterSnapshot> = active
        .iter()
        .copied()
        .filter(|a| {
            (is_wifi_adapter(a) || is_ethernet_adapter(a) || is_cellular_adapter(a))
                && adapter_has_uplink(a, wifi_ref)
        })
        .collect();

    physical_candidates.sort_by_key(|a| {
        let route_rank = if best_if_index.is_some_and(|idx| idx != 0 && a.ipv4_index == idx) {
            0
        } else {
            1
        };
        let gw_rank = if !a.gateways.is_empty() { 0 } else { 1 };
        let kind_rank = if is_ethernet_adapter(a) {
            0
        } else if is_wifi_adapter(a) {
            1
        } else {
            2
        };
        (route_rank, gw_rank, kind_rank, a.ipv4_index)
    });

    let primary = physical_candidates.first().copied();
    let Some(primary) = primary else {
        return SystemNetworkSnapshot {
            observed_at_ms,
            connected: false,
            transport_kind: "offline".into(),
            transport_label: "未连接网络".into(),
            is_wifi: false,
            is_ethernet: false,
            is_vpn,
            interface_name: None,
            interface_description: None,
            local_ips: Vec::new(),
            gateways: Vec::new(),
            dns_servers: Vec::new(),
            mtu: None,
            link_speed_mbps: None,
            wifi: wifi.filter(|w| w.available),
            fingerprint: "offline".into(),
        };
    };

    let is_wifi = is_wifi_adapter(primary);
    let is_ethernet = is_ethernet_adapter(primary);
    let is_cellular = is_cellular_adapter(primary);
    let (transport_kind, transport_label) = if is_wifi {
        ("wifi", "Wi-Fi")
    } else if is_ethernet {
        ("ethernet", "以太网")
    } else if is_cellular {
        ("cellular", "移动网络")
    } else if is_vpn {
        ("vpn", "VPN")
    } else {
        ("other", "本机网络")
    };

    let mut dns_servers = Vec::new();
    if let Some(vpn) = active_vpn {
        for server in &vpn.dns_servers {
            if !dns_servers.contains(server) {
                dns_servers.push(server.clone());
            }
        }
    }
    for server in &primary.dns_servers {
        if !dns_servers.contains(server) {
            dns_servers.push(server.clone());
        }
    }

    let local_ips: Vec<String> = primary
        .local_ips
        .iter()
        .filter(|ip| is_routable_ip(ip))
        .cloned()
        .collect();
    let gateways = primary.gateways.clone();
    let effective_wifi = if is_wifi {
        wifi.filter(|w| w.available)
    } else {
        None
    };
    let link_speed_mbps = effective_wifi.as_ref().and_then(|w| w.rx_mbps).or_else(|| {
        primary
            .receive_link_speed_bps
            .filter(|&bps| bps > 0 && bps < u64::MAX)
            .map(|bps| bps as f64 / 1_000_000.0)
    });

    // 指纹有意排除 RSSI/速率等瞬时抖动项，只在接入类型、接口、IP、网关、DNS、VPN 或 SSID 变化时翻转。
    // Exclude volatile RSSI/speed metrics so fingerprint flips only on real network transitions.
    let ssid = effective_wifi
        .as_ref()
        .and_then(|w| w.ssid.as_deref())
        .unwrap_or("");
    let vpn_name = active_vpn.map(|v| v.name.as_str()).unwrap_or("");
    let fingerprint = format!(
        "online|{transport_kind}|vpn={is_vpn}:{vpn_name}|if={}|ips={}|gw={}|dns={}|ssid={ssid}",
        primary.name,
        canonical_sorted(&local_ips),
        canonical_sorted(&gateways),
        canonical_sorted(&dns_servers),
    );

    SystemNetworkSnapshot {
        observed_at_ms,
        connected: true,
        transport_kind: transport_kind.into(),
        transport_label: transport_label.into(),
        is_wifi,
        is_ethernet,
        is_vpn,
        interface_name: Some(primary.name.clone()),
        interface_description: Some(primary.description.clone()),
        local_ips,
        gateways,
        dns_servers,
        mtu: primary.mtu.filter(|&m| m > 0),
        link_speed_mbps,
        wifi: effective_wifi,
        fingerprint,
    }
}

#[cfg(windows)]
fn wide_ptr_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    unsafe {
        while *ptr.add(len) != 0 && len < 512 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }
}

#[cfg(windows)]
fn sockaddr_to_ip(
    addr: &windows_sys::Win32::Networking::WinSock::SOCKET_ADDRESS,
) -> Option<String> {
    use std::net::{Ipv4Addr, Ipv6Addr};
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6, SOCKADDR_IN, SOCKADDR_IN6};

    if addr.lpSockaddr.is_null() || addr.iSockaddrLength < 4 {
        return None;
    }
    unsafe {
        let family = (*addr.lpSockaddr).sa_family;
        if family == AF_INET
            && (addr.iSockaddrLength as usize) >= std::mem::size_of::<SOCKADDR_IN>()
        {
            let sa = &*(addr.lpSockaddr as *const SOCKADDR_IN);
            let bytes = sa.sin_addr.S_un.S_addr.to_ne_bytes();
            let ip = Ipv4Addr::from(bytes);
            if !ip.is_unspecified() {
                return Some(ip.to_string());
            }
        } else if family == AF_INET6
            && (addr.iSockaddrLength as usize) >= std::mem::size_of::<SOCKADDR_IN6>()
        {
            let sa = &*(addr.lpSockaddr as *const SOCKADDR_IN6);
            let ip = Ipv6Addr::from(sa.sin6_addr.u.Byte);
            if !ip.is_unspecified() {
                return Some(ip.to_string());
            }
        }
    }
    None
}

#[cfg(windows)]
fn query_windows_adapters() -> (Vec<AdapterSnapshot>, Option<u32>) {
    use std::ptr::null_mut;
    use windows_sys::Win32::{
        Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR},
        NetworkManagement::{
            IpHelper::{
                GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_INCLUDE_PREFIX, GetAdaptersAddresses,
                GetBestInterface, IP_ADAPTER_ADDRESSES_LH,
            },
            Ndis::IfOperStatusUp,
        },
        Networking::WinSock::AF_UNSPEC,
    };

    let flags = GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_INCLUDE_PREFIX;
    let mut buf_len: u32 = 32 * 1024;
    let mut buf = vec![0u8; buf_len as usize];

    for _ in 0..3 {
        let ret = unsafe {
            GetAdaptersAddresses(
                AF_UNSPEC as u32,
                flags,
                null_mut(),
                buf.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>(),
                &mut buf_len,
            )
        };
        if ret == NO_ERROR {
            break;
        }
        if ret == ERROR_BUFFER_OVERFLOW && buf_len > 0 && buf_len <= 16 * 1024 * 1024 {
            buf.resize(buf_len as usize, 0);
            continue;
        }
        return (Vec::new(), None);
    }

    let mut adapters = Vec::new();
    let mut cur = buf.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    unsafe {
        while !cur.is_null() {
            let entry = &*cur;
            let name = wide_ptr_to_string(entry.FriendlyName);
            let description = wide_ptr_to_string(entry.Description);

            let mut local_ips = Vec::new();
            let mut uni = entry.FirstUnicastAddress;
            while !uni.is_null() {
                if let Some(ip) = sockaddr_to_ip(&(*uni).Address)
                    && !local_ips.contains(&ip)
                {
                    local_ips.push(ip);
                }
                uni = (*uni).Next;
            }

            let mut gateways = Vec::new();
            let mut gw = entry.FirstGatewayAddress;
            while !gw.is_null() {
                if let Some(ip) = sockaddr_to_ip(&(*gw).Address)
                    && !gateways.contains(&ip)
                {
                    gateways.push(ip);
                }
                gw = (*gw).Next;
            }

            let mut dns_servers = Vec::new();
            let mut dns = entry.FirstDnsServerAddress;
            while !dns.is_null() {
                if let Some(ip) = sockaddr_to_ip(&(*dns).Address)
                    && !dns_servers.contains(&ip)
                {
                    dns_servers.push(ip);
                }
                dns = (*dns).Next;
            }

            let ipv4_index = entry.Anonymous1.Anonymous.IfIndex;
            adapters.push(AdapterSnapshot {
                name,
                description,
                if_type: entry.IfType,
                oper_up: entry.OperStatus == IfOperStatusUp,
                ipv4_index,
                mtu: (entry.Mtu > 0).then_some(entry.Mtu),
                receive_link_speed_bps: (entry.ReceiveLinkSpeed > 0
                    && entry.ReceiveLinkSpeed < u64::MAX)
                    .then_some(entry.ReceiveLinkSpeed),
                local_ips,
                gateways,
                dns_servers,
            });
            cur = entry.Next;
        }
    }

    let mut best_idx = 0u32;
    let best = [
        u32::from_ne_bytes([1, 1, 1, 1]),
        u32::from_ne_bytes([223, 5, 5, 5]),
    ]
    .into_iter()
    .find_map(|dest| {
        let ret = unsafe { GetBestInterface(dest, &mut best_idx) };
        (ret == NO_ERROR && best_idx != 0).then_some(best_idx)
    });

    (adapters, best)
}

#[cfg(windows)]
mod windows_watch {
    use super::SyncSender;
    use std::ffi::c_void;
    use windows_sys::Win32::{
        Foundation::{HANDLE, NO_ERROR},
        NetworkManagement::IpHelper::{
            CancelMibChangeNotify2, MIB_IPFORWARD_ROW2, MIB_IPINTERFACE_ROW, MIB_NOTIFICATION_TYPE,
            MIB_UNICASTIPADDRESS_ROW, NotifyIpInterfaceChange, NotifyRouteChange2,
            NotifyUnicastIpAddressChange,
        },
        Networking::WinSock::AF_UNSPEC,
    };

    pub struct NativeChangeGuard {
        handles: Vec<HANDLE>,
        ctx_ptr: *mut SyncSender<()>,
    }

    unsafe impl Send for NativeChangeGuard {}

    impl Drop for NativeChangeGuard {
        fn drop(&mut self) {
            for handle in self.handles.drain(..) {
                if !handle.is_null() {
                    unsafe {
                        CancelMibChangeNotify2(handle);
                    }
                }
            }
            if !self.ctx_ptr.is_null() {
                unsafe {
                    drop(Box::from_raw(self.ctx_ptr));
                }
                self.ctx_ptr = std::ptr::null_mut();
            }
        }
    }

    // 回调线程仅做非阻塞投递，严禁在 IP Helper 回调内调用查询 API 以免死锁。
    // Signal only via non-blocking try_send inside IP Helper callbacks to avoid reentrancy deadlocks.
    unsafe extern "system" fn on_interface_change(
        ctx: *const c_void,
        _row: *const MIB_IPINTERFACE_ROW,
        _kind: MIB_NOTIFICATION_TYPE,
    ) {
        if !ctx.is_null() {
            let tx = unsafe { &*(ctx as *const SyncSender<()>) };
            let _ = tx.try_send(());
        }
    }

    unsafe extern "system" fn on_unicast_change(
        ctx: *const c_void,
        _row: *const MIB_UNICASTIPADDRESS_ROW,
        _kind: MIB_NOTIFICATION_TYPE,
    ) {
        if !ctx.is_null() {
            let tx = unsafe { &*(ctx as *const SyncSender<()>) };
            let _ = tx.try_send(());
        }
    }

    unsafe extern "system" fn on_route_change(
        ctx: *const c_void,
        _row: *const MIB_IPFORWARD_ROW2,
        _kind: MIB_NOTIFICATION_TYPE,
    ) {
        if !ctx.is_null() {
            let tx = unsafe { &*(ctx as *const SyncSender<()>) };
            let _ = tx.try_send(());
        }
    }

    pub fn register(tx: SyncSender<()>) -> NativeChangeGuard {
        let ctx_ptr = Box::into_raw(Box::new(tx));
        let mut handles = Vec::new();
        let mut h_iface: HANDLE = std::ptr::null_mut();
        if unsafe {
            NotifyIpInterfaceChange(
                AF_UNSPEC,
                Some(on_interface_change),
                ctx_ptr as *const c_void,
                false,
                &mut h_iface,
            )
        } == NO_ERROR
            && !h_iface.is_null()
        {
            handles.push(h_iface);
        }

        let mut h_addr: HANDLE = std::ptr::null_mut();
        if unsafe {
            NotifyUnicastIpAddressChange(
                AF_UNSPEC,
                Some(on_unicast_change),
                ctx_ptr as *const c_void,
                false,
                &mut h_addr,
            )
        } == NO_ERROR
            && !h_addr.is_null()
        {
            handles.push(h_addr);
        }

        let mut h_route: HANDLE = std::ptr::null_mut();
        if unsafe {
            NotifyRouteChange2(
                AF_UNSPEC,
                Some(on_route_change),
                ctx_ptr as *const c_void,
                false,
                &mut h_route,
            )
        } == NO_ERROR
            && !h_route.is_null()
        {
            handles.push(h_route);
        }

        NativeChangeGuard { handles, ctx_ptr }
    }
}

pub struct NetworkChangeGuard {
    #[cfg(windows)]
    _inner: windows_watch::NativeChangeGuard,
    #[cfg(not(windows))]
    _tx: SyncSender<()>,
}

/// 注册系统级网卡、IP 地址与默认路由变更监听，变更时通过 `tx` 做非阻塞唤醒。
/// Register OS-level interface, unicast IP, and route change notifications with non-blocking wakeup.
pub fn register_change_notifier(tx: SyncSender<()>) -> NetworkChangeGuard {
    #[cfg(windows)]
    {
        NetworkChangeGuard {
            _inner: windows_watch::register(tx),
        }
    }
    #[cfg(not(windows))]
    {
        NetworkChangeGuard { _tx: tx }
    }
}

pub fn collect_system_network() -> SystemNetworkSnapshot {
    let now_ms = now_epoch_ms();
    #[cfg(windows)]
    {
        let (adapters, best_idx) = query_windows_adapters();
        let has_up_wifi = adapters.iter().any(|a| a.oper_up && is_wifi_adapter(a));
        let wifi = has_up_wifi.then(collect_local_wifi);
        summarize_adapters(&adapters, best_idx, wifi, now_ms)
    }
    #[cfg(not(windows))]
    {
        SystemNetworkSnapshot {
            observed_at_ms: now_ms,
            connected: true,
            transport_kind: "other".into(),
            transport_label: "本机网络".into(),
            is_wifi: false,
            is_ethernet: false,
            is_vpn: false,
            interface_name: None,
            interface_description: None,
            local_ips: Vec::new(),
            gateways: Vec::new(),
            dns_servers: Vec::new(),
            mtu: None,
            link_speed_mbps: None,
            wifi: None,
            fingerprint: "online|other".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(name: &str, description: &str, if_type: u32, oper_up: bool) -> AdapterSnapshot {
        AdapterSnapshot {
            name: name.into(),
            description: description.into(),
            if_type,
            oper_up,
            ipv4_index: 10,
            mtu: Some(1500),
            receive_link_speed_bps: Some(866_000_000),
            local_ips: vec!["192.168.1.25".into()],
            gateways: vec!["192.168.1.1".into()],
            dns_servers: vec!["192.168.1.1".into()],
        }
    }

    fn wifi_health(ssid: &str, rssi: i32) -> WifiHealth {
        WifiHealth {
            available: true,
            ssid: Some(ssid.into()),
            rssi_dbm: Some(rssi),
            signal_percent: Some(84),
            channel: Some(36),
            rx_mbps: Some(866.0),
            tx_mbps: Some(866.0),
            bottleneck: false,
            summary: format!("{ssid} · RSSI {rssi} dBm"),
        }
    }

    #[test]
    fn offline_when_only_virtual_and_tun_adapters_are_up() {
        let mut wsl = adapter(
            "vEthernet (WSL)",
            "Hyper-V Virtual Ethernet Adapter",
            IF_TYPE_ETHERNET_CSMACD,
            true,
        );
        wsl.gateways.clear();
        let mut tun = adapter(
            "Meta",
            "Wintun Userspace Tunnel",
            IF_TYPE_PROP_VIRTUAL,
            true,
        );
        tun.ipv4_index = 42;
        tun.local_ips = vec!["198.18.0.1".into()];
        let wifi_down = adapter("WLAN", "Intel Wi-Fi 6E", IF_TYPE_IEEE80211, false);

        let snap = summarize_adapters(&[wsl, tun, wifi_down], Some(42), None, 1_000);
        assert!(!snap.connected);
        assert_eq!(snap.transport_kind, "offline");
        assert_eq!(snap.fingerprint, "offline");
    }

    #[test]
    fn wifi_connect_and_ssid_switch_flip_fingerprint_while_rssi_jitter_does_not() {
        let mut wlan = adapter("WLAN", "Intel Wi-Fi 6E", IF_TYPE_IEEE80211, true);
        wlan.ipv4_index = 12;

        let s1 = summarize_adapters(
            &[wlan.clone()],
            Some(12),
            Some(wifi_health("Office-5G", -58)),
            1_000,
        );
        let s2 = summarize_adapters(
            &[wlan.clone()],
            Some(12),
            Some(wifi_health("Office-5G", -63)),
            2_000,
        );
        let s3 = summarize_adapters(&[wlan], Some(12), Some(wifi_health("Home-5G", -55)), 3_000);

        assert!(s1.connected && s1.is_wifi);
        assert_eq!(s1.transport_label, "Wi-Fi");
        assert_eq!(
            s1.fingerprint, s2.fingerprint,
            "RSSI jitter must keep fingerprint stable"
        );
        assert_ne!(
            s1.fingerprint, s3.fingerprint,
            "SSID switch must flip fingerprint"
        );
    }

    #[test]
    fn vpn_tunnel_with_wifi_uplink_reports_wifi_plus_vpn_and_merges_dns() {
        let mut wlan = adapter("WLAN", "Intel Wi-Fi 6E", IF_TYPE_IEEE80211, true);
        wlan.ipv4_index = 12;
        wlan.dns_servers = vec!["192.168.1.1".into()];
        let mut tun = adapter(
            "Meta",
            "Wintun Userspace Tunnel",
            IF_TYPE_PROP_VIRTUAL,
            true,
        );
        tun.ipv4_index = 42;
        tun.local_ips = vec!["198.18.0.1".into()];
        tun.dns_servers = vec!["198.18.0.2".into()];

        let snap = summarize_adapters(
            &[wlan, tun],
            Some(42),
            Some(wifi_health("Studio", -54)),
            5_000,
        );
        assert!(snap.connected);
        assert!(snap.is_wifi);
        assert!(snap.is_vpn);
        assert_eq!(snap.transport_label, "Wi-Fi");
        assert_eq!(snap.dns_servers, vec!["198.18.0.2", "192.168.1.1"]);
    }

    #[test]
    fn ethernet_and_wifi_dual_homed_prefers_best_route_interface() {
        let mut eth = adapter("以太网", "Realtek PCIe GbE", IF_TYPE_ETHERNET_CSMACD, true);
        eth.ipv4_index = 5;
        let mut wlan = adapter("WLAN", "Intel Wi-Fi 6E", IF_TYPE_IEEE80211, true);
        wlan.ipv4_index = 12;

        let snap_wifi = summarize_adapters(
            &[eth.clone(), wlan.clone()],
            Some(12),
            Some(wifi_health("Lab", -60)),
            6_000,
        );
        assert!(snap_wifi.is_wifi);
        assert_eq!(snap_wifi.interface_name.as_deref(), Some("WLAN"));

        let snap_eth = summarize_adapters(&[eth, wlan], Some(5), None, 7_000);
        assert!(snap_eth.is_ethernet);
        assert_eq!(snap_eth.transport_label, "以太网");
    }
}
