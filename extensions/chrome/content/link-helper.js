/**
 * Baixar Download Helper — Lightweight Content Script (`document_start`).
 *
 * 1. Holding `Alt` (`Option` on macOS) while clicking a download link temporarily bypasses
 *    Baixar interception so Chrome downloads that single link natively.
 * 2. Clicking `<a href="magnet:?...">` links forwards the Magnet URI directly to Baixar without
 *    triggering Chrome's external protocol chooser dialog (unless `Alt` is held or site is bypassed).
 * 3. Renders an isolated Shadow-DOM Liquid Glass feedback toast on context-menu or magnet handoff.
 */

(() => {
  let cachedConfig = {
    enabled: true,
    interceptMagnets: true,
    bypassDomains: []
  };

  async function syncConfig() {
    try {
      const { settings } = await chrome.storage.local.get('settings');
      if (settings) {
        cachedConfig = {
          enabled: settings.enabled !== false,
          interceptMagnets: settings.interceptMagnets !== false,
          bypassDomains: Array.isArray(settings.bypassDomains) ? settings.bypassDomains : []
        };
      }
    } catch {
      // Extension context invalidated during reload
    }
  }

  syncConfig();

  chrome.storage.onChanged.addListener((changes, areaName) => {
    if (areaName === 'local' && changes.settings?.newValue) {
      const s = changes.settings.newValue;
      cachedConfig = {
        enabled: s.enabled !== false,
        interceptMagnets: s.interceptMagnets !== false,
        bypassDomains: Array.isArray(s.bypassDomains) ? s.bypassDomains : []
      };
    }
  });

  function isCurrentHostBypassed() {
    const host = (location.hostname || '').toLowerCase();
    if (!host) return false;
    for (const raw of cachedConfig.bypassDomains) {
      const pat = String(raw || '').trim().toLowerCase().replace(/^\*\./, '');
      if (!pat) continue;
      if (host === pat || host.endsWith(`.${pat}`)) {
        return true;
      }
    }
    return false;
  }

  window.addEventListener(
    'click',
    (event) => {
      if (event.button !== 0 || event.defaultPrevented) return;
      const anchor =
        event.target instanceof Element ? event.target.closest('a[href]') : null;
      if (!anchor) return;

      const href = (anchor.getAttribute('href') || '').trim();
      if (!href) return;

      // Power-user shortcut: Alt / Option + Click bypasses Baixar for 4 seconds.
      if (event.altKey) {
        try {
          chrome.runtime.sendMessage({
            type: 'ACTIVATE_TEMP_BYPASS',
            durationMs: 4000
          });
        } catch {
          // ignore if SW reloading
        }
        return;
      }

      if (event.metaKey || event.ctrlKey || event.shiftKey) return;

      if (
        /^magnet:\?/i.test(href) &&
        cachedConfig.enabled &&
        cachedConfig.interceptMagnets &&
        !isCurrentHostBypassed()
      ) {
        event.preventDefault();
        event.stopPropagation();
        (async () => {
          try {
            await chrome.runtime.sendMessage({
              type: 'HANDOFF_URL',
              url: href,
              referer: location.href,
              source: 'magnet-click'
            });
          } catch {
            renderPageToast('Baixar 扩展已更新，请刷新当前页面重试', true);
          }
        })();
      }
    },
    true
  );

  chrome.runtime.onMessage.addListener((message, _sender, sendResponse) => {
    if (message?.type === 'SHOW_PAGE_TOAST') {
      renderPageToast(String(message.message || ''), Boolean(message.isError));
      sendResponse({ ok: true });
    }
  });

  let toastHost = null;
  let hideTimer = null;

  function renderPageToast(text, isError) {
    requestAnimationFrame(() => {
      const rootParent = document.body || document.documentElement;
      if (!rootParent) return;

      if (!toastHost || !toastHost.isConnected) {
        toastHost = document.createElement('div');
        toastHost.setAttribute('data-baixar-toast', 'true');
        const shadow = toastHost.attachShadow({ mode: 'open' });
        const style = document.createElement('style');
        style.textContent = `
          :host {
            all: initial;
            position: fixed;
            inset-block-end: 20px;
            inset-inline-end: 20px;
            z-index: 2147483647;
            pointer-events: none;
            font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", system-ui, sans-serif;
          }
          .pill {
            display: flex;
            align-items: center;
            gap: 8px;
            max-width: 340px;
            padding: 9px 13px;
            border-radius: 6px;
            background: #0F172A;
            border: 1px solid #1E293B;
            color: #F8FAFC;
            font-size: 12.5px;
            line-height: 1.4;
            opacity: 0;
            transform: translateY(6px);
            transition: opacity 150ms ease, transform 150ms ease;
          }
          .pill[data-visible="true"] {
            opacity: 1;
            transform: translateY(0);
          }
          .dot {
            flex: none;
            width: 8px;
            height: 8px;
            border-radius: 999px;
            background: #22C55E;
          }
          .pill[data-error="true"] .dot {
            background: #EF4444;
          }
          .msg {
            overflow: hidden;
            text-overflow: ellipsis;
            white-space: nowrap;
          }
        `;
        const pill = document.createElement('div');
        pill.className = 'pill';
        const dot = document.createElement('span');
        dot.className = 'dot';
        const msg = document.createElement('span');
        msg.className = 'msg';
        pill.append(dot, msg);
        shadow.append(style, pill);
        rootParent.appendChild(toastHost);
      }

      const pill = toastHost.shadowRoot.querySelector('.pill');
      const msg = toastHost.shadowRoot.querySelector('.msg');
      pill.dataset.error = isError ? 'true' : 'false';
      msg.textContent = text;
      pill.dataset.visible = 'true';

      if (hideTimer) clearTimeout(hideTimer);
      hideTimer = setTimeout(() => {
        if (pill) pill.dataset.visible = 'false';
      }, 2800);
    });
  }
})();
