const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const StudioModel = require('../ui/studio-model.js');
const SiteDictionary = require('../ui/site-dictionary.js');

const flush = () => new Promise(r => setImmediate(r));

function setupRemoteUi(invoke) {
  class Element {
    constructor(id = '') {
      this.id = id;
      this.value = '';
      this.textContent = '';
      this.hidden = false;
      this.disabled = false;
      this.children = [];
      this.dataset = {};
      this.attrs = {};
      this.focused = false;
      this.classes = new Set();
      this.classList = {
        toggle: (cls, force) => {
          if (force === undefined) {
            if (this.classes.has(cls)) this.classes.delete(cls);
            else this.classes.add(cls);
          } else if (force) {
            this.classes.add(cls);
          } else {
            this.classes.delete(cls);
          }
        },
        contains: cls => this.classes.has(cls)
      };
    }
    append(...nodes) {
      for (const node of nodes) {
        if (typeof node === 'string') {
          const span = new Element();
          span.textContent = node;
          this.children.push(span);
        } else {
          node.parent = this;
          this.children.push(node);
        }
      }
    }
    replaceChildren(...nodes) {
      for (const node of this.children) node.parent = null;
      this.children = [];
      this.append(...nodes);
    }
    setAttribute(k, v) { this.attrs[k] = String(v); }
    getAttribute(k) { return this.attrs[k] ?? null; }
    removeAttribute(k) { delete this.attrs[k]; }
    focus() { this.focused = true; }
  }

  const elements = new Map();
  const get = id => {
    if (!elements.has(id)) elements.set(id, new Element(id));
    return elements.get(id);
  };

  // Pre-seed default form values & data-error bindings matching studio.html
  get('remote-host').dataset.error = 'remote-host-error';
  get('remote-host').setAttribute('aria-describedby', 'remote-host-hint');
  get('remote-port').value = '22';
  get('remote-port').dataset.error = 'remote-port-error';
  get('remote-port').setAttribute('aria-describedby', 'remote-port-hint');
  get('remote-interval').value = '2';
  get('remote-hostkey').value = 'accept_new';
  get('remote-metrics-url').dataset.error = 'remote-metrics-error';
  get('remote-metrics-url').setAttribute('aria-describedby', 'remote-metrics-hint');
  get('remote-prom-interval').value = '2';
  get('remote-flow-sort').value = 'rate';

  const timers = new Map();
  let timerId = 0;
  const storage = new Map();
  const localStorage = {
    getItem: k => (storage.has(k) ? storage.get(k) : null),
    setItem: (k, v) => { storage.set(k, String(v)); },
    removeItem: k => { storage.delete(k); }
  };
  const listeners = {};
  const window = {
    SiteDictionary,
    StudioModel,
    localStorage,
    __TAURI__: invoke ? { core: { invoke } } : null
  };
  const context = vm.createContext({
    window,
    document: {
      hidden: false,
      getElementById: get,
      createElement: () => new Element(),
      createElementNS: () => new Element(),
      addEventListener: (event, fn) => { (listeners[event] ||= []).push(fn); }
    },
    setTimeout: (fn, delay) => { timers.set(++timerId, { fn, delay }); return timerId; },
    clearTimeout: id => timers.delete(id)
  });

  vm.runInContext(fs.readFileSync('desktop/ui/remote-flow.js', 'utf8'), context);
  const content = el => [el.textContent, ...el.children.map(content)].join(' ');
  const runTimers = async () => {
    const entries = [...timers.entries()];
    timers.clear();
    for (const [, item] of entries) await item.fn();
  };
  return {
    window,
    get,
    content,
    timers,
    storage,
    runTimers,
    hide: hidden => {
      context.document.hidden = hidden;
      for (const fn of listeners.visibilitychange || []) fn();
    }
  };
}

test('ssh config discovery populates presets, key picker, known_hosts, active peers, smart paste and saved chips', async () => {
  const calls = [];
  const ui = setupRemoteUi(async (cmd, args) => {
    calls.push({ cmd, args });
    if (cmd === 'remote_discover_ssh_hosts') {
      return {
        ssh_available: true,
        ssh_path: 'C:\\Windows\\System32\\OpenSSH\\ssh.exe',
        config_path: 'C:\\Users\\demo\\.ssh\\config',
        hosts: [
          { alias: 'prod-hk', host_name: '203.0.113.10', user: 'ops', port: 2222, identity_file: '~/.ssh/id_ed25519', proxy_jump: 'bastion', host_key_alias: 'legacy-hk' }
        ],
        keys: [
          { name: 'Lightsail.pem', path: 'C:\\Users\\demo\\.ssh\\Lightsail.pem' }
        ],
        known_hosts: ['3.25.239.76'],
        active_peers: [{ host: '198.51.100.7', port: 22, process: 'ssh.exe' }],
        proxy_nodes: [
          {
            name: 'VPS-Reality-443',
            proxy_type: 'vless',
            host: '3.107.70.164',
            active: true,
            suggested_key: 'C:\\Users\\demo\\.ssh\\Lightsail.pem',
            suggested_host_key_alias: '3.25.239.76'
          }
        ],
        aws_regions: ['ap-southeast-2'],
        env_key: {
          env_var: 'WIESLER_SSH_KEY_ENC',
          present: false,
          encrypted_valid: false,
          plaintext_rejected: false,
          persisted_user_env: false,
          detail: '未检测到环境变量 WIESLER_SSH_KEY_ENC'
        }
      };
    }
    if (cmd === 'remote_encrypt_key_to_env') {
      return {
        env_var: args.envVar,
        present: true,
        encrypted_valid: true,
        plaintext_rejected: false,
        persisted_user_env: args.persistUserEnv,
        detail: `已就绪：${args.envVar} 校验通过（32 字节随机盐 + Windows DPAPI）`
      };
    }
    throw new Error(`unexpected ${cmd}`);
  });

  ui.get('remote-key-env').value = 'WIESLER_SSH_KEY_ENC';
  ui.get('remote-persist-env').checked = true;
  ui.window.RemoteFlowUI.onViewActivated();
  await flush();
  assert.equal(calls.length, 1);
  assert.equal(calls[0].cmd, 'remote_discover_ssh_hosts');
  assert.equal(ui.get('remote-ssh-preset').disabled, false);
  assert.match(ui.get('remote-ssh-env').textContent, /代理节点 1（1 活跃）/);
  assert.match(ui.get('remote-ssh-env').textContent, /私钥 1/);
  assert.equal(ui.get('remote-key-picker').children.length, 2);
  assert.ok(ui.get('remote-known-hosts-list').children.length >= 3);
  // Chips: proxy node (VPS-Reality-443) + ssh config (prod-hk) + active peer + known_hosts (3.25.239.76)
  assert.equal(ui.get('remote-server-chips').children.length, 4);
  assert.match(ui.content(ui.get('remote-server-chips').children[0]), /VPS-Reality-443.*当前转发节点/);

  // Clicking discovered active proxy node fills host, suggested key picker & HostKeyAlias
  ui.get('remote-server-chips').children[0].onclick();
  assert.equal(ui.get('remote-host').value, '3.107.70.164');
  assert.equal(ui.get('remote-hostkey-alias').value, '3.25.239.76');
  assert.equal(ui.get('remote-key-picker').value, 'C:\\Users\\demo\\.ssh\\Lightsail.pem');

  // Encrypt selected local key into salted DPAPI environment variable
  await ui.get('remote-encrypt-to-env').onclick();
  assert.equal(calls[1].cmd, 'remote_encrypt_key_to_env');
  assert.equal(calls[1].args.envVar, 'WIESLER_SSH_KEY_ENC');
  assert.equal(calls[1].args.persistUserEnv, true);
  assert.equal(ui.get('remote-identity').value, '');
  assert.equal(ui.get('remote-env-key-status').getAttribute('data-tone'), 'ok');

  ui.get('remote-ssh-preset').value = 'prod-hk';
  ui.get('remote-ssh-preset').onchange();
  assert.equal(ui.get('remote-host').value, 'prod-hk');
  assert.equal(ui.get('remote-port').value, '2222');
  assert.equal(ui.get('remote-user').value, 'ops');
  assert.equal(ui.get('remote-identity').value, '~/.ssh/id_ed25519');
  assert.equal(ui.get('remote-jump').value, 'bastion');
  assert.equal(ui.get('remote-hostkey-alias').value, 'legacy-hk');

  // Smart paste full ssh CLI command into host input
  ui.get('remote-host').value = 'ssh -i "C:\\Users\\demo\\.ssh\\Lightsail.pem" -o HostKeyAlias=3.25.239.76 -p 22 admin@3.107.70.164';
  ui.get('remote-host').oninput();
  assert.equal(ui.get('remote-host').value, '3.107.70.164');
  assert.equal(ui.get('remote-user').value, 'admin');
  assert.equal(ui.get('remote-identity').value, 'C:\\Users\\demo\\.ssh\\Lightsail.pem');
  assert.equal(ui.get('remote-key-picker').value, 'C:\\Users\\demo\\.ssh\\Lightsail.pem');
  assert.equal(ui.get('remote-hostkey-alias').value, '3.25.239.76');
  assert.equal(ui.get('remote-hostkey').value, 'strict');

  // Save as quick chip
  ui.get('remote-save-profile').onclick();
  assert.match(ui.content(ui.get('remote-server-chips')), /admin@3\.107\.70\.164/);
});

test('validation rejects option-like SSH hosts and credential URLs before invoking backend', async () => {
  const calls = [];
  const ui = setupRemoteUi(async (cmd, args) => {
    calls.push({ cmd, args });
    return {};
  });

  // Before interaction, aria-invalid must remain false
  assert.equal(ui.get('remote-host').getAttribute('aria-invalid'), 'false');

  ui.get('remote-host').value = '-oProxyCommand=calc';
  await ui.get('remote-form').onsubmit({ preventDefault() {} });
  assert.equal(calls.length, 0);
  assert.equal(ui.get('remote-host').getAttribute('aria-invalid'), 'true');
  assert.match(ui.get('remote-host').getAttribute('aria-describedby'), /remote-host-error/);
  assert.equal(ui.get('remote-host-error').hidden, false);

  // Switch to Prometheus mode and reject embedded credentials
  ui.get('remote-mode-prom').onclick();
  ui.get('remote-metrics-url').value = 'http://admin:secret@127.0.0.1:9100/metrics';
  await ui.get('remote-form').onsubmit({ preventDefault() {} });
  assert.equal(calls.length, 0);
  assert.equal(ui.get('remote-metrics-url').getAttribute('aria-invalid'), 'true');
  assert.equal(ui.get('remote-metrics-error').hidden, false);
});

test('SSH monitoring renders rates, topology, interfaces, flow filters, and clean stop', async () => {
  const calls = [];
  const liveSnap = {
    running: true,
    status: 'live',
    transport: 'ssh_stream',
    target_label: 'ops@prod-hk:22',
    flow_visibility: 'full_ss',
    hostname: 'prod-hk-01',
    kernel: 'Linux 6.8.0',
    observed_at_ms: 1700000002000,
    sample_count: 2,
    interval_secs: 2,
    total_rx_bps: 204800,
    total_tx_bps: 102400,
    total_rx_bytes: 5242880,
    total_tx_bytes: 2097152,
    interfaces: [
      { name: 'eth0', kind: 'ethernet', is_loopback: false, rx_bytes: 5242880, tx_bytes: 2097152, rx_packets: 4000, tx_packets: 3000, rx_errors: 0, tx_errors: 0, rx_drops: 1, tx_drops: 0, rx_bps: 204800, tx_bps: 102400, rx_pps: 180, tx_pps: 120, drop_delta: 0, error_delta: 0 }
    ],
    flows: [
      { id: 'TCP:10.0.0.5:443:1.1.1.1:52010', protocol: 'TCP', state: 'ESTAB', local_addr: '10.0.0.5', local_port: 443, remote_addr: '1.1.1.1', remote_port: 52010, process: 'nginx', pid: 1024, rx_bytes: 400000, tx_bytes: 150000, rx_bps: 150000, tx_bps: 50000, rtt_ms: 14.2, retrans_total: 2, retrans_delta: 0, cwnd: 10 },
      { id: 'UDP:10.0.0.5:51820:198.51.100.9:51820', protocol: 'UDP', state: 'ESTAB', local_addr: '10.0.0.5', local_port: 51820, remote_addr: '198.51.100.9', remote_port: 51820, process: 'wireguard', pid: 9, rx_bytes: null, tx_bytes: null, rx_bps: null, tx_bps: null, rtt_ms: null, retrans_total: null, retrans_delta: null, cwnd: null }
    ],
    tcp_summary: { established: 12, retrans_segs_total: 5, out_segs_total: 1000, in_segs_total: 900, in_errs_total: 0, retrans_ratio_pct: 0.25, median_rtt_ms: 14.2 },
    relay_quality: {
      score: 79,
      grade: 'A',
      tone: 'ok',
      bottleneck: 'HEALTHY',
      headline: 'SSH 转发链路各段平稳',
      detail: '入站 280.0ms（1 条）· 出站 1.8ms（1 条）',
      suggestion: '保持当前线路',
      inbound: { active_flows: 1, rx_bps: 150000, tx_bps: 50000, median_rtt_ms: 280.0, p90_rtt_ms: 295.0, rtt_jitter_ms: 4.2, retrans_delta: 0, send_q_bytes: 0, recv_q_bytes: 0, score: 69, status: '轻度拥塞' },
      outbound: { active_flows: 1, rx_bps: 50000, tx_bps: 150000, median_rtt_ms: 1.8, p90_rtt_ms: 2.1, rtt_jitter_ms: 0.3, retrans_delta: 0, send_q_bytes: 0, recv_q_bytes: 0, score: 99, status: '通畅' },
      ssh_rtt_ms: 285.0,
      frame_jitter_ms: 18.0,
      relay_symmetry_ratio: 1.0,
      nic_drop_delta: 0,
      nic_error_delta: 0,
      tcp_retrans_ratio_pct: 0.25,
      stack_score: 98,
      transport_score: 96
    },
    history: [
      { observed_at_ms: 1700000000000, rx_bps: null, tx_bps: null },
      { observed_at_ms: 1700000002000, rx_bps: 204800, tx_bps: 102400 }
    ],
    warning: null,
    error: null
  };

  const ui = setupRemoteUi(async (cmd, args) => {
    calls.push({ cmd, args });
    if (cmd === 'remote_flow_start') {
      return { ...liveSnap, status: 'connecting', sample_count: 0, total_rx_bps: null, total_tx_bps: null, interfaces: [], flows: [], history: [] };
    }
    if (cmd === 'remote_flow_snapshot') return liveSnap;
    if (cmd === 'remote_flow_stop') return { ...liveSnap, running: false, status: 'stopped' };
    throw new Error(`unexpected ${cmd}`);
  });

  let changeEvents = 0;
  ui.window.RemoteFlowUI.onChange(() => { changeEvents++; });
  ui.get('remote-host').value = 'prod-hk';
  ui.get('remote-user').value = 'ops';
  await ui.get('remote-form').onsubmit({ preventDefault() {} });
  assert.equal(calls[0].cmd, 'remote_flow_start');
  assert.equal(calls[0].args.config.transport, 'ssh_stream');
  assert.equal(calls[0].args.config.host, 'prod-hk');

  await ui.runTimers();
  assert.equal(calls[1].cmd, 'remote_flow_snapshot');
  assert.ok(changeEvents >= 2);
  assert.equal(ui.get('remote-relay-score-pill').textContent, '79 分 · A');
  assert.equal(ui.get('remote-seg-in-score').textContent, '69');
  assert.equal(ui.get('remote-seg-out-score').textContent, '99');
  assert.match(ui.get('remote-seg-trans-detail').textContent, /1\.00×/);
  assert.equal(ui.get('remote-status-pill').textContent, '实时 · prod-hk-01');
  assert.equal(ui.get('remote-rx-rate').textContent, '200.0 KB/s');
  assert.equal(ui.get('remote-tx-rate').textContent, '100.0 KB/s');
  assert.equal(ui.get('remote-tcp-estab').textContent, '12');
  assert.match(ui.get('remote-tcp-quality').textContent, /14\.2 ms.*0\.25%/);
  assert.equal(ui.get('remote-if-rows').children.length, 1);
  assert.equal(ui.get('remote-flow-rows').children.length, 2);
  assert.equal(ui.get('remote-flow-map-empty').hidden, true);
  assert.ok(ui.get('remote-flow-map').children.length > 0);

  // Protocol filter narrows rows cleanly
  ui.get('remote-flow-proto').value = 'UDP';
  ui.get('remote-flow-proto').onchange();
  assert.equal(ui.get('remote-flow-rows').children.length, 1);
  assert.match(ui.content(ui.get('remote-flow-rows')), /wireguard/);

  // Hide pauses UI polling, visible resumes
  ui.hide(true);
  assert.equal(ui.timers.size, 0);
  ui.hide(false);
  await flush();
  assert.equal(calls.filter(c => c.cmd === 'remote_flow_snapshot').length, 2);

  // Stop retains evidence and re-enables start
  await ui.get('remote-stop').onclick();
  assert.equal(calls.at(-1).cmd, 'remote_flow_stop');
  assert.equal(ui.get('remote-start').disabled, false);
  assert.equal(ui.get('remote-stop').disabled, true);
  assert.equal(ui.get('remote-status-pill').textContent, '已停止');
});

test('Prometheus interface-only mode hides per-connection table and renders interface bars', async () => {
  const ui = setupRemoteUi(async cmd => {
    if (cmd === 'remote_flow_start') {
      return {
        running: true,
        status: 'live',
        transport: 'prometheus_http',
        target_label: 'http://127.0.0.1:9100/metrics',
        flow_visibility: 'interface_only',
        hostname: 'node-01',
        kernel: 'Linux 6.6',
        observed_at_ms: 1700000005000,
        sample_count: 2,
        interval_secs: 2,
        total_rx_bps: 51200,
        total_tx_bps: 25600,
        total_rx_bytes: 100000,
        total_tx_bytes: 50000,
        interfaces: [
          { name: 'eth0', kind: 'ethernet', is_loopback: false, rx_bytes: 100000, tx_bytes: 50000, rx_packets: 100, tx_packets: 80, rx_errors: 0, tx_errors: 0, rx_drops: 0, tx_drops: 0, rx_bps: 51200, tx_bps: 25600, rx_pps: 50, tx_pps: 40, drop_delta: 0, error_delta: 0 }
        ],
        flows: [],
        tcp_summary: { established: 4, retrans_segs_total: 1, out_segs_total: 200, in_segs_total: 180, in_errs_total: 0, retrans_ratio_pct: 0.0, median_rtt_ms: null },
        history: [{ observed_at_ms: 1700000005000, rx_bps: 51200, tx_bps: 25600 }],
        warning: 'Prometheus node_exporter 仅提供网卡与协议栈级指标，不提供逐连接明细',
        error: null
      };
    }
    return {};
  });

  ui.get('remote-mode-prom').onclick();
  ui.get('remote-metrics-url').value = 'http://127.0.0.1:9100/metrics';
  await ui.get('remote-form').onsubmit({ preventDefault() {} });
  assert.equal(ui.get('remote-flows-panel').hidden, true);
  assert.equal(ui.get('remote-flow-map-empty').hidden, true);
  assert.ok(ui.get('remote-flow-map').children.length > 0);
  assert.match(ui.content(ui.get('remote-feedback')), /不提供逐连接明细/);
});

test('browser preview without Tauri backend fails safely without throwing', async () => {
  const ui = setupRemoteUi(null);
  ui.window.RemoteFlowUI.onViewActivated();
  assert.equal(ui.get('remote-start').disabled, true);
  assert.match(ui.get('remote-ssh-env').textContent, /桌面程序/);
});
