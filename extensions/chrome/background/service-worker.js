/**
 * Baixar Download Helper — Manifest V3 Ephemeral Service Worker.
 *
 * Intercepts Chrome downloads via `chrome.downloads.onDeterminingFilename` (with an `onChanged`
 * fallback when another installed extension owns `onDeterminingFilename`), forwards authenticated
 * Cookies, Referer, User-Agent, and resolved filename to Baixar's localhost RPC bridge
 * (`http://127.0.0.1:21300`), and seamlessly falls back to Chrome's native downloader if Baixar
 * is offline so downloads are never lost.
 */

const DEFAULT_SETTINGS = Object.freeze({
  enabled: true,
  port: 21300,
  token: '',
  minSizeKB: 0,
  sendCookies: true,
  fallbackToBrowser: true,
  interceptMagnets: true,
  notifyOnHandoff: false,
  excludedExtensions: ['crx', 'user.js'],
  bypassDomains: []
});

const MENU_DOWNLOAD_LINK = 'baixar-download-link';
const MENU_DOWNLOAD_MEDIA = 'baixar-download-media';
const MENU_DOWNLOAD_SELECTION = 'baixar-download-selection';
const ALARM_CLEAR_BADGE = 'baixar-clear-badge';
const MAX_RECENT_HISTORY = 15;
const MAX_SESSION_IDS = 120;
const RPC_TIMEOUT_MS = 1800;

// Synchronous same-tick concurrency mutex eliminating TOCTOU races when Chrome fires
// `onDeterminingFilename` and `onChanged` within the same millisecond before async
// `chrome.storage.session` writes resolve. Persistence across SW restarts still uses
// `chrome.storage.session`.
const inFlightDownloadIds = new Set();

// ---------------------------------------------------------------------------
// Top-level synchronous MV3 event registration (required for SW wakeup replay)
// ---------------------------------------------------------------------------

chrome.runtime.onInstalled.addListener(handleInstalled);
chrome.runtime.onStartup.addListener(handleStartup);
chrome.downloads.onDeterminingFilename.addListener(handleDeterminingFilename);
chrome.downloads.onCreated.addListener(handleDownloadCreated);
chrome.downloads.onChanged.addListener(handleDownloadChanged);
chrome.contextMenus.onClicked.addListener(handleContextMenuClick);
chrome.alarms.onAlarm.addListener(handleAlarm);
chrome.runtime.onMessage.addListener(handleRuntimeMessage);

// ---------------------------------------------------------------------------
// Storage helpers (no global state across SW restarts)
// ---------------------------------------------------------------------------

async function getSettings() {
  const stored = await chrome.storage.local.get('settings');
  return {
    ...DEFAULT_SETTINGS,
    ...(stored.settings || {})
  };
}

async function saveSettings(partial) {
  const current = await getSettings();
  const next = { ...current, ...partial };
  await chrome.storage.local.set({ settings: next });
  await syncBadgeForEnabledState(next.enabled);
  return next;
}

async function getSessionState() {
  const data = await chrome.storage.session.get({
    handledIds: [],
    pendingCreatedIds: [],
    tempBypassUntil: 0
  });
  return data;
}

async function tryClaimDownloadId(downloadId) {
  const { handledIds = [] } = await chrome.storage.session.get({ handledIds: [] });
  if (handledIds.includes(downloadId)) {
    return false;
  }
  const updated = [...handledIds, downloadId].slice(-MAX_SESSION_IDS);
  await chrome.storage.session.set({ handledIds: updated });
  return true;
}

async function recordRecentHandoff(entry) {
  const { recentHandoffs = [] } = await chrome.storage.local.get({ recentHandoffs: [] });
  const next = [entry, ...recentHandoffs].slice(0, MAX_RECENT_HISTORY);
  await chrome.storage.local.set({ recentHandoffs: next });
}

// ---------------------------------------------------------------------------
// Lifecycle & Context Menus
// ---------------------------------------------------------------------------

async function handleInstalled(details) {
  if (details.reason === 'install') {
    await chrome.storage.local.set({ settings: DEFAULT_SETTINGS, recentHandoffs: [] });
  } else {
    const merged = await getSettings();
    await chrome.storage.local.set({ settings: merged });
  }
  await rebuildContextMenus();
  const settings = await getSettings();
  await syncBadgeForEnabledState(settings.enabled);
}

async function handleStartup() {
  await rebuildContextMenus();
  const settings = await getSettings();
  await syncBadgeForEnabledState(settings.enabled);
}

async function rebuildContextMenus() {
  try {
    await chrome.contextMenus.removeAll();
    chrome.contextMenus.create({
      id: MENU_DOWNLOAD_LINK,
      title: '使用 Baixar 高速下载链接',
      contexts: ['link']
    });
    chrome.contextMenus.create({
      id: MENU_DOWNLOAD_MEDIA,
      title: '使用 Baixar 下载此媒体文件',
      contexts: ['image', 'video', 'audio']
    });
    chrome.contextMenus.create({
      id: MENU_DOWNLOAD_SELECTION,
      title: '使用 Baixar 下载选中的链接',
      contexts: ['selection']
    });
  } catch (err) {
    console.warn('[Baixar] Context menu init warning:', err);
  }
}

async function syncBadgeForEnabledState(enabled) {
  if (!enabled) {
    await chrome.action.setBadgeText({ text: 'OFF' });
    await chrome.action.setBadgeBackgroundColor({ color: '#6E737D' });
  } else {
    await chrome.action.setBadgeText({ text: '' });
  }
}

async function flashBadge(text, color) {
  await chrome.action.setBadgeText({ text });
  await chrome.action.setBadgeBackgroundColor({ color });
  await chrome.alarms.create(ALARM_CLEAR_BADGE, { delayInMinutes: 0.5 });
}

async function handleAlarm(alarm) {
  if (alarm.name === ALARM_CLEAR_BADGE) {
    const settings = await getSettings();
    await syncBadgeForEnabledState(settings.enabled);
  }
}

// ---------------------------------------------------------------------------
// Download Interception Pipeline
// ---------------------------------------------------------------------------

function claimInFlightSync(downloadId) {
  if (inFlightDownloadIds.has(downloadId)) {
    return false;
  }
  if (inFlightDownloadIds.size >= MAX_SESSION_IDS) {
    const oldest = inFlightDownloadIds.values().next().value;
    inFlightDownloadIds.delete(oldest);
  }
  inFlightDownloadIds.add(downloadId);
  return true;
}

function handleDeterminingFilename(item, suggest) {
  // Claim synchronously before the very first async gap so `onChanged` never double-intercepts.
  if (item && typeof item.id === 'number') {
    claimInFlightSync(item.id);
  }
  (async () => {
    try {
      await interceptDownloadItem(item, suggest, true);
    } catch (err) {
      console.error('[Baixar] onDeterminingFilename error:', err);
      try {
        suggest();
      } catch {
        // suggest may already have been invoked
      }
    }
  })();
  // Return true synchronously so `suggest()` stays valid across async RPC checks.
  return true;
}

async function handleDownloadCreated(item) {
  if (!item || item.state !== 'in_progress') {
    return;
  }
  const { pendingCreatedIds = [] } = await chrome.storage.session.get({ pendingCreatedIds: [] });
  if (!pendingCreatedIds.includes(item.id)) {
    const next = [...pendingCreatedIds, item.id].slice(-MAX_SESSION_IDS);
    await chrome.storage.session.set({ pendingCreatedIds: next });
  }
}

async function handleDownloadChanged(delta) {
  if (!delta || !delta.filename || !delta.filename.current) {
    return;
  }
  if (inFlightDownloadIds.has(delta.id)) {
    return;
  }
  const { handledIds = [], pendingCreatedIds = [] } = await getSessionState();
  if (handledIds.includes(delta.id) || !pendingCreatedIds.includes(delta.id)) {
    return;
  }
  if (!claimInFlightSync(delta.id)) {
    return;
  }
  const items = await chrome.downloads.search({ id: delta.id });
  const item = items[0];
  if (!item || item.state !== 'in_progress') {
    return;
  }
  await interceptDownloadItem(item, null, true);
}

async function interceptDownloadItem(item, suggest, alreadyClaimedSync = false) {
  const releaseToBrowser = () => {
    if (typeof suggest === 'function') {
      try {
        suggest();
      } catch {
        // already finalized
      }
    }
  };

  if (!item || item.byExtensionId === chrome.runtime.id) {
    releaseToBrowser();
    return;
  }

  if (!alreadyClaimedSync && !claimInFlightSync(item.id)) {
    releaseToBrowser();
    return;
  }

  const targetUrl = (item.finalUrl || item.url || '').trim();
  if (!isHttpDownloadUrl(targetUrl)) {
    releaseToBrowser();
    return;
  }

  const [settings, session] = await Promise.all([getSettings(), getSessionState()]);
  if (!settings.enabled) {
    releaseToBrowser();
    return;
  }

  if (session.tempBypassUntil && Date.now() < session.tempBypassUntil) {
    await chrome.storage.session.set({ tempBypassUntil: 0 });
    releaseToBrowser();
    return;
  }

  const filename = extractBasename(item.filename) || extractFilenameFromUrl(targetUrl);
  if (!shouldInterceptItem(item, targetUrl, filename, settings)) {
    releaseToBrowser();
    return;
  }

  const claimed = await tryClaimDownloadId(item.id);
  if (!claimed) {
    releaseToBrowser();
    return;
  }

  // Pause Chrome's download stream while we verify Baixar accepts the handoff.
  const pausedByUs = await safePauseDownload(item.id);

  let referer = (item.referrer || '').trim();
  if (!referer && typeof item.tabId === 'number' && item.tabId >= 0) {
    referer = await getTabUrlSafe(item.tabId);
  }

  const cookie = settings.sendCookies
    ? await collectCookiesForUrls([targetUrl, item.url])
    : '';

  const result = await sendDownloadToBaixar(
    {
      url: targetUrl,
      filename: filename || undefined,
      referer: referer || undefined,
      cookie: cookie || undefined,
      user_agent: navigator.userAgent,
      source: 'chrome-intercept'
    },
    settings
  );

  if (result.ok) {
    releaseToBrowser();
    await cancelAndEraseChromeDownload(item.id);
    await recordRecentHandoff({
      url: targetUrl,
      filename: filename || targetUrl,
      size: getKnownItemSize(item),
      timestamp: Date.now(),
      source: 'intercept'
    });
    await flashBadge('✓', '#149E61');
    if (settings.notifyOnHandoff) {
      await showExtensionNotification(
        'Baixar 已接管下载',
        filename || targetUrl
      );
    }
    return;
  }

  // Baixar is offline or returned an error: fall back cleanly without losing the file.
  if (settings.fallbackToBrowser) {
    releaseToBrowser();
    if (pausedByUs) {
      await safeResumeDownload(item.id);
    }
    await flashBadge('!', '#D97706');
  } else {
    releaseToBrowser();
    await cancelAndEraseChromeDownload(item.id);
    await flashBadge('ERR', '#DC2626');
    await showExtensionNotification(
      'Baixar 未运行，下载已取消',
      result.error || '请先启动 Baixar 桌面客户端，或在插件设置中开启“离线自动回退浏览器下载”。'
    );
  }
}

function isHttpDownloadUrl(rawUrl) {
  try {
    const parsed = new URL(rawUrl);
    return parsed.protocol === 'http:' || parsed.protocol === 'https:';
  } catch {
    return false;
  }
}

function isSupportedManualOrMenuUrl(rawUrl) {
  if (!rawUrl) return false;
  const trimmed = rawUrl.trim();
  if (/^magnet:\?/i.test(trimmed)) return true;
  return isHttpDownloadUrl(trimmed);
}

function getKnownItemSize(item) {
  if (typeof item.totalBytes === 'number' && item.totalBytes > 0) {
    return item.totalBytes;
  }
  if (typeof item.fileSize === 'number' && item.fileSize > 0) {
    return item.fileSize;
  }
  return 0;
}

function shouldInterceptItem(item, targetUrl, filename, settings) {
  // 1. Check domain bypass list against download URL, original URL, and referrer.
  const bypassList = Array.isArray(settings.bypassDomains) ? settings.bypassDomains : [];
  if (bypassList.length > 0) {
    const candidates = [targetUrl, item.url, item.referrer].filter(Boolean);
    for (const candidate of candidates) {
      const host = extractHostname(candidate);
      if (host && isDomainMatched(host, bypassList)) {
        return false;
      }
    }
  }

  // 2. Check excluded extensions.
  const ext = extractExtension(filename);
  const excluded = (settings.excludedExtensions || [])
    .map((e) => String(e).trim().replace(/^\./, '').toLowerCase())
    .filter(Boolean);
  if (ext && excluded.includes(ext)) {
    return false;
  }

  // 3. Check minimum file size threshold (when Content-Length is known).
  const minBytes = Math.max(0, Number(settings.minSizeKB) || 0) * 1024;
  const knownSize = getKnownItemSize(item);
  if (minBytes > 0 && knownSize > 0 && knownSize < minBytes) {
    return false;
  }

  return true;
}

function extractHostname(rawUrl) {
  try {
    return new URL(rawUrl).hostname.toLowerCase();
  } catch {
    return '';
  }
}

function isDomainMatched(hostname, patterns) {
  const cleanHost = hostname.toLowerCase();
  for (const raw of patterns) {
    const pat = String(raw || '').trim().toLowerCase().replace(/^\*\./, '');
    if (!pat) continue;
    if (cleanHost === pat || cleanHost.endsWith(`.${pat}`)) {
      return true;
    }
  }
  return false;
}

function extractBasename(rawPath) {
  if (!rawPath) return '';
  const parts = String(rawPath).trim().split(/[/\\]/);
  return (parts[parts.length - 1] || '').trim();
}

function extractFilenameFromUrl(rawUrl) {
  try {
    const u = new URL(rawUrl);
    const seg = u.pathname.split('/').filter(Boolean).pop() || '';
    return decodeURIComponent(seg).trim();
  } catch {
    return '';
  }
}

function extractExtension(filename) {
  if (!filename) return '';
  const lower = filename.toLowerCase();
  if (lower.endsWith('.user.js')) return 'user.js';
  const dot = lower.lastIndexOf('.');
  if (dot <= 0 || dot === lower.length - 1) return '';
  return lower.slice(dot + 1);
}

async function safePauseDownload(downloadId) {
  try {
    await chrome.downloads.pause(downloadId);
    return true;
  } catch {
    return false;
  }
}

async function safeResumeDownload(downloadId) {
  try {
    await chrome.downloads.resume(downloadId);
  } catch {
    // ignore if already completed or cancelled
  }
}

async function cancelAndEraseChromeDownload(downloadId) {
  try {
    await chrome.downloads.cancel(downloadId);
  } catch {
    // ignore if already cancelled
  }
  try {
    await chrome.downloads.erase({ id: downloadId });
  } catch {
    // ignore erase race
  }
}

async function getTabUrlSafe(tabId) {
  try {
    const tab = await chrome.tabs.get(tabId);
    return isHttpDownloadUrl(tab?.url || '') ? tab.url : '';
  } catch {
    return '';
  }
}

async function collectCookiesForUrls(urls) {
  const uniqueUrls = [...new Set(urls.filter((u) => isHttpDownloadUrl(u || '')))];
  const seen = new Map();
  for (const url of uniqueUrls) {
    try {
      const list = await chrome.cookies.getAll({ url });
      for (const c of list) {
        if (c && c.name && !seen.has(c.name)) {
          seen.set(c.name, `${c.name}=${c.value}`);
        }
      }
    } catch {
      // ignore restricted cookie store errors
    }
  }
  return [...seen.values()].join('; ');
}

// ---------------------------------------------------------------------------
// Baixar Localhost RPC Client (`http://127.0.0.1:<port>`)
// ---------------------------------------------------------------------------

function buildRpcHeaders(settings) {
  const headers = {
    'Content-Type': 'application/json',
    'X-Baixar-Client': 'baixar-chrome-extension'
  };
  const token = String(settings.token || '').trim();
  if (token) {
    headers['X-Baixar-Token'] = token;
  }
  return headers;
}

async function safeReadJson(response) {
  try {
    return await response.json();
  } catch {
    return {};
  }
}

async function queryBaixarStatus(customSettings) {
  const settings = customSettings || (await getSettings());
  const port = Number(settings.port) || 21300;
  try {
    const response = await fetch(`http://127.0.0.1:${port}/api/v1/status`, {
      method: 'GET',
      headers: buildRpcHeaders(settings),
      signal: AbortSignal.timeout(1500)
    });
    const data = await safeReadJson(response);
    if (response.status === 401) {
      return {
        online: true,
        authorized: false,
        version: data.version || '',
        error: '接口校验密钥不匹配，请在扩展设置中填入与 Baixar 一致的密钥'
      };
    }
    if (!response.ok || !data.ok) {
      return {
        online: false,
        authorized: false,
        error: data.error || `HTTP ${response.status}`
      };
    }
    return {
      online: true,
      authorized: true,
      ...data
    };
  } catch {
    return {
      online: false,
      authorized: false,
      error: `无法连接 127.0.0.1:${port}，请确认 Baixar 已启动并开启“本地浏览器接管服务”`
    };
  }
}

async function sendDownloadToBaixar(payload, customSettings) {
  const settings = customSettings || (await getSettings());
  const port = Number(settings.port) || 21300;
  try {
    const response = await fetch(`http://127.0.0.1:${port}/api/v1/downloads`, {
      method: 'POST',
      headers: buildRpcHeaders(settings),
      body: JSON.stringify(payload),
      signal: AbortSignal.timeout(RPC_TIMEOUT_MS)
    });
    const data = await safeReadJson(response);
    if (!response.ok || !data.ok) {
      return {
        ok: false,
        status: response.status,
        error:
          response.status === 401
            ? '接口校验密钥错误（401 Unauthorized）'
            : data.error || `HTTP ${response.status}`
      };
    }
    return {
      ok: true,
      taskIds: data.task_ids || []
    };
  } catch {
    return {
      ok: false,
      error: `无法连接到 Baixar (127.0.0.1:${port})`
    };
  }
}

async function handoffDirectUrl(rawUrl, referer, source, tabId) {
  const url = String(rawUrl || '').trim();
  if (!isSupportedManualOrMenuUrl(url)) {
    return { ok: false, error: '仅支持 HTTP / HTTPS 或 Magnet 磁力链接' };
  }
  const settings = await getSettings();
  const isHttp = isHttpDownloadUrl(url);
  const cookie =
    isHttp && settings.sendCookies ? await collectCookiesForUrls([url, referer]) : '';
  const filename = isHttp ? extractFilenameFromUrl(url) : '';

  const res = await sendDownloadToBaixar(
    {
      url,
      filename: filename || undefined,
      referer: isHttp && referer ? referer : undefined,
      cookie: cookie || undefined,
      user_agent: isHttp ? navigator.userAgent : undefined,
      source: source || 'manual'
    },
    settings
  );

  if (res.ok) {
    const label = filename || (url.startsWith('magnet:') ? 'Magnet 磁力任务' : url);
    await recordRecentHandoff({
      url,
      filename: label,
      size: 0,
      timestamp: Date.now(),
      source: source || 'manual'
    });
    await flashBadge('✓', '#149E61');
    if (typeof tabId === 'number' && tabId >= 0) {
      await notifyTabToast(tabId, `已发送至 Baixar: ${label}`, false);
    } else if (settings.notifyOnHandoff) {
      await showExtensionNotification('已发送至 Baixar', label);
    }
  } else {
    await flashBadge('!', '#DC2626');
    if (typeof tabId === 'number' && tabId >= 0) {
      await notifyTabToast(tabId, res.error || 'Baixar 未运行', true);
    } else {
      await showExtensionNotification('发送至 Baixar 失败', res.error || '请确认 Baixar 已启动');
    }
  }
  return res;
}

// ---------------------------------------------------------------------------
// Context Menu & Runtime Messaging
// ---------------------------------------------------------------------------

async function handleContextMenuClick(info, tab) {
  const tabId = typeof tab?.id === 'number' ? tab.id : undefined;
  const referer = isHttpDownloadUrl(info.pageUrl || tab?.url || '')
    ? info.pageUrl || tab?.url
    : '';

  if (info.menuItemId === MENU_DOWNLOAD_LINK && info.linkUrl) {
    await handoffDirectUrl(info.linkUrl, referer, 'context-menu', tabId);
    return;
  }

  if (info.menuItemId === MENU_DOWNLOAD_MEDIA && info.srcUrl) {
    await handoffDirectUrl(info.srcUrl, referer, 'context-media', tabId);
    return;
  }

  if (info.menuItemId === MENU_DOWNLOAD_SELECTION && info.selectionText) {
    const candidates = extractUrlsFromText(info.selectionText);
    if (candidates.length === 0) {
      if (tabId !== undefined) {
        await notifyTabToast(tabId, '未在选中文本中识别到 HTTP/HTTPS 或 Magnet 链接', true);
      } else {
        await showExtensionNotification('未识别到下载链接', '请选中包含 http(s):// 或 magnet:? 的文本');
      }
      return;
    }
    let accepted = 0;
    for (const candidate of candidates) {
      const r = await handoffDirectUrl(candidate, referer, 'context-selection', undefined);
      if (r.ok) accepted += 1;
    }
    if (tabId !== undefined) {
      await notifyTabToast(
        tabId,
        accepted > 0 ? `已批量发送 ${accepted} 个链接至 Baixar` : '连接 Baixar 失败，请确认客户端已启动',
        accepted === 0
      );
    }
  }
}

function extractUrlsFromText(text) {
  const matches = String(text || '').match(/(?:https?:\/\/|magnet:\?)[^\s"'<>]+/gi) || [];
  return [...new Set(matches.map((u) => u.trim()).filter(isSupportedManualOrMenuUrl))].slice(0, 20);
}

async function notifyTabToast(tabId, message, isError) {
  try {
    await chrome.tabs.sendMessage(tabId, {
      type: 'SHOW_PAGE_TOAST',
      message,
      isError: Boolean(isError)
    });
  } catch {
    await showExtensionNotification(isError ? 'Baixar 提示' : 'Baixar 已接管', message);
  }
}

async function showExtensionNotification(title, message) {
  try {
    await chrome.notifications.create({
      type: 'basic',
      iconUrl: chrome.runtime.getURL('icons/icon-128.png'),
      title,
      message: String(message || '').slice(0, 220)
    });
  } catch (err) {
    console.warn('[Baixar] Notification warning:', err);
  }
}

function handleRuntimeMessage(message, sender, sendResponse) {
  (async () => {
    try {
      switch (message?.type) {
        case 'GET_DASHBOARD_STATE': {
          const [settings, status, historyObj] = await Promise.all([
            getSettings(),
            queryBaixarStatus(),
            chrome.storage.local.get({ recentHandoffs: [] })
          ]);
          sendResponse({
            ok: true,
            settings,
            status,
            recentHandoffs: historyObj.recentHandoffs || []
          });
          break;
        }
        case 'UPDATE_SETTINGS': {
          const updated = await saveSettings(message.settings || {});
          const status = await queryBaixarStatus(updated);
          sendResponse({ ok: true, settings: updated, status });
          break;
        }
        case 'TEST_CONNECTION': {
          const candidate = {
            ...(await getSettings()),
            ...(message.settings || {})
          };
          const status = await queryBaixarStatus(candidate);
          sendResponse({ ok: true, status });
          break;
        }
        case 'TOGGLE_SITE_BYPASS': {
          const host = String(message.hostname || '').trim().toLowerCase();
          const settings = await getSettings();
          if (!host) {
            sendResponse({ ok: false, error: '无效站点域名' });
            break;
          }
          const list = new Set(
            (settings.bypassDomains || []).map((d) => String(d).trim().toLowerCase()).filter(Boolean)
          );
          let bypassed;
          if (list.has(host)) {
            list.delete(host);
            bypassed = false;
          } else {
            list.add(host);
            bypassed = true;
          }
          const updated = await saveSettings({ bypassDomains: [...list] });
          sendResponse({ ok: true, bypassed, settings: updated });
          break;
        }
        case 'HANDOFF_URL': {
          const tabId = typeof sender?.tab?.id === 'number' ? sender.tab.id : undefined;
          const res = await handoffDirectUrl(
            message.url,
            message.referer || sender?.tab?.url || '',
            message.source || 'manual',
            tabId
          );
          sendResponse(res);
          break;
        }
        case 'CLEAR_HISTORY': {
          const settings = await getSettings();
          const port = Number(settings.port) || 21300;
          await chrome.storage.local.set({ recentHandoffs: [] });
          try {
            await fetch(`http://127.0.0.1:${port}/api/v1/clear-stopped`, {
              method: 'POST',
              headers: buildRpcHeaders(settings),
              signal: AbortSignal.timeout(1500)
            });
          } catch {
            // Baixar may be offline; local extension history was already cleared
          }
          sendResponse({ ok: true });
          break;
        }
        case 'ACTIVATE_TEMP_BYPASS': {
          const duration = Math.min(10000, Math.max(1000, Number(message.durationMs) || 3500));
          await chrome.storage.session.set({ tempBypassUntil: Date.now() + duration });
          sendResponse({ ok: true });
          break;
        }
        default:
          sendResponse({ ok: false, error: 'unknown_message_type' });
      }
    } catch (err) {
      sendResponse({ ok: false, error: String(err?.message || err) });
    }
  })();
  return true;
}
