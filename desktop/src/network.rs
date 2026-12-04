use serde::Serialize;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    time::Duration,
};
use tauri::{AppHandle, Emitter};
use wiesler::probes::network::{
    SystemNetworkSnapshot, collect_system_network, register_change_notifier,
};

#[derive(Debug, Clone, Serialize)]
pub struct NetworkChangeEvent {
    pub snapshot: SystemNetworkSnapshot,
    pub network_switched: bool,
}

#[derive(Default)]
pub struct State {
    latest: Arc<Mutex<Option<SystemNetworkSnapshot>>>,
    stop: Arc<AtomicBool>,
}

impl State {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

#[tauri::command]
pub async fn system_network(
    state: tauri::State<'_, State>,
) -> Result<SystemNetworkSnapshot, String> {
    let latest = Arc::clone(&state.latest);
    tauri::async_runtime::spawn_blocking(move || {
        let snap = collect_system_network();
        if let Ok(mut guard) = latest.lock() {
            *guard = Some(snap.clone());
        }
        snap
    })
    .await
    .map_err(|_| "读取本机网络状态失败".to_string())
}

pub fn start_watcher(app: AppHandle, state: &State) {
    let latest = Arc::clone(&state.latest);
    let stop = Arc::clone(&state.stop);
    let _ = std::thread::Builder::new()
        .name("wiesler-network-watch".into())
        .spawn(move || {
            let (tx, rx) = mpsc::sync_channel::<()>(8);
            let _guard = register_change_notifier(tx);

            let initial = collect_system_network();
            let mut last_fingerprint = initial.fingerprint.clone();
            let mut last_wifi = initial.wifi.clone();
            if let Ok(mut guard) = latest.lock() {
                *guard = Some(initial.clone());
            }
            let _ = app.emit(
                "network-changed",
                NetworkChangeEvent {
                    snapshot: initial,
                    network_switched: false,
                },
            );

            // 使用 350ms 去抖合并 DHCP/Wi-Fi 关联期突发事件，并保留 8s 兜底巡检捕捉纯 SSID 漫游。
            // Debounce 350ms to coalesce DHCP/association bursts with an 8s fallback poll for silent roaming.
            const DEBOUNCE: Duration = Duration::from_millis(350);
            const FALLBACK_POLL: Duration = Duration::from_secs(8);

            while !stop.load(Ordering::SeqCst) {
                match rx.recv_timeout(FALLBACK_POLL) {
                    Ok(()) => {
                        while rx.recv_timeout(DEBOUNCE).is_ok() {
                            if stop.load(Ordering::SeqCst) {
                                return;
                            }
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                let next = collect_system_network();
                let switched = next.fingerprint != last_fingerprint;
                let wifi_changed = next.wifi != last_wifi;
                if switched || wifi_changed {
                    last_fingerprint = next.fingerprint.clone();
                    last_wifi = next.wifi.clone();
                    if let Ok(mut guard) = latest.lock() {
                        *guard = Some(next.clone());
                    }
                    let _ = app.emit(
                        "network-changed",
                        NetworkChangeEvent {
                            snapshot: next,
                            network_switched: switched,
                        },
                    );
                }
            }
        });
}
