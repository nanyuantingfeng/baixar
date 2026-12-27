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

const form = document.getElementById('settings-form');
const portInput = document.getElementById('port');
const tokenInput = document.getElementById('token');
const enabledInput = document.getElementById('enabled');
const sendCookiesInput = document.getElementById('sendCookies');
const fallbackInput = document.getElementById('fallbackToBrowser');
const magnetsInput = document.getElementById('interceptMagnets');
const notifyInput = document.getElementById('notifyOnHandoff');
const minSizeInput = document.getElementById('minSizeKB');
const excludedExtInput = document.getElementById('excludedExtensions');
const bypassDomainsInput = document.getElementById('bypassDomains');
const testBtn = document.getElementById('test-btn');
const testStatus = document.getElementById('test-status');
const resetBtn = document.getElementById('reset-btn');
const saveBtn = document.getElementById('save-btn');
const saveStatus = document.getElementById('save-status');

function populateForm(settings) {
  portInput.value = String(settings.port ?? DEFAULT_SETTINGS.port);
  tokenInput.value = String(settings.token ?? '');
  enabledInput.checked = settings.enabled !== false;
  sendCookiesInput.checked = settings.sendCookies !== false;
  fallbackInput.checked = settings.fallbackToBrowser !== false;
  magnetsInput.checked = settings.interceptMagnets !== false;
  notifyInput.checked = Boolean(settings.notifyOnHandoff);
  minSizeInput.value = String(Math.max(0, Number(settings.minSizeKB) || 0));
  excludedExtInput.value = (settings.excludedExtensions || []).join(', ');
  bypassDomainsInput.value = (settings.bypassDomains || []).join('\n');
}

function validatePortField() {
  const num = Number(portInput.value.trim());
  if (!Number.isInteger(num) || num < 1024 || num > 65535) {
    portInput.setCustomValidity('请输入 1024 到 65535 之间的有效端口号');
    portInput.setAttribute('aria-invalid', 'true');
    return false;
  }
  portInput.setCustomValidity('');
  portInput.removeAttribute('aria-invalid');
  return true;
}

function validateSizeField() {
  const raw = minSizeInput.value.trim();
  const num = Number(raw);
  if (raw === '' || !Number.isInteger(num) || num < 0) {
    minSizeInput.setCustomValidity('请输入大于或等于 0 的整数（单位 KB）');
    minSizeInput.setAttribute('aria-invalid', 'true');
    return false;
  }
  minSizeInput.setCustomValidity('');
  minSizeInput.removeAttribute('aria-invalid');
  return true;
}

function readFormSettings() {
  return {
    enabled: enabledInput.checked,
    port: Number(portInput.value.trim()) || 21300,
    token: tokenInput.value.trim(),
    minSizeKB: Math.max(0, Number(minSizeInput.value.trim()) || 0),
    sendCookies: sendCookiesInput.checked,
    fallbackToBrowser: fallbackInput.checked,
    interceptMagnets: magnetsInput.checked,
    notifyOnHandoff: notifyInput.checked,
    excludedExtensions: excludedExtInput.value
      .split(',')
      .map((s) => s.trim().replace(/^\./, '').toLowerCase())
      .filter(Boolean),
    bypassDomains: bypassDomainsInput.value
      .split('\n')
      .map((s) => s.trim().toLowerCase())
      .filter(Boolean)
  };
}

portInput.addEventListener('input', () => {
  portInput.setCustomValidity('');
  portInput.removeAttribute('aria-invalid');
});
portInput.addEventListener('blur', validatePortField);

minSizeInput.addEventListener('input', () => {
  minSizeInput.setCustomValidity('');
  minSizeInput.removeAttribute('aria-invalid');
});
minSizeInput.addEventListener('blur', validateSizeField);

testBtn.addEventListener('click', async () => {
  if (!validatePortField()) {
    portInput.reportValidity();
    portInput.focus();
    return;
  }
  testBtn.disabled = true;
  testStatus.dataset.state = '';
  testStatus.textContent = '正在检测连接…';
  try {
    const resp = await chrome.runtime.sendMessage({
      type: 'TEST_CONNECTION',
      settings: readFormSettings()
    });
    const status = resp?.status;
    if (status?.online && status?.authorized) {
      testStatus.dataset.state = 'ok';
      testStatus.textContent = `连接成功 · Baixar v${status.version || ''}（默认目录: ${status.default_save_dir || ''}）`;
    } else {
      testStatus.dataset.state = 'err';
      testStatus.textContent = status?.error || '连接失败';
    }
  } finally {
    testBtn.disabled = false;
  }
});

form.addEventListener('submit', async (event) => {
  event.preventDefault();
  if (!validatePortField()) {
    portInput.reportValidity();
    portInput.focus();
    return;
  }
  if (!validateSizeField()) {
    minSizeInput.reportValidity();
    minSizeInput.focus();
    return;
  }

  saveBtn.disabled = true;
  try {
    const resp = await chrome.runtime.sendMessage({
      type: 'UPDATE_SETTINGS',
      settings: readFormSettings()
    });
    if (resp?.ok) {
      saveStatus.dataset.state = 'ok';
      saveStatus.textContent = resp.status?.online && resp.status?.authorized
        ? '设置已保存，已连接 Baixar'
        : '设置已保存（当前未检测到运行中的 Baixar）';
    } else {
      saveStatus.dataset.state = 'err';
      saveStatus.textContent = resp?.error || '保存失败';
    }
  } finally {
    saveBtn.disabled = false;
  }
});

resetBtn.addEventListener('click', async () => {
  populateForm(DEFAULT_SETTINGS);
  const resp = await chrome.runtime.sendMessage({
    type: 'UPDATE_SETTINGS',
    settings: DEFAULT_SETTINGS
  });
  if (resp?.ok) {
    saveStatus.dataset.state = 'ok';
    saveStatus.textContent = '已恢复默认设置';
  }
});

document.addEventListener('DOMContentLoaded', async () => {
  const resp = await chrome.runtime.sendMessage({ type: 'GET_DASHBOARD_STATE' });
  if (resp?.ok) {
    populateForm(resp.settings);
  } else {
    populateForm(DEFAULT_SETTINGS);
  }
});
