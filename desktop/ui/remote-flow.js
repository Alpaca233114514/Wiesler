(() => {
  'use strict';
  const $ = id => document.getElementById(id);
  const invoke = window.__TAURI__?.core?.invoke;
  const svgNS = 'http://www.w3.org/2000/svg';
  const STORAGE_KEY = 'wiesler.remoteFlow.prefs';
  const M = window.StudioModel;

  const text = (tag, content, cls) => {
    const el = document.createElement(tag);
    el.textContent = content;
    if (cls) el.className = cls;
    return el;
  };
  const svg = (tag, attrs = {}) => {
    const el = document.createElementNS(svgNS, tag);
    for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
    return el;
  };
  const bytes = n => {
    if (n == null || !Number.isFinite(n)) return '—';
    if (M?.bytes) return M.bytes(n);
    const i = Math.min(3, Math.floor(Math.log(Math.max(1, n)) / Math.log(1024)));
    return `${(n / 1024 ** i).toFixed(i ? 1 : 0)} ${['B', 'KB', 'MB', 'GB'][i]}`;
  };
  const formatRate = v => (v == null || !Number.isFinite(v) ? '等待差分' : `${bytes(v)}/s`);
  const formatPps = (rx, tx) => {
    if (rx == null && tx == null) return '—';
    const r = Number.isFinite(rx) ? Math.round(rx) : 0;
    const t = Number.isFinite(tx) ? Math.round(tx) : 0;
    return `↓${r} / ↑${t} pps`;
  };
  const formatTime = ms => (ms ? new Date(ms).toLocaleTimeString('zh-CN', { hour12: false }) : '—');
  const formatEndpoint = (addr, port) => {
    const host = String(addr || '').includes(':') ? `[${addr}]` : String(addr || '?');
    return `${host}:${port ?? '?'}`;
  };

  let mode = 'ssh_stream';
  let discoveredHosts = [];
  let discoveredKeys = [];
  let discoveredKnownHosts = [];
  let discoveredActivePeers = [];
  let discoveredProxyNodes = [];
  let discoveredAwsRegions = [];
  let discoveredOnce = false;
  let discoverBusy = false;
  let pollTimer = null;
  let pollBusy = false;
  let generation = 0;
  let latestSnapshot = null;
  let lastEnvKeyStatus = null;
  let isActiveView = false;
  const PROFILES_KEY = 'wiesler.remoteFlow.profiles';
  const changeListeners = new Set();
  function notifyChange() {
    for (const fn of changeListeners) {
      try { fn(latestSnapshot); } catch (_) {}
    }
  }

  const INTERFACE_KIND_LABELS = {
    ethernet: '物理网卡',
    wifi: '无线网卡',
    tunnel: '隧道接口',
    container: '容器网桥',
    loopback: '本机回环'
  };

  const VISIBILITY_LABELS = {
    full_ss: 'SSH 持久流 · 网卡 + 逐连接字节/RTT',
    connections_no_bytes: 'SSH 持久流 · 网卡 + 连接端点',
    proc_tcp_fallback: 'SSH 持久流 · /proc/net/tcp 降级模式',
    interface_only: 'Prometheus · 网卡与协议栈指标',
    idle: '等待连接'
  };

  const STATUS_META = {
    idle: { label: '未连接', tone: 'neutral' },
    connecting: { label: '正在建立连接…', tone: 'warn' },
    live: { label: '实时监控中', tone: 'ok' },
    retrying: { label: '采样异常 · 重试中', tone: 'warn' },
    error: { label: '连接异常', tone: 'danger' },
    stopped: { label: '已停止', tone: 'neutral' }
  };

  function readPrefs() {
    try {
      const raw = window.localStorage?.getItem(STORAGE_KEY);
      const parsed = raw ? JSON.parse(raw) : null;
      return parsed && typeof parsed === 'object' ? parsed : {};
    } catch (_) {
      return {};
    }
  }

  function savePrefs() {
    // 仅保存非敏感连接参数（绝不写入任何密码或密钥正文）。
    // Persist non-sensitive target metadata only; never store secrets or key material.
    try {
      const payload = {
        mode,
        host: $('remote-host')?.value?.trim() || '',
        port: Number($('remote-port')?.value) || 22,
        user: $('remote-user')?.value?.trim() || '',
        identity_file: $('remote-identity')?.value?.trim() || '',
        identity_env_var: $('remote-key-env')?.value?.trim() || '',
        jump_host: $('remote-jump')?.value?.trim() || '',
        host_key_alias: $('remote-hostkey-alias')?.value?.trim() || '',
        host_key_policy: $('remote-hostkey')?.value || 'accept_new',
        interval_secs: Number($('remote-interval')?.value) || 2,
        metrics_url: $('remote-metrics-url')?.value?.trim() || '',
        prom_interval_secs: Number($('remote-prom-interval')?.value) || 2
      };
      window.localStorage?.setItem(STORAGE_KEY, JSON.stringify(payload));
    } catch (_) {}
  }

  function restorePrefs() {
    const prefs = readPrefs();
    if (prefs.mode === 'prometheus_http' || prefs.mode === 'ssh_stream') mode = prefs.mode;
    if (prefs.host && $('remote-host')) $('remote-host').value = prefs.host;
    if (prefs.port && $('remote-port')) $('remote-port').value = String(prefs.port);
    if (prefs.user && $('remote-user')) $('remote-user').value = prefs.user;
    if (prefs.identity_file && $('remote-identity')) $('remote-identity').value = prefs.identity_file;
    if (typeof prefs.identity_env_var === 'string' && $('remote-key-env')) $('remote-key-env').value = prefs.identity_env_var;
    if (prefs.jump_host && $('remote-jump')) $('remote-jump').value = prefs.jump_host;
    if (prefs.host_key_alias && $('remote-hostkey-alias')) $('remote-hostkey-alias').value = prefs.host_key_alias;
    if (prefs.host_key_policy && $('remote-hostkey')) $('remote-hostkey').value = prefs.host_key_policy;
    if (prefs.interval_secs && $('remote-interval')) $('remote-interval').value = String(prefs.interval_secs);
    if (prefs.metrics_url && $('remote-metrics-url')) $('remote-metrics-url').value = prefs.metrics_url;
    if (prefs.prom_interval_secs && $('remote-prom-interval')) $('remote-prom-interval').value = String(prefs.prom_interval_secs);
  }

  // 遵循 modern-web-guidance (validate-input-after-interaction)：仅在失焦或提交后同步 aria-invalid 与错误说明。
  // Sync aria-invalid and aria-describedby error references only after user interaction or submit.
  const announcer = $('remote-a11y-announcer');
  let announceTimer = null;
  const fieldState = new WeakMap();

  function linkError(input, shown) {
    if (!input) return;
    const errorId = input.dataset?.error;
    if (!errorId) return;
    const raw = input.getAttribute?.('aria-describedby') || '';
    const ids = raw.split(/\s+/).filter(id => id && id !== errorId);
    if (shown) ids.push(errorId);
    if (ids.length) input.setAttribute?.('aria-describedby', ids.join(' '));
    else input.removeAttribute?.('aria-describedby');
  }

  function validateField(input, { announce = false, force = false } = {}) {
    if (!input) return true;
    const st = fieldState.get(input) || { interacted: false, blurred: false };
    if (force) {
      st.interacted = true;
      st.blurred = true;
      fieldState.set(input, st);
    }
    const checkHost = () => {
      const v = String(input.value || '').trim();
      return Boolean(v) && !v.startsWith('-') && /^[A-Za-z0-9._:\-\[\]]{1,255}$/.test(v);
    };
    const checkPort = () => {
      const n = Number(input.value);
      return Number.isInteger(n) && n >= 1 && n <= 65535;
    };
    const checkUrl = () => {
      const v = String(input.value || '').trim();
      if (!/^https?:\/\/[^\s]+$/.test(v)) return false;
      const authority = v.replace(/^https?:\/\//, '').split('/')[0] || '';
      return Boolean(authority) && !authority.includes('@');
    };

    let valid = true;
    if (input.id === 'remote-host') valid = mode !== 'ssh_stream' || checkHost();
    else if (input.id === 'remote-port') valid = mode !== 'ssh_stream' || checkPort();
    else if (input.id === 'remote-metrics-url') valid = mode !== 'prometheus_http' || checkUrl();

    const shouldShow = (force || (st.interacted && st.blurred)) && !valid;
    input.classList?.toggle?.('user-invalid-fallback', shouldShow);
    input.classList?.toggle?.('user-valid-fallback', (st.interacted && st.blurred) && valid);
    input.setAttribute?.('aria-invalid', shouldShow ? 'true' : 'false');
    linkError(input, shouldShow);

    const errEl = input.dataset?.error ? $(input.dataset.error) : null;
    if (errEl) errEl.hidden = !shouldShow;
    if (shouldShow && announce && announcer && errEl) {
      clearTimeout(announceTimer);
      announcer.textContent = '';
      announceTimer = setTimeout(() => {
        announcer.textContent = errEl.textContent || '';
      }, 450);
    }
    return valid;
  }

  function bindFieldValidation(id) {
    const el = $(id);
    if (!el) return;
    el.setAttribute?.('aria-invalid', 'false');
    el.onblur = () => {
      const st = fieldState.get(el) || { interacted: false, blurred: false };
      st.blurred = true;
      fieldState.set(el, st);
      if (st.interacted) validateField(el, { announce: true });
    };
    el.oninput = () => {
      const st = fieldState.get(el) || { interacted: false, blurred: false };
      st.interacted = true;
      fieldState.set(el, st);
      if (st.blurred) validateField(el, { announce: false });
    };
  }

  function setMode(next) {
    mode = next === 'prometheus_http' ? 'prometheus_http' : 'ssh_stream';
    $('remote-mode-ssh')?.setAttribute('aria-pressed', String(mode === 'ssh_stream'));
    $('remote-mode-prom')?.setAttribute('aria-pressed', String(mode === 'prometheus_http'));
    if ($('remote-ssh-fields')) $('remote-ssh-fields').hidden = mode !== 'ssh_stream';
    if ($('remote-prom-fields')) $('remote-prom-fields').hidden = mode !== 'prometheus_http';
    if ($('remote-mode-note')) {
      $('remote-mode-note').textContent = mode === 'ssh_stream'
        ? '单条 SSH 长连接只读采集 /proc/net/dev、/proc/net/snmp 与 ss -tinp，无需在服务器安装 Agent，可同时观测网卡吞吐与逐连接流量/RTT/重传；仅支持密钥 / ssh-agent（BatchMode=yes）。'
        : '只读拉取 Prometheus node_exporter（或 Netdata Prometheus 接口）的 /metrics 端点，适合不开放 SSH 壳层或已有监控的生产节点；支持本机 SSH 隧道地址，不提供逐连接明细。';
    }
    if ($('remote-flows-panel')) {
      $('remote-flows-panel').hidden = mode === 'prometheus_http' && (!latestSnapshot || latestSnapshot.flow_visibility === 'interface_only');
    }
    savePrefs();
  }

  function readSavedProfiles() {
    try {
      const raw = window.localStorage?.getItem(PROFILES_KEY);
      const list = raw ? JSON.parse(raw) : [];
      return Array.isArray(list) ? list.filter(p => p && typeof p.host === 'string' && p.host.trim()) : [];
    } catch (_) {
      return [];
    }
  }

  function writeSavedProfiles(list) {
    try {
      window.localStorage?.setItem(PROFILES_KEY, JSON.stringify(list.slice(0, 12)));
    } catch (_) {}
  }

  function syncKeyPickerWithIdentity() {
    const picker = $('remote-key-picker');
    const idInput = $('remote-identity');
    if (!picker || !idInput) return;
    const val = idInput.value.trim();
    const matched = discoveredKeys.find(k => k.path === val || k.name === val);
    picker.value = matched ? matched.path : '';
  }

  // 解析用户直接粘贴的完整 `ssh ...` 命令或 `user@host:port` 简写，免去逐框手动输入。
  // Parse a pasted `ssh ...` CLI command or `user@host[:port]` shorthand into form fields.
  function parseSshCommand(raw) {
    const input = String(raw || '').trim();
    if (!input) return null;
    const looksLikeCmd = /^ssh(?:\.exe)?\s+/i.test(input);
    const looksLikeUserHost = !/\s/.test(input) && /^[^\s@]+@[^\s@]+$/.test(input);
    if (!looksLikeCmd && !looksLikeUserHost) return null;

    if (looksLikeUserHost) {
      const [user, hostPart] = input.split('@');
      let host = hostPart;
      let port = null;
      const m = hostPart.match(/^([^:\[\]]+):(\d{1,5})$/);
      if (m) {
        host = m[1];
        port = Number(m[2]);
      }
      return { host, user, port };
    }

    const tokens = [];
    const re = /"([^"]*)"|'([^']*)'|(\S+)/g;
    let match;
    while ((match = re.exec(input)) !== null) {
      tokens.push(match[1] ?? match[2] ?? match[3]);
    }
    if (!tokens.length || !/^ssh(?:\.exe)?$/i.test(tokens[0])) return null;

    const out = {};
    for (let i = 1; i < tokens.length; i++) {
      const tok = tokens[i];
      if (tok === '--') {
        if (tokens[i + 1]) {
          out._dest = tokens[i + 1];
        }
        break;
      }
      if (tok === '-p' && tokens[i + 1]) {
        const p = Number(tokens[++i]);
        if (Number.isInteger(p) && p >= 1 && p <= 65535) out.port = p;
      } else if (tok === '-l' && tokens[i + 1]) {
        out.user = tokens[++i];
      } else if (tok === '-i' && tokens[i + 1]) {
        out.identity_file = tokens[++i];
      } else if (tok === '-J' && tokens[i + 1]) {
        out.jump_host = tokens[++i];
      } else if (tok === '-o' && tokens[i + 1]) {
        const opt = tokens[++i];
        const eq = opt.indexOf('=');
        if (eq > 0) {
          const k = opt.slice(0, eq).toLowerCase();
          const v = opt.slice(eq + 1);
          if (k === 'hostkeyalias') out.host_key_alias = v;
          else if (k === 'stricthostkeychecking' && v.toLowerCase() === 'yes') out.host_key_policy = 'strict';
          else if (k === 'identityfile') out.identity_file = v;
          else if (k === 'proxyjump') out.jump_host = v;
          else if (k === 'port') {
            const p = Number(v);
            if (Number.isInteger(p) && p >= 1 && p <= 65535) out.port = p;
          } else if (k === 'user') out.user = v;
        }
      } else if (tok.startsWith('-')) {
        // 跳过不带参数或未使用的单字母标志（如 -T、-v、-N）。
      } else if (!out._dest) {
        out._dest = tok;
        break;
      }
    }

    if (!out._dest) return null;
    if (out._dest.includes('@')) {
      const [u, h] = out._dest.split('@');
      if (u && !out.user) out.user = u;
      out.host = h;
    } else {
      out.host = out._dest;
    }
    delete out._dest;
    return out.host ? out : null;
  }

  function applyParsedFields(fields, sourceLabel) {
    if (!fields) return;
    setMode('ssh_stream');
    if (fields.host != null && $('remote-host')) $('remote-host').value = fields.host;
    if (fields.port != null && $('remote-port')) $('remote-port').value = String(fields.port);
    else if ($('remote-port') && !fields.keepPort) $('remote-port').value = '22';
    if (fields.user != null && $('remote-user')) $('remote-user').value = fields.user;
    if (fields.identity_file != null && $('remote-identity')) $('remote-identity').value = fields.identity_file;
    if (fields.identity_env_var != null && $('remote-key-env')) $('remote-key-env').value = fields.identity_env_var;
    if (fields.jump_host != null && $('remote-jump')) $('remote-jump').value = fields.jump_host;
    if (fields.host_key_alias != null && $('remote-hostkey-alias')) $('remote-hostkey-alias').value = fields.host_key_alias;
    if (fields.host_key_policy && $('remote-hostkey')) $('remote-hostkey').value = fields.host_key_policy;
    else if (fields.host_key_alias && $('remote-hostkey')) $('remote-hostkey').value = 'strict';
    if (fields.interval_secs && $('remote-interval')) $('remote-interval').value = String(fields.interval_secs);
    syncKeyPickerWithIdentity();
    validateField($('remote-host'));
    validateField($('remote-port'));
    savePrefs();
    if (sourceLabel && $('remote-feedback')) {
      $('remote-feedback').replaceChildren(text('p', sourceLabel, 'panel-sub'));
    }
  }

  function renderServerChips() {
    const strip = $('remote-server-chips');
    if (!strip) return;
    strip.replaceChildren();
    const saved = readSavedProfiles();
    const seenHosts = new Set(saved.map(p => p.host));
    let count = 0;

    for (const prof of saved) {
      const chip = text('button', '', 'remote-chip');
      chip.type = 'button';
      const label = prof.user ? `${prof.user}@${prof.host}` : prof.host;
      chip.append(text('span', label), text('span', '已保存', 'remote-chip-tag'));
      chip.title = `一键填入 ${label}${prof.host_key_alias ? ` (HostKeyAlias ${prof.host_key_alias})` : ''}`;
      chip.onclick = () => applyParsedFields(prof, `已载入快捷服务器：${label}`);

      const del = text('span', '×', 'remote-chip-del');
      del.setAttribute('role', 'button');
      del.setAttribute('aria-label', `删除已保存服务器 ${label}`);
      del.onclick = e => {
        e?.stopPropagation?.();
        writeSavedProfiles(readSavedProfiles().filter(p => !(p.host === prof.host && (p.user || '') === (prof.user || '') && (p.port || 22) === (prof.port || 22))));
        renderServerChips();
      };
      chip.append(del);
      strip.append(chip);
      count++;
    }

    for (const node of discoveredProxyNodes) {
      if (seenHosts.has(node.host)) continue;
      seenHosts.add(node.host);
      const chip = text('button', '', node.active ? 'remote-chip is-active-proxy' : 'remote-chip');
      chip.type = 'button';
      const chipLabel = node.name && node.name !== node.host ? `${node.name} · ${node.host}` : node.host;
      chip.append(
        text('span', chipLabel),
        text('span', node.active ? '当前转发节点' : `代理节点${node.proxy_type ? ` · ${node.proxy_type}` : ''}`, 'remote-chip-tag')
      );
      chip.title = `从本地代理配置发现：${node.name} (${node.host})${node.suggested_key ? ' · 已匹配本机云私钥' : ''}`;
      chip.onclick = () => {
        const nextFields = {
          host: node.host,
          port: 22,
          host_key_alias: node.suggested_host_key_alias || ''
        };
        if (node.suggested_key && $('remote-key-picker')) {
          $('remote-key-picker').value = node.suggested_key;
        }
        const keyName = node.suggested_key ? node.suggested_key.split(/[\\/]/).pop() : '';
        const needEncrypt = Boolean(keyName && !lastEnvKeyStatus?.encrypted_valid);
        const guide = needEncrypt
          ? `已载入代理节点 ${node.name}（${node.host}），已匹配私钥 ${keyName}；填写用户名（如 admin / ubuntu）并点「带盐加密写入」即可开始监控。`
          : `已载入代理节点 ${node.name}（${node.host}）${node.suggested_host_key_alias ? `，已关联指纹别名 ${node.suggested_host_key_alias}` : ''}。`;
        applyParsedFields(nextFields, guide);
        if (node.suggested_key && $('remote-key-picker')) {
          $('remote-key-picker').value = node.suggested_key;
        }
      };
      strip.append(chip);
      count++;
    }

    for (const h of discoveredHosts) {
      if (seenHosts.has(h.alias) || (h.host_name && seenHosts.has(h.host_name))) continue;
      seenHosts.add(h.alias);
      if (h.host_name) seenHosts.add(h.host_name);
      const chip = text('button', '', 'remote-chip');
      chip.type = 'button';
      chip.append(text('span', h.alias), text('span', 'ssh config', 'remote-chip-tag'));
      chip.title = [h.user ? `${h.user}@` : '', h.host_name || h.alias, h.port && h.port !== 22 ? `:${h.port}` : ''].join('');
      chip.onclick = () => applySshPreset(h.alias);
      strip.append(chip);
      count++;
    }

    for (const peer of discoveredActivePeers) {
      if (seenHosts.has(peer.host)) continue;
      seenHosts.add(peer.host);
      const chip = text('button', '', 'remote-chip');
      chip.type = 'button';
      chip.append(text('span', `${peer.host}:${peer.port}`), text('span', '活跃 SSH', 'remote-chip-tag'));
      chip.title = `本机当前活跃 SSH 连接（${peer.process || 'TCP :22'}）`;
      chip.onclick = () => applyParsedFields({ host: peer.host, port: peer.port, keepPort: true }, `已填入当前活跃 SSH 目标 ${peer.host}`);
      strip.append(chip);
      count++;
    }

    let knownShown = 0;
    for (const kh of discoveredKnownHosts) {
      if (knownShown >= 4 || seenHosts.has(kh)) continue;
      seenHosts.add(kh);
      const chip = text('button', '', 'remote-chip');
      chip.type = 'button';
      chip.append(text('span', kh), text('span', 'known_hosts', 'remote-chip-tag'));
      chip.title = `来自 ~/.ssh/known_hosts：点击填入 ${kh}`;
      chip.onclick = () => applyParsedFields({ host: kh, port: 22 }, `已从 known_hosts 填入 ${kh}`);
      strip.append(chip);
      knownShown++;
      count++;
    }

    if (count === 0) {
      strip.append(text('span', '暂未发现快捷配置，可粘贴整条 ssh 命令到下方地址框或填写后点击「保存为快捷服务器」', 'remote-chip-empty'));
    }
  }

  function saveCurrentProfile() {
    if (mode !== 'ssh_stream') return;
    if (!validateField($('remote-host'), { force: true }) || !validateField($('remote-port'), { force: true })) return;
    const cfg = collectConfig();
    const prof = {
      host: cfg.host,
      port: cfg.port,
      user: cfg.user,
      identity_file: cfg.identity_file,
      identity_env_var: cfg.identity_env_var,
      jump_host: cfg.jump_host,
      host_key_alias: cfg.host_key_alias,
      host_key_policy: cfg.host_key_policy,
      interval_secs: cfg.interval_secs
    };
    const rest = readSavedProfiles().filter(p => !(p.host === prof.host && (p.user || '') === (prof.user || '') && (p.port || 22) === (prof.port || 22)));
    writeSavedProfiles([prof, ...rest]);
    renderServerChips();
    if ($('remote-feedback')) {
      $('remote-feedback').replaceChildren(text('p', `已保存快捷服务器 ${prof.user ? `${prof.user}@` : ''}${prof.host}`, 'panel-sub'));
    }
  }

  function renderEnvKeyStatus(status) {
    lastEnvKeyStatus = status || null;
    const el = $('remote-env-key-status');
    if (!el) return;
    if (!status) {
      el.textContent = '仅接受 wiesler-dpapi-v1 带盐密文，明文私钥将被拒绝';
      el.setAttribute('data-tone', 'neutral');
      return;
    }
    el.textContent = status.detail || '';
    el.setAttribute('data-tone', status.encrypted_valid ? 'ok' : status.plaintext_rejected ? 'danger' : 'neutral');
  }

  async function checkEnvKeyStatus() {
    if (!invoke) return null;
    const envVar = ($('remote-key-env')?.value || '').trim();
    if (!envVar) {
      renderEnvKeyStatus({
        env_var: '',
        present: false,
        encrypted_valid: false,
        plaintext_rejected: false,
        detail: '环境变量已留空，将改用 ssh-agent 或下方备用私钥路径'
      });
      return null;
    }
    try {
      const st = await invoke('remote_check_env_key', { envVar });
      renderEnvKeyStatus(st);
      return st;
    } catch (error) {
      renderEnvKeyStatus({
        env_var: envVar,
        present: false,
        encrypted_valid: false,
        plaintext_rejected: false,
        detail: `检查环境变量失败：${error?.message || String(error)}`
      });
      return null;
    }
  }

  async function encryptSelectedKeyToEnv() {
    if (!invoke) return;
    const keyPath = ($('remote-key-picker')?.value || $('remote-identity')?.value || '').trim();
    const envVar = ($('remote-key-env')?.value || 'WIESLER_SSH_KEY_ENC').trim() || 'WIESLER_SSH_KEY_ENC';
    if (!keyPath) {
      if ($('remote-feedback')) {
        $('remote-feedback').replaceChildren(text('p', '请先在下拉框选择一把本机私钥文件，再点击带盐加密写入。', 'remote-warn-banner'));
      }
      return;
    }
    const persistUserEnv = $('remote-persist-env') ? Boolean($('remote-persist-env').checked) : true;
    if ($('remote-encrypt-to-env')) $('remote-encrypt-to-env').disabled = true;
    try {
      const st = await invoke('remote_encrypt_key_to_env', { keyPath, envVar, persistUserEnv });
      if ($('remote-key-env')) $('remote-key-env').value = st.env_var || envVar;
      // 加密入环境变量后清空明文路径字段，默认优先走环境变量加载。
      if ($('remote-identity')) $('remote-identity').value = '';
      renderEnvKeyStatus(st);
      savePrefs();
      if ($('remote-feedback')) {
        $('remote-feedback').replaceChildren(text('p', st.detail, 'panel-sub'));
      }
    } catch (error) {
      if ($('remote-feedback')) {
        $('remote-feedback').replaceChildren(text('p', String(error?.message || error), 'remote-error-banner'));
      }
    } finally {
      if ($('remote-encrypt-to-env')) $('remote-encrypt-to-env').disabled = false;
    }
  }

  function renderSshPresets(report) {
    const select = $('remote-ssh-preset');
    const hint = $('remote-ssh-env');
    const hosts = Array.isArray(report?.hosts) ? report.hosts : [];
    const keys = Array.isArray(report?.keys) ? report.keys : [];
    const knownHosts = Array.isArray(report?.known_hosts) ? report.known_hosts : [];
    const activePeers = Array.isArray(report?.active_peers) ? report.active_peers : [];
    const proxyNodes = Array.isArray(report?.proxy_nodes) ? report.proxy_nodes : [];
    const awsRegions = Array.isArray(report?.aws_regions) ? report.aws_regions : [];
    discoveredHosts = hosts;
    discoveredKeys = keys;
    discoveredKnownHosts = knownHosts;
    discoveredActivePeers = activePeers;
    discoveredProxyNodes = proxyNodes;
    discoveredAwsRegions = awsRegions;

    if (hint) {
      if (!report) {
        hint.textContent = '正在扫描本地代理节点、OpenSSH、私钥与活跃连接…';
      } else if (!report.ssh_available) {
        hint.textContent = '未检测到系统 ssh 客户端，可安装 Windows OpenSSH 或改用 Prometheus 模式';
      } else {
        const parts = [];
        if (proxyNodes.length) {
          const activeCnt = proxyNodes.filter(n => n.active).length;
          parts.push(activeCnt ? `代理节点 ${proxyNodes.length}（${activeCnt} 活跃）` : `代理节点 ${proxyNodes.length}`);
        }
        parts.push(`ssh config ${hosts.length}`);
        if (keys.length) parts.push(`私钥 ${keys.length}`);
        if (knownHosts.length) parts.push(`known_hosts ${knownHosts.length}`);
        if (activePeers.length) parts.push(`活跃 SSH ${activePeers.length}`);
        if (awsRegions.length) parts.push(`AWS ${awsRegions[0]}`);
        hint.textContent = `已自动发现：${parts.join(' · ')}`;
      }
    }

    const keyPicker = $('remote-key-picker');
    if (keyPicker) {
      const prevVal = $('remote-identity')?.value?.trim() || keyPicker.value || '';
      keyPicker.replaceChildren();
      const autoOpt = text('option', keys.length ? `自动（ssh-agent / 默认私钥 · 已扫到 ${keys.length} 把）` : '自动（ssh-agent / 默认私钥）');
      autoOpt.value = '';
      keyPicker.append(autoOpt);
      for (const k of keys) {
        const opt = text('option', k.name);
        opt.value = k.path;
        opt.title = k.path;
        keyPicker.append(opt);
      }
      if (prevVal && keys.some(k => k.path === prevVal)) keyPicker.value = prevVal;
    }

    const dataList = $('remote-known-hosts-list');
    if (dataList) {
      dataList.replaceChildren();
      const suggestions = [...new Set([
        ...proxyNodes.map(n => n.host),
        ...hosts.map(h => h.alias),
        ...knownHosts,
        ...activePeers.map(p => p.host)
      ])];
      for (const item of suggestions) {
        const opt = text('option', '');
        opt.value = item;
        dataList.append(opt);
      }
    }

    if (select) {
      select.replaceChildren();
      const placeholder = text('option', hosts.length ? `从 ~/.ssh/config 选择主机（${hosts.length}）…` : '未在 ~/.ssh/config 发现命名主机');
      placeholder.value = '';
      select.append(placeholder);
      for (const h of hosts) {
        const detail = [h.user ? `${h.user}@` : '', h.host_name || h.alias, h.port && h.port !== 22 ? `:${h.port}` : ''].join('');
        const opt = text('option', h.host_name ? `${h.alias} · ${detail}` : h.alias);
        opt.value = h.alias;
        select.append(opt);
      }
      select.disabled = hosts.length === 0;
    }
    if (report?.env_key) {
      const currentEnv = ($('remote-key-env')?.value || '').trim();
      if (!currentEnv || currentEnv === report.env_key.env_var) {
        renderEnvKeyStatus(report.env_key);
      }
    }
    renderServerChips();
  }

  async function discoverSshHosts(force = false) {
    if (!invoke) {
      renderSshPresets(null);
      if ($('remote-ssh-env')) $('remote-ssh-env').textContent = '服务器监控需在 Wiesler 桌面程序中运行';
      return;
    }
    if (discoverBusy || (!force && discoveredOnce)) return;
    discoverBusy = true;
    if ($('remote-ssh-refresh')) $('remote-ssh-refresh').disabled = true;
    try {
      const report = await invoke('remote_discover_ssh_hosts');
      discoveredOnce = true;
      renderSshPresets(report);
    } catch (error) {
      if ($('remote-ssh-env')) $('remote-ssh-env').textContent = `读取 SSH 配置失败：${error?.message || String(error)}`;
    } finally {
      discoverBusy = false;
      if ($('remote-ssh-refresh')) $('remote-ssh-refresh').disabled = false;
    }
  }

  function applySshPreset(alias) {
    const entry = discoveredHosts.find(h => h.alias === alias);
    if (!entry) return;
    // 优先使用 SSH 别名以便保留 ~/.ssh/config 中的全部高级选项。
    // Prefer the SSH config alias so OpenSSH applies all Host directives cleanly.
    applyParsedFields({
      host: entry.alias,
      port: entry.port || 22,
      user: entry.user || '',
      identity_file: entry.identity_file || '',
      jump_host: entry.proxy_jump || '',
      host_key_alias: entry.host_key_alias || ''
    }, `已填入 ~/.ssh/config 主机：${entry.alias}`);
  }

  function renderTrend(history) {
    const rxPath = $('remote-trend-rx');
    const txPath = $('remote-trend-tx');
    const rxArea = $('remote-trend-rx-area');
    const txArea = $('remote-trend-tx-area');
    const scaleEl = $('remote-trend-scale');
    if (!rxPath || !txPath) return;
    const points = Array.isArray(history) ? history : [];
    const max = Math.max(1, ...points.flatMap(p => [p.rx_bps || 0, p.tx_bps || 0]));

    for (const [key, lineEl, areaEl] of [
      ['rx_bps', rxPath, rxArea],
      ['tx_bps', txPath, txArea]
    ]) {
      let connected = false;
      const segments = [];
      const d = points.map((p, i) => {
        const val = p[key];
        if (val == null || !Number.isFinite(val)) {
          connected = false;
          return '';
        }
        const x = (60 - points.length + i) * 800 / 59;
        const y = 148 - (val / max) * 136;
        if (!connected) segments.push([]);
        segments.at(-1).push([x, y]);
        const cmd = connected ? 'L' : 'M';
        connected = true;
        return `${cmd}${x.toFixed(1)},${y.toFixed(1)}`;
      }).join(' ');
      const area = segments
        .filter(seg => seg.length > 1)
        .map(seg => `M${seg[0][0].toFixed(1)},154 ` + seg.map(([x, y]) => `L${x.toFixed(1)},${y.toFixed(1)}`).join(' ') + ` L${seg.at(-1)[0].toFixed(1)},154 Z`)
        .join(' ');
      lineEl.setAttribute('d', d);
      areaEl?.setAttribute('d', area);
    }
    if (scaleEl) {
      scaleEl.textContent = points.some(p => p.rx_bps != null || p.tx_bps != null)
        ? `峰值 ${bytes(max)}/s`
        : '等待连续采样';
    }
  }

  function renderFlowTopology(snap) {
    const container = $('remote-flow-map');
    const empty = $('remote-flow-map-empty');
    if (!container) return;
    container.replaceChildren();
    const flows = Array.isArray(snap?.flows) ? snap.flows : [];
    const ifaces = (Array.isArray(snap?.interfaces) ? snap.interfaces : []).filter(i => !i.is_loopback);

    if (flows.length > 0) {
      if (empty) empty.hidden = true;
      const top = flows.slice(0, 6);
      const height = Math.max(156, top.length * 44 + 24);
      const width = 760;
      container.setAttribute('viewBox', `0 0 ${width} ${height}`);
      const maxRate = Math.max(1, ...top.map(f => (f.rx_bps || 0) + (f.tx_bps || 0)));

      top.forEach((f, idx) => {
        const y = 26 + idx * 42;
        const site = M?.resolveSite?.(f.remote_addr);
        const procLabel = f.process ? `${f.process}${f.pid ? ` #${f.pid}` : ''}` : `本地 :${f.local_port}`;
        const peerLabel = site ? `${site.name} (${f.remote_addr}:${f.remote_port})` : formatEndpoint(f.remote_addr, f.remote_port);
        const rateTotal = (f.rx_bps || 0) + (f.tx_bps || 0);
        const strokeW = Math.min(4, 1.3 + (rateTotal / maxRate) * 2.5);

        const leftBox = svg('rect', { x: 8, y: y - 15, width: 204, height: 30, rx: 6, class: 'rfm-node rfm-proc' });
        const leftText = svg('text', { x: 18, y: y + 4, class: 'rfm-text' });
        leftText.textContent = procLabel.length > 24 ? `${procLabel.slice(0, 22)}…` : procLabel;

        const rightBox = svg('rect', { x: 472, y: y - 15, width: 280, height: 30, rx: 6, class: 'rfm-node rfm-peer' });
        const rightText = svg('text', { x: 482, y: y + 4, class: 'rfm-text' });
        rightText.textContent = peerLabel.length > 34 ? `${peerLabel.slice(0, 32)}…` : peerLabel;

        const line = svg('path', {
          d: `M 212 ${y} C 296 ${y}, 388 ${y}, 472 ${y}`,
          class: `rfm-edge${rateTotal > 0 ? ' active' : ''}`,
          'stroke-width': strokeW.toFixed(2)
        });
        const rateBadge = svg('text', { x: 342, y: y - 5, 'text-anchor': 'middle', class: 'rfm-rate' });
        rateBadge.textContent = rateTotal > 0
          ? `↓${bytes(f.rx_bps || 0)}/s  ↑${bytes(f.tx_bps || 0)}/s`
          : (f.rtt_ms != null ? `${f.protocol} · RTT ${f.rtt_ms.toFixed(1)} ms` : `${f.protocol} · 活跃`);

        container.append(line, leftBox, leftText, rightBox, rightText, rateBadge);
      });
      return;
    }

    if (ifaces.length > 0) {
      if (empty) empty.hidden = true;
      const top = ifaces.slice(0, 5);
      const height = Math.max(132, top.length * 40 + 20);
      const width = 760;
      container.setAttribute('viewBox', `0 0 ${width} ${height}`);
      const maxRate = Math.max(1, ...top.map(i => Math.max(i.rx_bps || 0, i.tx_bps || 0)));

      top.forEach((iface, idx) => {
        const y = 26 + idx * 38;
        const label = svg('text', { x: 10, y: y + 4, class: 'rfm-text' });
        label.textContent = `${iface.name} (${INTERFACE_KIND_LABELS[iface.kind] || iface.kind})`;
        const rxW = Math.max(2, ((iface.rx_bps || 0) / maxRate) * 260);
        const txW = Math.max(2, ((iface.tx_bps || 0) / maxRate) * 260);
        const rxBar = svg('rect', { x: 200, y: y - 10, width: rxW.toFixed(1), height: 8, rx: 3, class: 'rfm-bar-rx' });
        const txBar = svg('rect', { x: 200, y: y + 2, width: txW.toFixed(1), height: 8, rx: 3, class: 'rfm-bar-tx' });
        const stat = svg('text', { x: 476, y: y + 4, class: 'rfm-rate' });
        stat.textContent = `↓ ${formatRate(iface.rx_bps)} · ↑ ${formatRate(iface.tx_bps)}`;
        container.append(label, rxBar, txBar, stat);
      });
      return;
    }

    if (empty) empty.hidden = false;
  }

  function renderInterfaces(interfaces) {
    const tbody = $('remote-if-rows');
    if (!tbody) return;
    tbody.replaceChildren();
    const list = Array.isArray(interfaces) ? interfaces : [];
    if (!list.length) {
      const tr = text('tr', '');
      const td = text('td', '连接服务器后显示各网卡实时吞吐与丢包统计');
      td.colSpan = 6;
      tr.append(td);
      tbody.append(tr);
      return;
    }
    const labels = ['网卡', '下行速率', '上行速率', '包率 (pps)', '累计收发', '丢包 / 错包'];
    for (const iface of list) {
      const tr = text('tr', '', iface.is_loopback ? 'remote-if-loopback' : '');
      const th = text('th', '');
      th.scope = 'row';
      th.append(
        text('span', iface.name, 'dns-mono'),
        text('span', INTERFACE_KIND_LABELS[iface.kind] || iface.kind, 'dns-sub-meta')
      );
      const rxCell = text('td', formatRate(iface.rx_bps), 'dns-mono rate-rx-cell');
      const txCell = text('td', formatRate(iface.tx_bps), 'dns-mono rate-tx-cell');
      const ppsCell = text('td', formatPps(iface.rx_pps, iface.tx_pps), 'dns-mono');
      const totCell = text('td', `↓ ${bytes(iface.rx_bytes)} / ↑ ${bytes(iface.tx_bytes)}`, 'dns-mono');
      const errTotal = (iface.rx_drops || 0) + (iface.tx_drops || 0) + (iface.rx_errors || 0) + (iface.tx_errors || 0);
      const deltaNote = (iface.drop_delta || 0) + (iface.error_delta || 0) > 0
        ? ` (+${(iface.drop_delta || 0) + (iface.error_delta || 0)})`
        : '';
      const dropCell = text('td', `丢 ${iface.rx_drops + iface.tx_drops} · 错 ${iface.rx_errors + iface.tx_errors}${deltaNote}`, errTotal > 0 ? 'remote-warn-text' : '');
      [rxCell, txCell, ppsCell, totCell, dropCell].forEach((cell, idx) => {
        cell.setAttribute('data-label', labels[idx + 1]);
      });
      tr.append(th, rxCell, txCell, ppsCell, totCell, dropCell);
      tbody.append(tr);
    }
  }

  function filteredFlows(flows) {
    const q = ($('remote-flow-search')?.value || '').trim().toLowerCase();
    const proto = $('remote-flow-proto')?.value || '';
    const sortBy = $('remote-flow-sort')?.value || 'rate';
    const list = (Array.isArray(flows) ? flows : []).filter(f => {
      if (proto && f.protocol !== proto) return false;
      if (!q) return true;
      const site = M?.resolveSite?.(f.remote_addr);
      const haystack = [
        f.process, f.pid, f.local_addr, f.local_port, f.remote_addr, f.remote_port, f.protocol,
        site?.name, site?.url
      ];
      return haystack.some(v => v != null && String(v).toLowerCase().includes(q));
    });

    list.sort((a, b) => {
      if (sortBy === 'bytes') {
        const tb = (b.rx_bytes || 0) + (b.tx_bytes || 0);
        const ta = (a.rx_bytes || 0) + (a.tx_bytes || 0);
        return tb - ta;
      }
      if (sortBy === 'rtt') {
        return (b.rtt_ms ?? -1) - (a.rtt_ms ?? -1);
      }
      const rb = (b.rx_bps || 0) + (b.tx_bps || 0);
      const ra = (a.rx_bps || 0) + (a.tx_bps || 0);
      return rb - ra || ((b.rx_bytes || 0) + (b.tx_bytes || 0)) - ((a.rx_bytes || 0) + (a.tx_bytes || 0));
    });
    return list;
  }

  function renderFlowsTable(snap) {
    const tbody = $('remote-flow-rows');
    const countEl = $('remote-flow-count');
    if (!tbody) return;
    tbody.replaceChildren();
    const flows = filteredFlows(snap?.flows || []);
    if (countEl) countEl.textContent = `${flows.length} 条活跃流`;

    if (!flows.length) {
      const tr = text('tr', '');
      const msg = !snap || snap.status === 'idle'
        ? '开始 SSH 监控后显示远端活跃 TCP/UDP 连接及每连接实时流速'
        : snap.flow_visibility === 'interface_only'
          ? '当前使用 Prometheus 模式，仅采集网卡与协议栈级指标（切换 SSH 持久流可查看逐连接流量）'
          : '暂无匹配的远端活跃连接';
      const td = text('td', msg);
      td.colSpan = 6;
      tr.append(td);
      tbody.append(tr);
      return;
    }

    const labels = ['进程 / PID', '本地 ↔ 远端', '协议 / 状态', '实时速率', '累计流量', 'RTT / 重传'];
    for (const f of flows.slice(0, 150)) {
      const tr = text('tr', '', (f.retrans_delta || 0) > 0 ? 'dns-evidence' : '');
      const th = text('th', '');
      th.scope = 'row';
      th.append(
        text('span', f.process || '未提供进程名'),
        text('span', f.pid ? `PID ${f.pid}` : `:${f.local_port}`, 'dns-sub-meta')
      );
      const site = M?.resolveSite?.(f.remote_addr);
      const peerCell = text('td', '');
      peerCell.append(
        text('span', site ? `${site.name} · ${formatEndpoint(f.remote_addr, f.remote_port)}` : formatEndpoint(f.remote_addr, f.remote_port), 'dns-mono'),
        text('span', `本地 ${formatEndpoint(f.local_addr, f.local_port)}`, 'dns-sub-meta')
      );
      const protoCell = text('td', `${f.protocol} · ${f.state}`);
      const rateCell = text('td', '');
      rateCell.append(
        text('span', `↓ ${f.rx_bps == null ? '—' : bytes(f.rx_bps) + '/s'}`, 'dns-mono rate-rx-cell'),
        text('span', `↑ ${f.tx_bps == null ? '—' : bytes(f.tx_bps) + '/s'}`, 'dns-sub-meta')
      );
      const totalCell = text('td', f.rx_bytes == null && f.tx_bytes == null ? '—' : `↓ ${bytes(f.rx_bytes)} / ↑ ${bytes(f.tx_bytes)}`, 'dns-mono');
      const rttText = f.rtt_ms != null ? `${f.rtt_ms.toFixed(1)} ms` : '—';
      const retransText = f.retrans_total != null
        ? `重传 ${f.retrans_total}${f.retrans_delta ? ` (+${f.retrans_delta})` : ''}`
        : '—';
      const healthCell = text('td', '');
      healthCell.append(
        text('span', rttText, 'dns-mono'),
        text('span', retransText, 'dns-sub-meta')
      );

      [peerCell, protoCell, rateCell, totalCell, healthCell].forEach((cell, idx) => {
        cell.setAttribute('data-label', labels[idx + 1]);
      });
      tr.append(th, peerCell, protoCell, rateCell, totalCell, healthCell);
      tbody.append(tr);
    }
  }

  const scoreTone = score => (score == null ? 'neutral' : score >= 80 ? 'ok' : score >= 55 ? 'warn' : 'danger');
  const formatMs = v => (v == null || !Number.isFinite(v) ? '—' : (v < 10 ? `${v.toFixed(1)} ms` : `${Math.round(v)} ms`));

  const BOTTLENECK_LABELS = {
    HEALTHY: '转发平稳',
    CLIENT_TO_SERVER_CONGESTION: '入站跨境段拥塞',
    SERVER_EGRESS_DEGRADED: '服务器出站段异常',
    SERVER_NIC_DROPS: '服务器网卡丢包',
    TCP_RETRANS_ELEVATED: 'TCP 重传偏高',
    INTERFACE_ONLY: '仅接口指标',
    WAITING: '等待差分'
  };

  function renderRelayQuality(snap) {
    const rq = snap?.relay_quality || null;
    const pill = $('remote-relay-score-pill');
    const bneck = $('remote-relay-bottleneck');
    if (pill) {
      pill.textContent = rq?.score != null ? `${rq.score} 分 · ${rq.grade}` : '—';
      pill.setAttribute('data-tone', rq?.tone || 'neutral');
    }
    if (bneck) {
      bneck.textContent = rq ? (BOTTLENECK_LABELS[rq.bottleneck] || rq.bottleneck) : '等待采样';
    }

    const renderSeg = (prefix, seg, emptyHint) => {
      const card = $(`remote-seg-${prefix}-card`);
      const scoreEl = $(`remote-seg-${prefix}-score`);
      const metricEl = $(`remote-seg-${prefix}-metric`);
      const detailEl = $(`remote-seg-${prefix}-detail`);
      if (card) card.setAttribute('data-tone', scoreTone(seg?.score ?? null));
      if (scoreEl) scoreEl.textContent = seg?.score != null ? String(seg.score) : '—';
      if (!seg || !seg.active_flows) {
        if (metricEl) metricEl.textContent = emptyHint;
        if (detailEl) detailEl.textContent = seg ? seg.status : '等待采样';
        return;
      }
      if (metricEl) {
        metricEl.textContent = `中位 ${formatMs(seg.median_rtt_ms)} · P90 ${formatMs(seg.p90_rtt_ms)}`;
      }
      if (detailEl) {
        const parts = [`${seg.active_flows} 条流`];
        if (seg.rtt_jitter_ms != null) parts.push(`抖动 ${seg.rtt_jitter_ms.toFixed(1)}ms`);
        parts.push(`重传 +${seg.retrans_delta || 0}`);
        if (seg.send_q_bytes > 0) parts.push(`Send-Q ${bytes(seg.send_q_bytes)}`);
        if (seg.rx_bps != null || seg.tx_bps != null) {
          parts.push(`↓${bytes(seg.rx_bps || 0)}/s ↑${bytes(seg.tx_bps || 0)}/s`);
        }
        detailEl.textContent = parts.join(' · ');
      }
    };

    renderSeg('in', rq?.inbound, '暂无入站转发流');
    renderSeg('out', rq?.outbound, '暂无出站转发流');

    const stackCard = $('remote-seg-stack-card');
    if (stackCard) stackCard.setAttribute('data-tone', scoreTone(rq?.stack_score ?? null));
    if ($('remote-seg-stack-score')) $('remote-seg-stack-score').textContent = rq?.stack_score != null ? String(rq.stack_score) : '—';
    if ($('remote-seg-stack-metric')) {
      $('remote-seg-stack-metric').textContent = rq?.tcp_retrans_ratio_pct != null
        ? `TCP 重传 ${rq.tcp_retrans_ratio_pct.toFixed(2)}%`
        : (rq ? '等待协议栈差分' : '等待差分');
    }
    if ($('remote-seg-stack-detail')) {
      $('remote-seg-stack-detail').textContent = rq
        ? `非回环网卡新增丢包 ${rq.nic_drop_delta} · 新增错包 ${rq.nic_error_delta}`
        : '统计瞬时 TCP 重传率与非回环网卡丢包/错包增量';
    }

    const transCard = $('remote-seg-trans-card');
    if (transCard) transCard.setAttribute('data-tone', scoreTone(rq?.transport_score ?? null));
    if ($('remote-seg-trans-score')) $('remote-seg-trans-score').textContent = rq?.transport_score != null ? String(rq.transport_score) : '—';
    if ($('remote-seg-trans-metric')) {
      $('remote-seg-trans-metric').textContent = rq
        ? `SSH RTT ${formatMs(rq.ssh_rtt_ms)} · 帧抖动 ${formatMs(rq.frame_jitter_ms)}`
        : '等待通道样本';
    }
    if ($('remote-seg-trans-detail')) {
      $('remote-seg-trans-detail').textContent = rq?.relay_symmetry_ratio != null
        ? `出/入站转发速率比 ${rq.relay_symmetry_ratio.toFixed(2)}×（≈1.0× 表示镜像对称转发）`
        : '统计 SSH 控制面 RTT、帧间隔抖动及出/入站速率比';
    }

    if ($('remote-relay-headline')) $('remote-relay-headline').textContent = rq?.headline || '等待远端连续帧采样';
    if ($('remote-relay-detail')) {
      $('remote-relay-detail').textContent = rq?.detail || '开始 SSH 持久流监控后，自动分离入站跨境段与服务器出站段，定位真实转发瓶颈并同步计入首页总网络分。';
    }
    if ($('remote-relay-suggestion')) {
      $('remote-relay-suggestion').textContent = rq?.suggestion ? `建议：${rq.suggestion}` : '';
    }
  }

  function renderSnapshot(snap) {
    latestSnapshot = snap;
    const statusKey = snap?.status || 'idle';
    const meta = STATUS_META[statusKey] || STATUS_META.idle;
    const pill = $('remote-status-pill');
    if (pill) {
      pill.textContent = snap?.hostname && statusKey === 'live' ? `实时 · ${snap.hostname}` : meta.label;
      pill.setAttribute('data-tone', meta.tone);
    }
    const vis = $('remote-visibility-pill');
    if (vis) {
      if (statusKey === 'error') {
        vis.textContent = snap?.target_label ? `连接异常 · ${snap.target_label}` : '连接异常 · 请查看下方提示';
      } else if (statusKey === 'connecting') {
        vis.textContent = snap?.target_label ? `正在连接 ${snap.target_label}…` : '正在建立只读采样会话…';
      } else if (statusKey === 'retrying') {
        vis.textContent = snap?.target_label ? `连接波动，重试中 · ${snap.target_label}` : '连接波动，正在重试…';
      } else {
        vis.textContent = VISIBILITY_LABELS[snap?.flow_visibility || 'idle'] || snap?.flow_visibility || '等待连接';
      }
    }

    const running = Boolean(snap?.running);
    if ($('remote-start')) $('remote-start').disabled = running || !invoke;
    if ($('remote-stop')) $('remote-stop').disabled = !running;
    for (const id of ['remote-mode-ssh', 'remote-mode-prom']) {
      if ($(id)) $(id).disabled = running;
    }

    const fb = $('remote-feedback');
    if (fb) {
      fb.replaceChildren();
      if (snap?.error) fb.append(text('p', snap.error, 'remote-error-banner'));
      else if (snap?.warning) fb.append(text('p', snap.warning, 'remote-warn-banner'));
    }

    const hasSample = Boolean(snap && snap.sample_count > 0);
    if ($('remote-rx-rate')) $('remote-rx-rate').textContent = hasSample ? formatRate(snap.total_rx_bps) : '—';
    if ($('remote-tx-rate')) $('remote-tx-rate').textContent = hasSample ? formatRate(snap.total_tx_bps) : '—';
    if ($('remote-rx-total')) $('remote-rx-total').textContent = hasSample ? `非回环累计 ${bytes(snap.total_rx_bytes)}` : '等待采样';
    if ($('remote-tx-total')) $('remote-tx-total').textContent = hasSample ? `非回环累计 ${bytes(snap.total_tx_bytes)}` : '等待采样';

    const tcp = snap?.tcp_summary;
    if ($('remote-tcp-estab')) {
      $('remote-tcp-estab').textContent = tcp ? String(tcp.established) : '—';
    }
    if ($('remote-tcp-quality')) {
      if (!tcp) {
        $('remote-tcp-quality').textContent = '等待 TCP 协议栈统计';
      } else {
        const parts = [];
        if (tcp.median_rtt_ms != null) parts.push(`中位 RTT ${tcp.median_rtt_ms.toFixed(1)} ms`);
        if (tcp.retrans_ratio_pct != null) parts.push(`重传率 ${tcp.retrans_ratio_pct.toFixed(2)}%`);
        else if (tcp.retrans_segs_total != null) parts.push(`累计重传 ${tcp.retrans_segs_total}`);
        $('remote-tcp-quality').textContent = parts.join(' · ') || 'TCP 连接活跃';
      }
    }

    if ($('remote-host-meta')) {
      $('remote-host-meta').textContent = snap?.hostname || snap?.target_label || '尚未连接';
    }
    if ($('remote-sample-meta')) {
      $('remote-sample-meta').textContent = hasSample
        ? `${snap.kernel || 'Linux'} · 第 ${snap.sample_count} 帧 · ${formatTime(snap.observed_at_ms)}`
        : '支持 SSH 持久流与 Prometheus';
    }

    if ($('remote-flows-panel')) {
      $('remote-flows-panel').hidden = snap?.flow_visibility === 'interface_only';
    }

    renderRelayQuality(snap);
    renderTrend(snap?.history || []);
    renderFlowTopology(snap);
    renderInterfaces(snap?.interfaces || []);
    renderFlowsTable(snap);
    notifyChange();
  }

  function schedulePoll(token) {
    clearTimeout(pollTimer);
    if (!invoke || token !== generation || !latestSnapshot?.running || document.hidden) return;
    const delay = Math.max(500, Math.min(2000, ((latestSnapshot.interval_secs || 2) * 1000) / 2));
    pollTimer = setTimeout(() => pollOnce(token), delay);
  }

  async function pollOnce(token) {
    if (!invoke || token !== generation || pollBusy) return;
    pollBusy = true;
    try {
      const snap = await invoke('remote_flow_snapshot');
      if (token !== generation) return;
      renderSnapshot(snap);
    } catch (error) {
      if (token === generation && $('remote-feedback')) {
        $('remote-feedback').replaceChildren(text('p', `读取远端快照失败：${error?.message || String(error)}`, 'remote-error-banner'));
      }
    } finally {
      pollBusy = false;
      if (token === generation && latestSnapshot?.running && !document.hidden) {
        schedulePoll(token);
      }
    }
  }

  function collectConfig() {
    if (mode === 'prometheus_http') {
      return {
        transport: 'prometheus_http',
        host: '',
        port: 22,
        user: '',
        identity_file: '',
        identity_env_var: '',
        jump_host: '',
        host_key_alias: '',
        host_key_policy: 'accept_new',
        metrics_url: ($('remote-metrics-url')?.value || '').trim(),
        interval_secs: Number($('remote-prom-interval')?.value) || 2
      };
    }
    const envVar = ($('remote-key-env')?.value || '').trim();
    const fallbackIdentity = ($('remote-identity')?.value || '').trim();
    const envStatusMatches = lastEnvKeyStatus && lastEnvKeyStatus.env_var === envVar;
    // 默认变量未配置时不阻断 ssh-agent/config；若变量已设置（含明文）或为自定义变量名则交后端严格校验。
    // Do not block ssh-agent/config when the default env var is unset; still pass present (incl. plaintext) or custom env vars to backend validation.
    const useEnv = Boolean(
      envVar && (
        (envStatusMatches && (lastEnvKeyStatus.encrypted_valid || lastEnvKeyStatus.present))
        || (!envStatusMatches && !fallbackIdentity)
        || (envVar !== 'WIESLER_SSH_KEY_ENC')
      )
    );
    return {
      transport: 'ssh_stream',
      host: ($('remote-host')?.value || '').trim(),
      port: Number($('remote-port')?.value) || 22,
      user: ($('remote-user')?.value || '').trim(),
      identity_file: useEnv ? '' : fallbackIdentity,
      identity_env_var: useEnv ? envVar : '',
      jump_host: ($('remote-jump')?.value || '').trim(),
      host_key_alias: ($('remote-hostkey-alias')?.value || '').trim(),
      host_key_policy: $('remote-hostkey')?.value === 'strict' ? 'strict' : 'accept_new',
      metrics_url: '',
      interval_secs: Number($('remote-interval')?.value) || 2
    };
  }

  async function startMonitoring() {
    if (!invoke) {
      if ($('remote-feedback')) {
        $('remote-feedback').replaceChildren(text('p', '请在 Wiesler 桌面程序中启动服务器监控', 'remote-error-banner'));
      }
      return;
    }
    const fieldsToCheck = mode === 'ssh_stream'
      ? [$('remote-host'), $('remote-port')]
      : [$('remote-metrics-url')];
    let firstInvalid = null;
    for (const el of fieldsToCheck) {
      if (!validateField(el, { force: true }) && !firstInvalid) firstInvalid = el;
    }
    if (firstInvalid) {
      firstInvalid.focus?.();
      return;
    }

    savePrefs();
    const token = ++generation;
    clearTimeout(pollTimer);
    if ($('remote-start')) $('remote-start').disabled = true;
    try {
      const snap = await invoke('remote_flow_start', { config: collectConfig() });
      if (token !== generation) return;
      renderSnapshot(snap);
      pollTimer = setTimeout(() => pollOnce(token), 450);
    } catch (error) {
      if (token !== generation) return;
      if ($('remote-start')) $('remote-start').disabled = false;
      if ($('remote-feedback')) {
        $('remote-feedback').replaceChildren(text('p', String(error?.message || error), 'remote-error-banner'));
      }
    }
  }

  async function stopMonitoring() {
    if (!invoke) return;
    const token = ++generation;
    clearTimeout(pollTimer);
    if ($('remote-stop')) $('remote-stop').disabled = true;
    try {
      const snap = await invoke('remote_flow_stop');
      if (token !== generation) return;
      renderSnapshot(snap);
    } catch (error) {
      if (token === generation && $('remote-feedback')) {
        $('remote-feedback').replaceChildren(text('p', `停止失败：${error?.message || String(error)}`, 'remote-error-banner'));
      }
    }
  }

  function init() {
    if (!$('server-view')) return;
    restorePrefs();
    setMode(mode);
    bindFieldValidation('remote-host');
    bindFieldValidation('remote-port');
    bindFieldValidation('remote-metrics-url');

    if ($('remote-mode-ssh')) $('remote-mode-ssh').onclick = () => setMode('ssh_stream');
    if ($('remote-mode-prom')) $('remote-mode-prom').onclick = () => setMode('prometheus_http');
    if ($('remote-ssh-refresh')) $('remote-ssh-refresh').onclick = () => discoverSshHosts(true);
    if ($('remote-ssh-preset')) {
      $('remote-ssh-preset').onchange = () => {
        if ($('remote-ssh-preset').value) applySshPreset($('remote-ssh-preset').value);
      };
    }
    if ($('remote-key-picker')) {
      $('remote-key-picker').onchange = () => {
        if ($('remote-identity') && !$('remote-key-env')?.value?.trim()) {
          $('remote-identity').value = $('remote-key-picker').value || '';
        }
        savePrefs();
      };
    }
    if ($('remote-encrypt-to-env')) $('remote-encrypt-to-env').onclick = encryptSelectedKeyToEnv;
    if ($('remote-key-env')) {
      $('remote-key-env').onchange = () => {
        savePrefs();
        checkEnvKeyStatus();
      };
    }
    if ($('remote-identity')) {
      $('remote-identity').oninput = () => {
        syncKeyPickerWithIdentity();
      };
    }
    if ($('remote-host')) {
      const origOnInput = $('remote-host').oninput;
      $('remote-host').oninput = e => {
        const parsed = parseSshCommand($('remote-host').value);
        if (parsed) {
          applyParsedFields(parsed, '已从 SSH 命令自动拆解填入主机、用户与参数');
          return;
        }
        origOnInput?.(e);
      };
    }
    if ($('remote-save-profile')) $('remote-save-profile').onclick = saveCurrentProfile;
    renderServerChips();
    if ($('remote-form')) {
      $('remote-form').onsubmit = e => {
        e.preventDefault();
        return startMonitoring();
      };
    }
    if ($('remote-stop')) $('remote-stop').onclick = stopMonitoring;
    if ($('remote-flow-search')) $('remote-flow-search').oninput = () => renderFlowsTable(latestSnapshot);
    if ($('remote-flow-proto')) $('remote-flow-proto').onchange = () => renderFlowsTable(latestSnapshot);
    if ($('remote-flow-sort')) $('remote-flow-sort').onchange = () => renderFlowsTable(latestSnapshot);

    document.addEventListener('visibilitychange', () => {
      if (document.hidden) {
        clearTimeout(pollTimer);
      } else if (latestSnapshot?.running) {
        pollOnce(generation);
      }
    });

    renderSnapshot({
      running: false,
      status: 'idle',
      transport: null,
      target_label: '',
      flow_visibility: 'idle',
      hostname: null,
      kernel: null,
      observed_at_ms: null,
      sample_count: 0,
      interval_secs: 2,
      total_rx_bps: null,
      total_tx_bps: null,
      total_rx_bytes: 0,
      total_tx_bytes: 0,
      interfaces: [],
      flows: [],
      tcp_summary: null,
      history: [],
      warning: null,
      error: null
    });
  }

  function onViewActivated() {
    isActiveView = true;
    discoverSshHosts(false);
    if (latestSnapshot?.running) pollOnce(generation);
  }

  init();

  window.RemoteFlowUI = {
    onViewActivated,
    discoverSshHosts,
    startMonitoring,
    stopMonitoring,
    setMode,
    parseSshCommand,
    saveCurrentProfile,
    onChange: fn => { if (typeof fn === 'function') changeListeners.add(fn); },
    getSnapshot: () => latestSnapshot,
    isActive: () => isActiveView
  };
})();
