use std::sync::{Arc, Mutex};
use wiesler::probes::{
    remote_flow::{
        RemoteFlowConfig, RemoteFlowManager, RemoteFlowSnapshot, SshDiscoveryReport,
        discover_ssh_config,
    },
    ssh_env_key::{EnvKeyStatus, encrypt_file_to_env, inspect_env_key_status},
};

pub struct State(pub Arc<Mutex<RemoteFlowManager>>);

impl Default for State {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(RemoteFlowManager::new())))
    }
}

#[tauri::command]
pub async fn remote_discover_ssh_hosts() -> Result<SshDiscoveryReport, String> {
    tauri::async_runtime::spawn_blocking(discover_ssh_config)
        .await
        .map_err(|_| "扫描本机 SSH 配置失败".to_string())
}

#[tauri::command]
pub async fn remote_encrypt_key_to_env(
    key_path: String,
    env_var: String,
    persist_user_env: bool,
) -> Result<EnvKeyStatus, String> {
    tauri::async_runtime::spawn_blocking(move || {
        encrypt_file_to_env(&key_path, &env_var, persist_user_env)
    })
    .await
    .map_err(|_| "加密私钥写入环境变量任务失败".to_string())?
}

#[tauri::command]
pub async fn remote_check_env_key(env_var: String) -> Result<EnvKeyStatus, String> {
    tauri::async_runtime::spawn_blocking(move || inspect_env_key_status(&env_var))
        .await
        .map_err(|_| "检查私钥环境变量失败".to_string())
}

#[tauri::command]
pub async fn remote_flow_start(
    state: tauri::State<'_, State>,
    config: RemoteFlowConfig,
) -> Result<RemoteFlowSnapshot, String> {
    let shared = Arc::clone(&state.0);
    tauri::async_runtime::spawn_blocking(move || {
        let mut manager = shared
            .lock()
            .map_err(|_| "远端流量监测状态锁不可用".to_string())?;
        manager.start(config)
    })
    .await
    .map_err(|_| "启动远端流量监测任务失败".to_string())?
}

#[tauri::command]
pub fn remote_flow_snapshot(state: tauri::State<'_, State>) -> Result<RemoteFlowSnapshot, String> {
    let manager = state
        .0
        .lock()
        .map_err(|_| "远端流量监测状态锁不可用".to_string())?;
    Ok(manager.snapshot())
}

#[tauri::command]
pub async fn remote_flow_stop(
    state: tauri::State<'_, State>,
) -> Result<RemoteFlowSnapshot, String> {
    let shared = Arc::clone(&state.0);
    tauri::async_runtime::spawn_blocking(move || {
        let mut manager = shared
            .lock()
            .map_err(|_| "远端流量监测状态锁不可用".to_string())?;
        Ok(manager.stop())
    })
    .await
    .map_err(|_| "停止远端流量监测任务失败".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        time::{Duration, Instant},
    };
    use wiesler::probes::remote_flow::{HostKeyPolicy, RemoteTransport};

    #[test]
    fn prometheus_poller_reads_real_http_metrics_and_computes_rates() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for tick in 0..2u64 {
                let (mut stream, _) = listener.accept().unwrap();
                let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                let mut req = [0u8; 512];
                let _ = stream.read(&mut req);
                let rx = 10_000 + tick * 4_000;
                let tx = 5_000 + tick * 2_000;
                let body = format!(
                    "node_uname_info{{nodename=\"mock-box\",release=\"6.8.0\",sysname=\"Linux\"}} 1\n\
                     node_network_receive_bytes_total{{device=\"eth0\"}} {rx}\n\
                     node_network_transmit_bytes_total{{device=\"eth0\"}} {tx}\n\
                     node_netstat_Tcp_CurrEstab 7\n"
                );
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });

        let mut manager = RemoteFlowManager::new();
        let cfg = RemoteFlowConfig {
            transport: RemoteTransport::PrometheusHttp,
            host: String::new(),
            port: 22,
            user: String::new(),
            identity_file: String::new(),
            identity_env_var: String::new(),
            jump_host: String::new(),
            host_key_alias: String::new(),
            host_key_policy: HostKeyPolicy::AcceptNew,
            metrics_url: format!("http://{addr}/metrics"),
            interval_secs: 1,
        };
        manager.start(cfg).unwrap();

        let deadline = Instant::now() + Duration::from_secs(6);
        let mut latest = manager.snapshot();
        while Instant::now() < deadline && latest.sample_count < 2 {
            std::thread::sleep(Duration::from_millis(120));
            latest = manager.snapshot();
        }
        let stopped = manager.stop();
        let _ = server.join();

        assert!(
            latest.sample_count >= 2,
            "expected >= 2 samples, got {latest:?}"
        );
        assert_eq!(latest.hostname.as_deref(), Some("mock-box"));
        assert!(latest.total_rx_bps.is_some_and(|v| v > 0.0));
        assert!(latest.total_tx_bps.is_some_and(|v| v > 0.0));
        assert!(!stopped.running);
        assert_eq!(stopped.status, "stopped");
    }
}
