const connBadge = document.getElementById('conn-badge');
const connLabel = document.getElementById('conn-label');
const speedSubtitle = document.getElementById('speed-subtitle');
const toggleEnabled = document.getElementById('toggle-enabled');
const siteRow = document.getElementById('site-row');
const siteHostnameEl = document.getElementById('site-hostname');
const toggleSite = document.getElementById('toggle-site');
const quickForm = document.getElementById('quick-add-form');
const quickInput = document.getElementById('quick-url');
const quickSubmit = document.getElementById('quick-submit');
const quickFeedback = document.getElementById('quick-feedback');
const taskList = document.getElementById('task-list');
const emptyState = document.getElementById('empty-state');
const clearHistoryBtn = document.getElementById('clear-history');
const ruleSummary = document.getElementById('rule-summary');
const openOptionsBtn = document.getElementById('open-options');

let activeHostname = '';
let currentSettings = {
  enabled: true,
  port: 21300,
  token: '',
  minSizeKB: 0,
  fallbackToBrowser: true,
  bypassDomains: []
};
let currentHandoffs = [];
let currentStatus = null;
let streamAbortController = null;
let reconnectTimer = null;
let syncGeneration = 0;

function formatBytes(bytes) {
  const n = Number(bytes) || 0;
  if (n <= 0) return '0 B';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  const idx = Math.min(units.length - 1, Math.floor(Math.log(n) / Math.log(1000)));
  const val = n / 1000 ** idx;
  return `${val >= 100 ? val.toFixed(0) : val.toFixed(1)} ${units[idx]}`;
}

function formatSpeed(bps) {
  const n = Number(bps) || 0;
  if (n <= 0) return '';
  return `↓ ${formatBytes(n)}/s`;
}

function formatTaskMeta(task) {
  const pct = Math.round(Math.max(0, Math.min(1, Number(task.progress) || 0)) * 100);
  switch (task.status) {
    case 'completed':
    case 'seeding':
      return '已完成';
    case 'error':
      return '下载失败';
    case 'paused':
      return `已暂停 · ${pct}%`;
    case 'queued':
      return '排队中';
    case 'fetching_metadata':
      return '解析元数据';
    case 'finalizing':
      return '校验完成中';
    default:
      if ((task.download_speed || 0) > 0) {
        return `${formatBytes(task.download_speed)}/s · ${pct}%`;
      }
      return `下载中 · ${pct}%`;
  }
}

function isDomainBypassed(host, list) {
  if (!host || !Array.isArray(list)) return false;
  const lower = host.toLowerCase();
  return list.some((raw) => {
    const pat = String(raw || '').trim().toLowerCase().replace(/^\*\./, '');
    return pat && (lower === pat || lower.endsWith(`.${pat}`));
  });
}

function buildRpcHeaders(settings) {
  const headers = {
    'X-Baixar-Client': 'baixar-chrome-extension'
  };
  const token = String(settings?.token || '').trim();
  if (token) {
    headers['X-Baixar-Token'] = token;
  }
  return headers;
}

function renderControls() {
  toggleEnabled.checked = currentSettings.enabled !== false;
  if (activeHostname) {
    siteRow.hidden = false;
    siteHostnameEl.textContent = activeHostname;
    toggleSite.checked = !isDomainBypassed(activeHostname, currentSettings.bypassDomains);
  } else {
    siteRow.hidden = true;
    siteHostnameEl.textContent = '';
  }
}

function renderStatus(status, settings) {
  const port = settings?.port || 21300;
  const minKB = Number(settings?.minSizeKB) || 0;
  const sizeRule = minKB > 0 ? `≥ ${formatBytes(minKB * 1024)}` : '全部大小';
  ruleSummary.textContent = `127.0.0.1:${port} · ${sizeRule}`;

  if (status?.online && status?.authorized) {
    connBadge.dataset.state = 'online';
    connLabel.textContent = status.version ? `已连接 v${status.version}` : '已连接';
    const liveSpeed = formatSpeed(status.download_speed);
    if (liveSpeed) {
      speedSubtitle.textContent = `${liveSpeed} · ${status.active_downloads || 0} 个任务下载中`;
    } else if ((status.active_downloads || 0) > 0) {
      speedSubtitle.textContent = `${status.active_downloads} 个任务进行中`;
    } else {
      speedSubtitle.textContent = '本地 RPC 实时同步中';
    }
  } else if (status?.online && !status?.authorized) {
    connBadge.dataset.state = 'auth';
    connLabel.textContent = '需密钥';
    speedSubtitle.textContent = '请在设置中填写 Baixar 接口密钥';
  } else {
    connBadge.dataset.state = 'offline';
    connLabel.textContent = '未连接';
    speedSubtitle.textContent = settings?.fallbackToBrowser !== false
      ? '离线将自动回退浏览器直接下载'
      : '请先启动 Baixar 桌面客户端';
  }
}

function renderTaskFeed(status, recentHandoffs) {
  taskList.replaceChildren();
  const isOnline = Boolean(status?.online && status?.authorized);
  const liveTasks = isOnline && Array.isArray(status?.recent_tasks) ? status.recent_tasks : [];
  const history = Array.isArray(recentHandoffs) ? recentHandoffs : [];

  if (isOnline) {
    const hasStopped =
      (Number(status?.stopped_downloads) || 0) > 0 ||
      liveTasks.some((t) => t.status === 'completed' || t.status === 'error');
    clearHistoryBtn.textContent = '清理已完成';
    clearHistoryBtn.hidden = !hasStopped;
  } else {
    clearHistoryBtn.textContent = '清空记录';
    clearHistoryBtn.hidden = history.length === 0;
  }

  if (isOnline) {
    if (liveTasks.length === 0) {
      taskList.hidden = true;
      emptyState.hidden = false;
      return;
    }
    taskList.hidden = false;
    emptyState.hidden = true;
    for (const task of liveTasks.slice(0, 6)) {
      const li = document.createElement('li');
      li.className = 'task-item';

      const top = document.createElement('div');
      top.className = 'task-top';

      const name = document.createElement('span');
      name.className = 'task-name';
      name.textContent = task.name || '未命名任务';

      const meta = document.createElement('span');
      meta.className = 'task-meta';
      meta.textContent = formatTaskMeta(task);

      top.append(name, meta);
      li.appendChild(top);

      if (task.status !== 'completed' && task.status !== 'seeding') {
        const pct = Math.round(Math.max(0, Math.min(1, Number(task.progress) || 0)) * 100);
        const track = document.createElement('div');
        track.className = 'progress-track';
        const fill = document.createElement('div');
        fill.className = 'progress-fill';
        fill.style.width = `${pct}%`;
        track.appendChild(fill);
        li.appendChild(track);
      }
      taskList.appendChild(li);
    }
    return;
  }

  if (history.length > 0) {
    taskList.hidden = false;
    emptyState.hidden = true;
    for (const item of history.slice(0, 5)) {
      const li = document.createElement('li');
      li.className = 'task-item';
      const top = document.createElement('div');
      top.className = 'task-top';

      const name = document.createElement('span');
      name.className = 'task-name';
      name.textContent = item.filename || item.url;

      const meta = document.createElement('span');
      meta.className = 'task-meta';
      meta.textContent = item.size > 0 ? formatBytes(item.size) : '已投递';

      top.append(name, meta);
      li.appendChild(top);
      taskList.appendChild(li);
    }
    return;
  }

  taskList.hidden = true;
  emptyState.hidden = false;
}

function applyRpcPayload(data) {
  currentStatus = {
    online: true,
    authorized: true,
    ...data
  };
  renderStatus(currentStatus, currentSettings);
  renderTaskFeed(currentStatus, currentHandoffs);
}

async function detectActiveTabHost() {
  try {
    const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
    if (!tab?.url) return '';
    const u = new URL(tab.url);
    if (u.protocol === 'http:' || u.protocol === 'https:') {
      return u.hostname.toLowerCase();
    }
  } catch {
    // ignore non-web tabs
  }
  return '';
}

async function loadLocalExtensionState() {
  const [stored, host] = await Promise.all([
    chrome.storage.local.get({ settings: null, recentHandoffs: [] }),
    detectActiveTabHost()
  ]);
  if (stored.settings) {
    currentSettings = { ...currentSettings, ...stored.settings };
  }
  currentHandoffs = Array.isArray(stored.recentHandoffs) ? stored.recentHandoffs : [];
  activeHostname = host;
  renderControls();
}

async function pollStatusFallback(port, headers) {
  try {
    const res = await fetch(`http://127.0.0.1:${port}/api/v1/status`, {
      method: 'GET',
      headers,
      cache: 'no-store',
      signal: AbortSignal.timeout(1200)
    });
    if (res.status === 401) {
      currentStatus = { online: true, authorized: false };
      renderStatus(currentStatus, currentSettings);
      renderTaskFeed(currentStatus, currentHandoffs);
      return;
    }
    if (res.ok) {
      const data = await res.json();
      if (data?.ok) {
        applyRpcPayload(data);
        return;
      }
    }
  } catch {
    // offline
  }
  currentStatus = { online: false, authorized: false };
  renderStatus(currentStatus, currentSettings);
  renderTaskFeed(currentStatus, currentHandoffs);
}

function stopLiveRpcStream() {
  syncGeneration += 1;
  if (reconnectTimer) {
    clearTimeout(reconnectTimer);
    reconnectTimer = null;
  }
  if (streamAbortController) {
    streamAbortController.abort();
    streamAbortController = null;
  }
}

async function startLiveRpcStream() {
  stopLiveRpcStream();
  const myGen = syncGeneration;
  const port = Number(currentSettings.port) || 21300;
  const headers = buildRpcHeaders(currentSettings);
  const controller = new AbortController();
  streamAbortController = controller;

  const scheduleReconnect = (delayMs) => {
    if (myGen !== syncGeneration) return;
    reconnectTimer = setTimeout(() => {
      if (myGen === syncGeneration) {
        startLiveRpcStream();
      }
    }, delayMs);
  };

  try {
    const response = await fetch(`http://127.0.0.1:${port}/api/v1/events`, {
      method: 'GET',
      headers,
      cache: 'no-store',
      signal: controller.signal
    });

    if (myGen !== syncGeneration) return;

    if (response.status === 401) {
      currentStatus = { online: true, authorized: false };
      renderStatus(currentStatus, currentSettings);
      renderTaskFeed(currentStatus, currentHandoffs);
      scheduleReconnect(1500);
      return;
    }

    // Backwards compatibility if talking to an older Baixar instance without `/api/v1/events`.
    if (response.status === 404 || !response.body) {
      await pollStatusFallback(port, headers);
      scheduleReconnect(750);
      return;
    }

    if (!response.ok) {
      currentStatus = { online: false, authorized: false };
      renderStatus(currentStatus, currentSettings);
      renderTaskFeed(currentStatus, currentHandoffs);
      scheduleReconnect(1000);
      return;
    }

    const reader = response.body.getReader();
    const decoder = new TextDecoder();
    let buffer = '';

    while (myGen === syncGeneration) {
      const { value, done } = await reader.read();
      if (done) break;
      buffer += decoder.decode(value, { stream: true });

      let newlineIdx = buffer.indexOf('\n');
      while (newlineIdx !== -1) {
        const line = buffer.slice(0, newlineIdx).trim();
        buffer = buffer.slice(newlineIdx + 1);
        if (line.startsWith('data:')) {
          const rawJson = line.slice(5).trim();
          if (rawJson) {
            try {
              const parsed = JSON.parse(rawJson);
              if (parsed?.ok) {
                applyRpcPayload(parsed);
              }
            } catch {
              // ignore malformed chunk
            }
          }
        }
        newlineIdx = buffer.indexOf('\n');
      }
    }
  } catch {
    if (myGen !== syncGeneration) return;
    await pollStatusFallback(port, headers);
  }

  scheduleReconnect(1000);
}

chrome.storage.onChanged.addListener((changes, areaName) => {
  if (areaName !== 'local') return;
  let shouldRestartStream = false;
  if (changes.settings?.newValue) {
    const next = changes.settings.newValue;
    if (next.port !== currentSettings.port || next.token !== currentSettings.token) {
      shouldRestartStream = true;
    }
    currentSettings = { ...currentSettings, ...next };
    renderControls();
    renderStatus(currentStatus, currentSettings);
  }
  if (changes.recentHandoffs?.newValue) {
    currentHandoffs = changes.recentHandoffs.newValue;
    renderTaskFeed(currentStatus, currentHandoffs);
  }
  if (shouldRestartStream) {
    startLiveRpcStream();
  }
});

toggleEnabled.addEventListener('change', async () => {
  const resp = await chrome.runtime.sendMessage({
    type: 'UPDATE_SETTINGS',
    settings: { enabled: toggleEnabled.checked }
  });
  if (resp?.ok) {
    currentSettings = resp.settings;
    renderStatus(currentStatus || resp.status, currentSettings);
  }
});

toggleSite.addEventListener('change', async () => {
  if (!activeHostname) return;
  const resp = await chrome.runtime.sendMessage({
    type: 'TOGGLE_SITE_BYPASS',
    hostname: activeHostname
  });
  if (resp?.ok) {
    currentSettings = resp.settings;
    renderControls();
  }
});

quickInput.addEventListener('input', () => {
  quickInput.setCustomValidity('');
  quickFeedback.hidden = true;
});

quickInput.addEventListener('keydown', (event) => {
  if (event.key === 'Enter' && event.isComposing) {
    event.preventDefault();
  }
});

quickForm.addEventListener('submit', async (event) => {
  event.preventDefault();
  const url = quickInput.value.trim();
  if (!/^(?:https?:\/\/|magnet:\?)/i.test(url)) {
    quickInput.setCustomValidity('请输入以 http://、https:// 或 magnet:? 开头的有效链接');
    quickInput.reportValidity();
    quickInput.focus();
    return;
  }

  quickSubmit.disabled = true;
  try {
    const res = await chrome.runtime.sendMessage({
      type: 'HANDOFF_URL',
      url,
      source: 'popup-manual'
    });
    quickFeedback.hidden = false;
    if (res?.ok) {
      quickFeedback.dataset.error = 'false';
      quickFeedback.textContent = '已投递至 Baixar 下载队列';
      quickInput.value = '';
    } else {
      quickFeedback.dataset.error = 'true';
      quickFeedback.textContent = res?.error || '连接 Baixar 失败，请确认客户端已启动';
    }
  } finally {
    quickSubmit.disabled = false;
  }
});

clearHistoryBtn.addEventListener('click', async () => {
  await chrome.runtime.sendMessage({ type: 'CLEAR_HISTORY' });
});

openOptionsBtn.addEventListener('click', () => {
  chrome.runtime.openOptionsPage();
});

window.addEventListener('pagehide', () => {
  stopLiveRpcStream();
});

document.addEventListener('DOMContentLoaded', async () => {
  await loadLocalExtensionState();
  startLiveRpcStream();
});
