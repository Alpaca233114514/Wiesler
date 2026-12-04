const { test } = require('node:test');
const assert = require('node:assert/strict');
const Q = require('../ui/quality-model.js');

test('dynamic weight normalization ignores unprobed dimensions without fabricating scores', () => {
  const result = Q.evaluate({
    nowMs: 1000,
    link: { connected: true, validated: true, transportLabel: '有线以太网' },
    pingTarget: '1.1.1.1',
    pingSent: 0
  });
  assert.equal(result.measuredDimensions, 1);
  assert.equal(result.totalApplicableDimensions, 3);
  assert.equal(result.overallScore, 90);
  assert.equal(result.grade.badge, 'S');
  assert.equal(result.dimensions.find(d => d.id === 'latency_stability').available, false);
  assert.equal(result.dimensions.find(d => d.id === 'reachability_dns').available, false);
  assert.equal(result.dimensions.find(d => d.id === 'proxy_health').available, false);
});

test('hard bottleneck caps clamp high averages on severe loss or RF pollution', () => {
  const highLoss = Q.evaluate({
    nowMs: 2000,
    link: { connected: true, validated: true, transportLabel: 'Wi-Fi' },
    pingSent: 20,
    pingReceived: 12,
    lossPercent: 40,
    averageRttMs: 18,
    recentPings: [
      { outcome: 'reply', rtt_ms: 17 },
      { outcome: 'reply', rtt_ms: 19 }
    ],
    httpsProbe: { ok: true, status_code: 204, latency_ms: 60 },
    systemEgress: { ip: '203.0.113.10' }
  });
  assert.ok(highLoss.overallScore <= 39);
  assert.equal(highLoss.scenarios.find(s => s.id === 'voice').status, 'degraded');

  const severeRf = Q.evaluate({
    nowMs: 3000,
    link: { connected: true, validated: true, transportLabel: 'Wi-Fi' },
    pingSent: 10,
    pingReceived: 10,
    lossPercent: 0,
    averageRttMs: 20,
    httpsProbe: { ok: true, status_code: 204, latency_ms: 80 },
    rfReport: {
      severity: 'severe',
      severity_label: '重度污染',
      score: 88,
      slots: [{ phone_id: 0, band: 'n78', in_service: true, rsrp_dbm: -84, sinr_db: -4, fresh_frames: 5 }],
      attribution: {
        cause: 'CELLULAR_RF_POLLUTION',
        title: '手机蜂窝空口重度污染',
        detail: '剪刀差与低 SINR 并发',
        suggestion: '更换摆放位置或切换频段'
      }
    }
  });
  assert.ok(severeRf.overallScore <= 42);
  assert.equal(severeRf.headline, '手机蜂窝空口重度污染');
  assert.equal(severeRf.advice, '更换摆放位置或切换频段');
});

test('offline link produces score 0 and degraded scenarios', () => {
  const offline = Q.evaluate({ nowMs: 4000, link: { connected: false } });
  assert.equal(offline.overallScore, 0);
  assert.equal(offline.grade.id, 'OFFLINE');
  assert.ok(offline.scenarios.every(s => s.status === 'degraded'));
});

test('jitter, proxy dimension, performance profiles, and sliding history buffer work cleanly', () => {
  const jitter = Q.computeJitterMs([
    { outcome: 'reply', rtt_ms: 20 },
    { outcome: 'lost', rtt_ms: null },
    { outcome: 'reply', rtt_ms: 30 },
    { outcome: 'reply', rtt_ms: 24 }
  ]);
  assert.equal(jitter, 8);

  const healthy = Q.evaluate({
    nowMs: 5000,
    link: { connected: true, validated: true, transportLabel: 'Wi-Fi' },
    pingSent: 10,
    pingReceived: 10,
    lossPercent: 0,
    averageRttMs: 22,
    recentPings: [
      { outcome: 'reply', rtt_ms: 21 },
      { outcome: 'reply', rtt_ms: 23 }
    ],
    dnsInspection: { resolvers: [{ server: '198.18.0.2' }], queries: [{ elapsedMs: 12, addresses: ['93.184.216.34'] }] },
    httpsProbe: { ok: true, status_code: 204, latency_ms: 110 },
    systemEgress: { ip: '203.0.113.1' },
    proxyEgress: { ip: '198.51.100.2', location: { country: 'Japan', city: 'Tokyo' } },
    controllerEnabled: true,
    controllerHealthy: true,
    activeFlowCount: 14,
    proxyFlowCount: 6,
    recentRequestLogs: [{ result: '成功' }, { result: '成功' }]
  });
  assert.equal(healthy.measuredDimensions, 4);
  assert.equal(healthy.totalApplicableDimensions, 4);
  assert.ok(healthy.overallScore >= 90);
  assert.equal(healthy.dimensions.find(d => d.id === 'proxy_health').statusText, '已分流');
  assert.equal(healthy.scenarios.find(s => s.id === 'game').status, 'optimal');
  assert.equal(healthy.scenarios.find(s => s.id === 'proxy').status, 'optimal');

  const buf = Q.createHistoryBuffer(3);
  buf.record({ evaluatedAtMs: 1000, overallScore: 80 }, 20, 0);
  buf.record({ evaluatedAtMs: 1500, overallScore: 82 }, 22, 0); // throttled (<900ms)
  buf.record({ evaluatedAtMs: 2000, overallScore: 85 }, 18, 0);
  buf.record({ evaluatedAtMs: 3000, overallScore: 88 }, 16, 0);
  buf.record({ evaluatedAtMs: 4000, overallScore: 91 }, 15, 0);
  assert.deepEqual(buf.snapshot().map(p => p.score), [85, 88, 91]);

  assert.equal(Q.resolvePerformanceMode('eco').activeTickMs, 3000);
  assert.equal(Q.resolvePerformanceMode('balanced').activeTickMs, 1000);
  assert.equal(Q.resolvePerformanceMode('high').activeTickMs, 500);
  assert.equal(Q.resolvePerformanceMode('unknown').code, 'balanced');
});

<<<<<<< HEAD
test('ssh relay integrates as 5th weighted dimension with normalized breakdown and cap analysis', () => {
  const res = Q.evaluate({
    nowMs: 6000,
    link: { connected: true, validated: true, transportLabel: 'Wi-Fi' },
    pingSent: 10,
    pingReceived: 10,
    lossPercent: 0,
    averageRttMs: 24,
    recentPings: [
      { outcome: 'reply', rtt_ms: 23 },
      { outcome: 'reply', rtt_ms: 25 }
    ],
    dnsInspection: { resolvers: [{ server: '1.1.1.1' }], queries: [{ elapsedMs: 18, addresses: ['1.1.1.1'] }] },
    httpsProbe: { ok: true, status_code: 204, latency_ms: 120 },
    systemEgress: { ip: '203.0.113.1' },
    proxyEgress: { ip: '3.107.70.164', location: { country: 'Australia', city: 'Sydney' } },
    controllerEnabled: true,
    controllerHealthy: true,
    activeFlowCount: 18,
    proxyFlowCount: 10,
    remoteFlow: {
      running: true,
      status: 'live',
      hostname: 'aws-syd',
      sample_count: 3,
      relay_quality: {
        score: 62,
        grade: 'B',
        tone: 'warn',
        bottleneck: 'CLIENT_TO_SERVER_CONGESTION',
        headline: '客户端→服务器入站转发段拥塞，服务器出站正常',
        detail: '入站中位 RTT 310.0ms，出站仅 1.5ms',
        suggestion: '优先尝试切换中转线路',
        inbound: { active_flows: 60, median_rtt_ms: 310, score: 54 },
        outbound: { active_flows: 55, median_rtt_ms: 1.5, score: 98 },
        tcp_retrans_ratio_pct: 2.4
      }
    }
  });

  assert.equal(res.measuredDimensions, 5);
  assert.equal(res.totalApplicableDimensions, 5);
  const wa = res.weightedAnalysis;
  assert.ok(wa);
  const effSum = wa.breakdown.reduce((sum, item) => sum + item.effectiveWeight, 0);
  assert.ok(Math.abs(effSum - 1.0) < 0.01);
  const contribSum = wa.breakdown.reduce((sum, item) => sum + item.contribution, 0);
  assert.ok(Math.abs(contribSum - wa.rawWeightedScore) < 0.4);
  assert.equal(wa.dominantDrag.id, 'ssh_relay');
  assert.equal(wa.pathAttribution.scope, 'ssh_relay');
  assert.match(wa.pathAttribution.title, /入站转发段拥塞/);

  // Severe SSH relay fault triggers hard bottleneck cap <= 52
  const degraded = Q.evaluate({
    nowMs: 7000,
    link: { connected: true, validated: true, transportLabel: 'Wi-Fi' },
    pingSent: 10,
    pingReceived: 10,
    lossPercent: 0,
    averageRttMs: 20,
    httpsProbe: { ok: true, status_code: 204, latency_ms: 90 },
    remoteFlow: {
      running: false,
      status: 'error',
      sample_count: 0,
      error: 'SSH 密钥认证失败'
    }
  });
  assert.ok(degraded.overallScore <= 52);
  assert.ok(degraded.weightedAnalysis.appliedCaps.some(c => c.code === 'SSH_RELAY_SEVERE'));
});

test('system network wifi snapshot scores access dimension without manual RF monitoring', () => {
  const result = Q.evaluate({
    nowMs: 6000,
    link: {
      connected: true,
      validated: true,
      transportLabel: 'Wi-Fi',
      isWifi: true,
      isVpn: true,
      wifi: {
        available: true,
        ssid: 'Office-5G',
        rssi_dbm: -56,
        signal_percent: 88,
        channel: 36,
        rx_mbps: 866,
        bottleneck: false
      }
    }
  });
  const access = result.dimensions.find(d => d.id === 'access_signal');
  assert.equal(access.available, true);
  assert.ok(access.score >= 90);
  assert.match(access.primaryMetric, /-56 dBm/);
  assert.match(access.detail, /Office-5G/);
  assert.match(access.detail, /VPN/);
  assert.match(result.summary, /Wi-Fi -56dBm/);
});
