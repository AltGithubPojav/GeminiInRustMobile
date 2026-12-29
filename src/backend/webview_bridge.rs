//! Başsız / köprülü `WebView2` arka uç denetleyicisi ve JS-to-Rust IPC katmanı.
//!
//! - `%LOCALAPPDATA%\gemini-desktop\webview2` profili içinde Google kimlik ve çerezlerini
//!   kesintisiz korur; gizli modda 1280×860 masaüstü düzeninde çalışarak sol menüdeki tüm
//!   sohbet geçmişinin, sabitlenenlerin, profil fotoğrafının, abonelik planının ve canlı
//!   modellerin tam olarak hidrate olmasını sağlar.
//! - Geçmiş bir sohbete tıklandığında o sohbeti canlı açıp tüm kullanıcı/Gemini turlarını
//!   Markdown + görselleriyle birlikte yerel arayüze eksiksiz aktarır.
//! - Çıkışta `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` + `ICoreWebView2Controller::Close()` ile
//!   sıfır yetim `msedgewebview2.exe` süreci bırakır.

use crate::backend::session::{
    is_valid_model_label, sanitize_live_models, CookieVault, LiveModelOption, SessionCookie,
    SubscriptionTier, ThinkingLevel, UserProfile,
};
use crate::utils::privacy::{scrub, scrub_url, SensitiveString};
use crossbeam_channel::{unbounded, Receiver, Sender};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

const GEMINI_HOME_URL: &str = "https://gemini.google.com/app";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeStatus {
    Starting,
    Connecting,
    AuthRequired,
    Authenticated,
    Unavailable(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UploadAttachmentPayload {
    pub filename: String,
    pub mime_type: String,
    pub base64_data: String,
}

/// WebView2 oturumundan çekilen tek bir sohbet özeti (başlık, ID ve sabitlenme durumu).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteConversationItem {
    pub remote_id: String,
    pub title: String,
    pub pinned: bool,
}

/// Geçmiş sohbet yüklenirken aktarılan tek bir kullanıcı veya Gemini mesaj turu.
#[derive(Debug, Clone)]
pub struct RemoteConversationTurn {
    pub is_user: bool,
    pub markdown: String,
    pub image_urls: Vec<(String, String)>,
}

/// Native Rust UI veya medya motorundan WebView2 STA iş parçacığına giden komutlar.
#[derive(Debug)]
pub enum BridgeCommand {
    SendPrompt {
        turn_id: u64,
        is_new_chat: bool,
        expected_remote_id: Option<String>,
        prompt: String,
        attachments: Vec<UploadAttachmentPayload>,
    },
    StopGeneration,
    NewChat,
    SelectConversation {
        request_id: u64,
        remote_id: String,
        force_navigate: bool,
    },
    LoadMoreConversations {
        request_id: u64,
    },
    DeleteConversation {
        remote_id: String,
    },
    RefreshModels,
    SelectModel {
        request_id: u64,
        model_name: String,
    },
    SelectThinkingLevel {
        request_id: u64,
        level: ThinkingLevel,
    },
    SyncAll,
    FetchMedia {
        request_id: u64,
        url: String,
    },
    SetAuthWindowVisible(bool),
    ReloadSession,
    SignOut,
    Shutdown,
}

/// WebView2 arka ucundan native Rust UI'a asenkron akan olaylar.
#[derive(Debug)]
pub enum BridgeEvent {
    StatusChanged(BridgeStatus),
    /// WebView gerçekten `accounts.google.*` / `consent.google.*` giriş ekranına yönlendi.
    AuthRedirectRequired,
    AuthWindowVisibilityChanged(bool),
    StreamStarted {
        #[allow(dead_code)]
        turn_id: u64,
    },
    StreamSnapshot {
        turn_id: u64,
        markdown: String,
        image_urls: Vec<(String, String)>,
        remote_id: Option<String>,
        remote_title: Option<String>,
    },
    StreamCompleted {
        turn_id: u64,
        final_markdown: Option<String>,
        image_urls: Vec<(String, String)>,
        remote_id: Option<String>,
        remote_title: Option<String>,
    },
    StreamError {
        turn_id: u64,
        reason: String,
    },
    ConversationBound {
        turn_id: u64,
        remote_id: String,
        title: Option<String>,
    },
    ConversationsSynced {
        items: Vec<RemoteConversationItem>,
        has_more: bool,
    },
    ConversationsPageLoaded {
        request_id: u64,
        items: Vec<RemoteConversationItem>,
        added_count: usize,
        has_more: bool,
    },
    ConversationLoaded {
        request_id: u64,
        remote_id: String,
        title: Option<String>,
        turns: Vec<RemoteConversationTurn>,
    },
    ConversationLoadFailed {
        request_id: u64,
        remote_id: String,
        reason: String,
    },
    ConversationDeleteResult {
        remote_id: String,
        succeeded: bool,
        reason: Option<String>,
    },
    ProfileSynced(UserProfile),
    ModelsSynced {
        active_model: String,
        models: Vec<LiveModelOption>,
        thinking_level: Option<ThinkingLevel>,
        thinking_available: bool,
    },
    ModelsSyncFailed {
        reason: String,
        active_model: Option<String>,
    },
    ModelSelectionVerified {
        request_id: u64,
        requested_model: String,
        actual_model: String,
        succeeded: bool,
        models: Vec<LiveModelOption>,
        thinking_level: Option<ThinkingLevel>,
        thinking_available: bool,
        reason: Option<String>,
    },
    ThinkingLevelVerified {
        request_id: u64,
        requested_level: ThinkingLevel,
        actual_level: Option<ThinkingLevel>,
        succeeded: bool,
        reason: Option<String>,
    },
    MediaFetchSuccess {
        request_id: u64,
        bytes: Vec<u8>,
        mime_type: String,
    },
    MediaFetchFailed {
        request_id: u64,
        reason: String,
    },
    CookiesSynced {
        count: usize,
    },
    SignedOut,
}

pub struct WebViewBridge {
    cmd_tx: Sender<BridgeCommand>,
    event_rx: Receiver<BridgeEvent>,
    host_hwnd: Arc<AtomicIsize>,
    worker: Option<JoinHandle<()>>,
}

impl WebViewBridge {
    pub fn start(
        user_data_dir: PathBuf,
        cookie_vault: CookieVault,
        egui_ctx: egui::Context,
    ) -> Self {
        let (cmd_tx, cmd_rx) = unbounded();
        let (event_tx, event_rx) = unbounded();
        let host_hwnd = Arc::new(AtomicIsize::new(0));
        let hwnd_ref = Arc::clone(&host_hwnd);

        let worker = thread::Builder::new()
            .name("webview2-sta-bridge".to_owned())
            .spawn(move || {
                #[cfg(windows)]
                win_impl::run_sta_bridge(
                    user_data_dir,
                    cookie_vault,
                    cmd_rx,
                    event_tx,
                    egui_ctx,
                    hwnd_ref,
                );

                #[cfg(not(windows))]
                {
                    let _ = (user_data_dir, cookie_vault, cmd_rx, hwnd_ref);
                    let _ = event_tx.send(BridgeEvent::StatusChanged(BridgeStatus::Unavailable(
                        "WebView2 yalnızca Windows üzerinde kullanılabilir".to_owned(),
                    )));
                    egui_ctx.request_repaint();
                }
            })
            .ok();

        Self {
            cmd_tx,
            event_rx,
            host_hwnd,
            worker,
        }
    }

    pub fn command_sender(&self) -> BridgeCommandSender {
        BridgeCommandSender {
            cmd_tx: self.cmd_tx.clone(),
            host_hwnd: Arc::clone(&self.host_hwnd),
        }
    }

    pub fn send(&self, cmd: BridgeCommand) {
        let _ = self.cmd_tx.send(cmd);
        wake_host_window(&self.host_hwnd);
    }

    pub fn drain_events(&self) -> Vec<BridgeEvent> {
        let mut out = Vec::new();
        while let Ok(evt) = self.event_rx.try_recv() {
            out.push(evt);
        }
        out
    }

    pub fn shutdown(&mut self) {
        self.send(BridgeCommand::Shutdown);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for WebViewBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Clone)]
pub struct BridgeCommandSender {
    cmd_tx: Sender<BridgeCommand>,
    host_hwnd: Arc<AtomicIsize>,
}

impl BridgeCommandSender {
    pub fn send(&self, cmd: BridgeCommand) -> bool {
        let ok = self.cmd_tx.send(cmd).is_ok();
        if ok {
            wake_host_window(&self.host_hwnd);
        }
        ok
    }
}

#[cfg(windows)]
const WM_APP_BRIDGE_CMD: u32 = 0x8000 + 42;

fn wake_host_window(hwnd_atomic: &AtomicIsize) {
    #[cfg(windows)]
    {
        let raw = hwnd_atomic.load(Ordering::Acquire);
        if raw != 0 {
            use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(raw as *mut core::ffi::c_void)),
                    WM_APP_BRIDGE_CMD,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd_atomic;
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum IncomingWebMessage {
    StreamStarted {
        #[serde(default)]
        turn_id: u64,
    },
    StreamSnapshot {
        #[serde(default)]
        turn_id: u64,
        markdown: String,
        #[serde(default)]
        images: Vec<JsImageRef>,
        #[serde(default)]
        remote_id: Option<String>,
        #[serde(default)]
        remote_title: Option<String>,
    },
    StreamComplete {
        #[serde(default)]
        turn_id: u64,
        markdown: Option<String>,
        #[serde(default)]
        images: Vec<JsImageRef>,
        #[serde(default)]
        remote_id: Option<String>,
        #[serde(default)]
        remote_title: Option<String>,
    },
    StreamError {
        #[serde(default)]
        turn_id: u64,
        reason: String,
    },
    ConversationBound {
        #[serde(default)]
        turn_id: u64,
        remote_id: String,
        #[serde(default)]
        title: Option<String>,
    },
    Conversations {
        items: Vec<JsConversationItem>,
        #[serde(default = "default_true")]
        has_more: bool,
    },
    ConversationsPage {
        #[serde(default)]
        request_id: u64,
        items: Vec<JsConversationItem>,
        #[serde(default)]
        added_count: usize,
        #[serde(default)]
        has_more: bool,
        #[serde(default)]
        diagnostic: Option<String>,
    },
    ConversationLoaded {
        #[serde(default)]
        request_id: u64,
        remote_id: String,
        title: Option<String>,
        turns: Vec<JsTurnItem>,
    },
    ConversationLoadFailed {
        #[serde(default)]
        request_id: u64,
        remote_id: String,
        reason: String,
    },
    ConversationDeleteResult {
        remote_id: String,
        succeeded: bool,
        #[serde(default)]
        reason: Option<String>,
    },
    Profile {
        name: String,
        avatar_url: Option<String>,
        plan: String,
    },
    Models {
        active_model: String,
        items: Vec<JsModelItem>,
        #[serde(default)]
        thinking_level: Option<String>,
        #[serde(default)]
        thinking_available: bool,
    },
    ModelsSyncFailed {
        reason: String,
        #[serde(default)]
        diagnostic: Option<String>,
        #[serde(default)]
        active_model: Option<String>,
    },
    ModelSelectionResult {
        #[serde(default)]
        request_id: u64,
        requested_model: String,
        actual_model: String,
        succeeded: bool,
        #[serde(default)]
        items: Vec<JsModelItem>,
        #[serde(default)]
        thinking_level: Option<String>,
        #[serde(default)]
        thinking_available: bool,
        #[serde(default)]
        reason: Option<String>,
    },
    ThinkingLevelResult {
        #[serde(default)]
        request_id: u64,
        requested_level: String,
        #[serde(default)]
        actual_level: Option<String>,
        succeeded: bool,
        #[serde(default)]
        reason: Option<String>,
    },
    MediaOk {
        request_id: u64,
        mime: String,
        data: String,
    },
    MediaErr {
        request_id: u64,
        reason: String,
    },
    AuthState {
        authenticated: bool,
        #[serde(default)]
        hard_redirect: bool,
        #[serde(default)]
        confirmed_unauth: bool,
    },
}

#[derive(Debug, Deserialize)]
struct JsImageRef {
    #[serde(default)]
    alt: String,
    url: String,
}

#[derive(Debug, Deserialize)]
struct JsConversationItem {
    id: String,
    title: String,
    #[serde(default)]
    pinned: bool,
}

#[derive(Debug, Deserialize)]
struct JsTurnItem {
    is_user: bool,
    markdown: String,
    #[serde(default)]
    images: Vec<JsImageRef>,
}

#[derive(Debug, Deserialize)]
struct JsModelItem {
    id: String,
    short_name: String,
    title: String,
    subtitle: String,
    #[serde(default)]
    selected: bool,
    #[serde(default)]
    locked: bool,
}

/// `gemini.google.com` içine belge oluşturulurken enjekte edilen kapsamlı köprü betiği.
/// - Gerçek Google kimlik/oturum durumunu ayırt eder (misafir sayfa vs oturum açık hesap)
/// - Sol menüdeki tüm sohbetleri (başlık, ID, sabitlenme durumu) canlı olarak çeker
/// - Geçmiş bir sohbete tıklandığında tüm kullanıcı & Gemini mesajlarını Markdown olarak okur
/// - Gerçek kullanıcı adını, yüksek çözünürlüklü Google profil fotoğrafını ve planını (Pro/Ultra/Ücretsiz) çeker
/// - Hesaptaki canlı model listesini ve seçili modeli dinamik olarak okuyup değiştirebilir
const GEMINI_BRIDGE_JS: &str = r#"(function() {
  if (window.__geminiDesktop) return;

  const post = (payload) => {
    try {
      if (window.chrome && window.chrome.webview) {
        window.chrome.webview.postMessage(JSON.stringify(payload));
      }
    } catch (_) {}
  };

  // Yalnızca sayfalama sırasında Gemini'nin gerçekten ağ isteği atıp atmadığını ölçen
  // salt-okunur tamsayı sayacı (istek/yanıt içeriğine veya başlıklara kesinlikle dokunmaz)
  let bridgeNetActivityCount = 0;
  try {
    const origFetch = window.fetch;
    if (typeof origFetch === 'function') {
      window.fetch = function(...args) {
        bridgeNetActivityCount++;
        return origFetch.apply(this, args);
      };
    }
    const origXhrOpen = typeof XMLHttpRequest !== 'undefined' && XMLHttpRequest.prototype && XMLHttpRequest.prototype.open;
    if (typeof origXhrOpen === 'function') {
      XMLHttpRequest.prototype.open = function(...args) {
        bridgeNetActivityCount++;
        return origXhrOpen.apply(this, args);
      };
    }
  } catch (_) {}

  function htmlNodeToMarkdown(node) {
    if (!node) return '';
    if (node.nodeType === Node.TEXT_NODE) {
      return node.textContent || '';
    }
    if (node.nodeType !== Node.ELEMENT_NODE) return '';
    const tag = node.tagName.toLowerCase();

    if (tag === 'script' || tag === 'style' || tag === 'button' || tag === 'svg' || tag === 'mat-icon') {
      return '';
    }
    if (tag === 'br') return '\n';
    if (tag === 'hr') return '\n---\n';

    if (tag === 'pre') {
      const codeEl = node.querySelector('code');
      const rawCode = (codeEl ? codeEl.innerText : node.innerText) || '';
      let lang = '';
      if (codeEl && codeEl.className) {
        const m = codeEl.className.match(/language-([a-zA-Z0-9_+#-]+)/);
        if (m) lang = m[1];
      }
      return '\n```' + lang + '\n' + rawCode.replace(/\n$/, '') + '\n```\n';
    }

    if (tag === 'code') {
      const txt = node.textContent || '';
      return '`' + txt.replace(/`/g, "'") + '`';
    }

    if (tag === 'img') {
      const src = node.currentSrc || node.getAttribute('src') || '';
      const alt = (node.getAttribute('alt') || 'Görsel').replace(/[\[\]]/g, '');
      if (src && !src.startsWith('data:image/svg')) {
        return '\n![' + alt + '](' + src + ')\n';
      }
      return '';
    }

    const inner = Array.from(node.childNodes).map(htmlNodeToMarkdown).join('');

    switch (tag) {
      case 'h1': return '\n# ' + inner.trim() + '\n';
      case 'h2': return '\n## ' + inner.trim() + '\n';
      case 'h3': return '\n### ' + inner.trim() + '\n';
      case 'h4': return '\n#### ' + inner.trim() + '\n';
      case 'strong':
      case 'b': return inner.trim() ? '**' + inner + '**' : '';
      case 'em':
      case 'i': return inner.trim() ? '*' + inner + '*' : '';
      case 'del':
      case 's': return inner.trim() ? '~~' + inner + '~~' : '';
      case 'a': {
        const href = node.getAttribute('href') || '';
        return href ? '[' + (inner.trim() || href) + '](' + href + ')' : inner;
      }
      case 'blockquote':
        return '\n' + inner.trim().split('\n').map(l => '> ' + l).join('\n') + '\n';
      case 'ul': {
        const items = Array.from(node.children)
          .filter(c => c.tagName && c.tagName.toLowerCase() === 'li')
          .map(li => '- ' + htmlNodeToMarkdown(li).trim());
        return '\n' + items.join('\n') + '\n';
      }
      case 'ol': {
        const items = Array.from(node.children)
          .filter(c => c.tagName && c.tagName.toLowerCase() === 'li')
          .map((li, idx) => (idx + 1) + '. ' + htmlNodeToMarkdown(li).trim());
        return '\n' + items.join('\n') + '\n';
      }
      case 'p':
        return '\n' + inner.trim() + '\n';
      default:
        return inner;
    }
  }

  function extractImagesFromElement(root) {
    if (!root) return [];
    const seen = new Set();
    const out = [];
    queryAllDeep('img', root).forEach((img) => {
      const src = img.currentSrc || img.getAttribute('src') || '';
      if (!src || seen.has(src)) return;
      if (src.startsWith('data:image/svg') || (img.naturalWidth > 0 && img.naturalWidth < 28)) return;
      seen.add(src);
      out.push({ alt: img.getAttribute('alt') || 'Gemini görseli', url: src });
    });
    return out;
  }

  function currentRemoteIdFromUrl() {
    try {
      const m = (location.pathname || '').match(/(?:\/u\/\d+)?\/app\/([a-zA-Z0-9_-]{4,})/);
      return m ? m[1] : null;
    } catch (_) {
      return null;
    }
  }

  function findSidebarTitleForRemoteId(remoteId) {
    if (!remoteId) return null;
    try {
      if (Array.isArray(discoveredConversations)) {
        const cached = discoveredConversations.find((item) => item && item.id === remoteId);
        if (cached && cached.title && !isDisallowedConversationTitle(cached.title)) {
          return cached.title;
        }
      }
      const candidates = collectSidebarConversationCandidates();
      for (const el of candidates) {
        if (isDisallowedConversationElement(el)) continue;
        if (extractConversationIdFromElement(el) === remoteId) {
          const t = cleanConversationTitle(el);
          if (t && !isDisallowedConversationTitle(t)) return t;
        }
      }
      const docTitle = (document.title || '').replace(/\s*[-–|]\s*Gemini.*$/i, '').trim();
      if (docTitle && !/^(gemini|google gemini|yeni sohbet|new chat)$/i.test(docTitle) && !isDisallowedConversationTitle(docTitle)) {
        return docTitle;
      }
    } catch (_) {}
    return null;
  }

  function collectResponseContainers() {
    const selectors = [
      'model-response',
      '[data-test-id="model-response"]',
      'response-container',
      '[data-message-author-role="model"]'
    ];
    for (const sel of selectors) {
      const raw = Array.from(document.querySelectorAll(sel));
      if (raw.length > 0) {
        return raw.filter(n => !raw.some(other => other !== n && other.contains(n)));
      }
    }
    const fallback = Array.from(document.querySelectorAll('message-content .markdown, .response-content .markdown'));
    return fallback.filter(n => !fallback.some(other => other !== n && other.contains(n)));
  }

  function isInsideThoughtBlock(node, stopRoot) {
    let cur = node;
    while (cur && cur !== stopRoot) {
      const tag = (cur.tagName || '').toLowerCase();
      const cls = typeof cur.className === 'string' ? cur.className : '';
      const testId = cur.getAttribute ? (cur.getAttribute('data-test-id') || '') : '';
      if (
        tag.includes('thought') ||
        /thought|thinking-process|reasoning-summary/i.test(cls) ||
        /thought|thinking/i.test(testId)
      ) {
        return true;
      }
      cur = cur.parentElement;
    }
    return false;
  }

  function extractResponseMarkdown(container) {
    if (!container) return '';
    // Asıl yanıt .markdown düğümlerini seç; varsa düşünme (thought) özet bloklarını dışla
    const mdNodes = Array.from(
      container.querySelectorAll('message-content .markdown, .model-response-text .markdown, .response-content .markdown, .markdown')
    ).filter(n => !isInsideThoughtBlock(n, container));

    const leafMd = mdNodes.filter(n => !mdNodes.some(other => other !== n && other.contains(n)));
    if (leafMd.length > 0) {
      const combined = leafMd
        .map(el => htmlNodeToMarkdown(el).replace(/\n{3,}/g, '\n\n').trim())
        .filter(Boolean)
        .join('\n\n')
        .trim();
      if (combined.length > 0) return combined;
    }

    const contentNode =
      container.querySelector('message-content, .model-response-text, .response-content') || container;
    return htmlNodeToMarkdown(contentNode).replace(/\n{3,}/g, '\n\n').trim();
  }

  function isGeneratingNow() {
    const stopSelectors = [
      'button[aria-label*="Stop" i]',
      'button[aria-label*="Durdur" i]',
      'button[data-test-id*="stop" i]',
      '.stop-icon',
      'mat-icon[fonticon="stop"]'
    ];
    return stopSelectors.some(sel => {
      const el = document.querySelector(sel);
      if (!el) return false;
      const rect = el.getBoundingClientRect ? el.getBoundingClientRect() : null;
      return !rect || (rect.width > 0 && rect.height > 0);
    });
  }

  // -------------------------------------------------------------------------
  // 0. Shadow DOM + Light DOM Hızlı Tek-Geçişli Tarama ve Saf setTimeout Yardımcıları
  // -------------------------------------------------------------------------
  function sleep(ms) {
    return new Promise((resolve) => setTimeout(resolve, ms));
  }

  function queryAllDeep(selector, root) {
    const out = [];
    const outSet = new Set();
    const visitedRoots = new Set();
    const walk = (scope) => {
      if (!scope || visitedRoots.has(scope)) return;
      visitedRoots.add(scope);
      if (scope.querySelectorAll) {
        try {
          const matches = scope.querySelectorAll(selector);
          for (let i = 0; i < matches.length; i++) {
            const el = matches[i];
            if (!outSet.has(el)) {
              outSet.add(el);
              out.push(el);
            }
          }
        } catch (_) {}
        try {
          const all = scope.querySelectorAll('*');
          for (let i = 0; i < all.length; i++) {
            const node = all[i];
            if (node.shadowRoot) {
              walk(node.shadowRoot);
            }
            if (node.tagName === 'IFRAME') {
              try {
                const frameDoc = node.contentDocument;
                if (frameDoc) walk(frameDoc);
              } catch (_) {}
            }
          }
        } catch (_) {}
      }
    };
    walk(root || document);
    return out;
  }

  function queryOneDeep(selector, root) {
    const scope = root || document;
    if (scope && scope.querySelector) {
      try {
        const direct = scope.querySelector(selector);
        if (direct) return direct;
      } catch (_) {}
    }
    const all = queryAllDeep(selector, scope);
    return all.length > 0 ? all[0] : null;
  }

  function findElementByIdDeep(id) {
    if (!id) return null;
    const direct = document.getElementById(id);
    if (direct) return direct;
    try {
      const escaped = typeof CSS !== 'undefined' && CSS.escape ? CSS.escape(id) : id.replace(/["\\]/g, '\\$&');
      return queryOneDeep('[id="' + escaped + '"]', document);
    } catch (_) {
      return null;
    }
  }

  function parentAcrossShadow(el) {
    if (!el) return null;
    if (el.parentElement) return el.parentElement;
    const root = el.getRootNode ? el.getRootNode() : null;
    if (root && root.host) return root.host;
    return null;
  }

  function closestAcrossShadow(el, selector) {
    let cur = el;
    while (cur) {
      if (cur.matches && cur.matches(selector)) return cur;
      cur = parentAcrossShadow(cur);
    }
    return null;
  }

  /// Öğenin YALNIZCA sol kenar çubuğu (sohbet listesi / nav) içinde olup olmadığını belirler.
  /// KRİTİK: `<bard-sidenav>` ve `<side-navigation-v2>` güncel Gemini DOM'unda ana sohbet
  /// (`<bard-sidenav-content>`, `<chat-window>`, `<main>`) alanını da sarabildiği için asla
  /// doğrudan dışlama listesine alınmaz!
  function isInsideSidebarNav(el) {
    if (!el) return false;
    if (
      closestAcrossShadow(
        el,
        'bard-sidenav-content, chat-window, input-container, [data-test-id="chat-app"], main, [role="main"]'
      )
    ) {
      return false;
    }
    return !!closestAcrossShadow(
      el,
      'conversations-list, [data-test-id="all-conversations"], side-navigation-content, mat-sidenav, nav, [role="navigation"]'
    );
  }

  function findComposerInput() {
    const selectors = [
      'rich-textarea .ql-editor[contenteditable="true"]',
      'rich-textarea .ql-editor[contenteditable]',
      '.ql-editor[contenteditable="true"]',
      '.ql-editor[contenteditable]',
      '[contenteditable="true"][role="textbox"]',
      '[contenteditable="plaintext-only"][role="textbox"]',
      '[role="textbox"][contenteditable]',
      '[contenteditable="true"][aria-label*="Gemini" i]',
      '[contenteditable="plaintext-only"][aria-label*="Gemini" i]',
      '[contenteditable][aria-label*="sorun" i]',
      '[contenteditable][aria-label*="Ask" i]',
      'rich-textarea [contenteditable]',
      'div[contenteditable="true"]',
      'div[contenteditable="plaintext-only"]',
      'textarea',
      'input[type="text"][aria-label*="Gemini" i]'
    ];
    for (const sel of selectors) {
      const matches = queryAllDeep(sel, document);
      for (const el of matches) {
        if (!el || !el.isConnected) continue;
        if (el.getAttribute && el.getAttribute('contenteditable') === 'false') continue;
        if (isInsideSidebarNav(el)) continue;
        return el;
      }
    }
    return null;
  }

  function findSendButton() {
    return (
      document.querySelector('button.send-button') ||
      document.querySelector('button[aria-label*="Gönder"]') ||
      document.querySelector('button[aria-label*="Send"]') ||
      document.querySelector('button[aria-label*="Submit"]') ||
      document.querySelector('button[data-test-id="send-button"]')
    );
  }

  // -------------------------------------------------------------------------
  // 1. Kimlik ve Oturum Durumu Tespiti
  // -------------------------------------------------------------------------
  function isUserSignedIn() {
    if (location.hostname.includes('accounts.google.com')) return false;
    const signInCta = document.querySelector(
      'a[href*="accounts.google.com/ServiceLogin"], a[href*="accounts.google.com/v3/signin"]'
    );
    if (signInCta) {
      const txt = (signInCta.innerText || signInCta.getAttribute('aria-label') || '').trim();
      if (/^(sign in|oturum aç|giriş yap)/i.test(txt)) return false;
    }
    const avatar = findProfileAvatarImage();
    if (avatar) return true;
    const accountBtn = document.querySelector(
      'a[aria-label*="Google Hesabı"], a[aria-label*="Google Account"], button[aria-label*="Google Hesabı"], button[aria-label*="Google Account"]'
    );
    if (accountBtn) return true;
    const hasConversations = document.querySelectorAll('a[href*="/app/"], [data-test-id="conversation"]').length > 0;
    if (hasConversations) return true;
    return !!findComposerInput() && !signInCta;
  }

  // -------------------------------------------------------------------------
  // 2. Gerçek Kullanıcı Adı, Profil Fotoğrafı & Abonelik Planı (Pro/Ultra/Ücretsiz)
  // -------------------------------------------------------------------------
  function upgradeAvatarResolution(url) {
    if (!url) return null;
    if (url.includes('googleusercontent.com')) {
      return url.replace(/=s\d+(-c)?/i, '=s128-c').replace(/\/s\d+-c\//i, '/s128-c/');
    }
    return url;
  }

  function findProfileAvatarImage() {
    const candidates = Array.from(document.querySelectorAll('img')).filter((img) => {
      const src = img.currentSrc || img.getAttribute('src') || '';
      if (!src) return false;
      if (src.includes('lh3.googleusercontent.com/a/') || src.includes('lh3.googleusercontent.com/a-/') || src.includes('googleusercontent.com/ogw/')) {
        return true;
      }
      const alt = (img.getAttribute('alt') || '').toLowerCase();
      if ((alt.includes('profile') || alt.includes('profil') || alt.includes('avatar') || alt.includes('hesap')) && src.startsWith('http')) {
        return true;
      }
      return false;
    });
    if (candidates.length > 0) {
      // Sol menü altındaki veya hesap butonundaki avatarı önceliklendir
      const inNav = candidates.find(img => img.closest('side-navigation-v2, nav, [role="navigation"], a[aria-label*="Google"]'));
      return inNav || candidates[0];
    }
    return null;
  }

  let lastProfileHash = '';
  let lastProfileSyncMs = 0;
  function syncUserProfile(force) {
    try {
      const nowMs = Date.now();
      // Profil zaten senkronlandıysa boşta gereksiz body.innerText taraması yapma (30 sn sakinlik)
      if (!force && lastProfileHash && (nowMs - lastProfileSyncMs) < 30000) {
        return;
      }
      lastProfileSyncMs = nowMs;
      const avatarImg = findProfileAvatarImage();
      let avatarUrl = avatarImg ? upgradeAvatarResolution(avatarImg.currentSrc || avatarImg.getAttribute('src') || '') : null;
      let displayName = '';

      // A: Google Hesabı aria-label: "Google Hesabı: Ad Soyad (user@example.invalid)"
      const accEl = document.querySelector(
        'a[aria-label*="Google Hesabı"], a[aria-label*="Google Account"], button[aria-label*="Google Hesabı"], button[aria-label*="Google Account"]'
      );
      if (accEl) {
        const lbl = accEl.getAttribute('aria-label') || '';
        const m = lbl.match(/:\s*([^\n(]+)/);
        if (m && m[1]) displayName = m[1].trim();
      }

      // B: Sol alt profil bloğundaki metin (Görsel 1: avatarın yanındaki Ad Soyad + Pro/Ultra)
      let planText = '';
      if (avatarImg) {
        const container = avatarImg.closest('button, a, div[role="button"], li, footer') || avatarImg.parentElement?.parentElement;
        if (container) {
          const lines = (container.innerText || '')
            .split('\n')
            .map(l => l.trim())
            .filter(Boolean);
          for (const line of lines) {
            if (/^(pro|ultra|advanced|free|ücretsiz)$/i.test(line)) {
              planText = line;
            } else if (!displayName && line.length >= 2 && line.length <= 48 && !line.includes('@') && !/ayarlar|settings/i.test(line)) {
              displayName = line;
            }
          }
        }
      }

      // C: Abonelik planı taraması (Ultra / Pro / Ücretsiz)
      if (!planText) {
        const navRoot = document.querySelector('side-navigation-v2, bard-sidenav, nav') || document.body;
        const badgeEls = navRoot.querySelectorAll('[data-test-id*="pill"], [data-test-id*="badge"], [class*="plan"], [class*="tier"], span, div');
        for (const el of badgeEls) {
          if (el.children.length > 0) continue;
          const t = (el.textContent || '').trim();
          if (/^(ai\s*)?ultra$/i.test(t)) { planText = 'Ultra'; break; }
          if (/^(ai\s*)?pro$/i.test(t) || /^gemini advanced$/i.test(t)) { planText = 'Pro'; break; }
        }
      }

      // Sayfada "Ultra planına yükseltin" varsa kullanıcı şu an Pro veya Ücretsizdir
      const bodyText = (document.body.innerText || '').slice(0, 6000);
      if (!planText) {
        if (/Google AI Ultra/i.test(bodyText) && /\bPro\b/.test(bodyText)) {
          planText = 'Pro';
        } else if (/Gemini Advanced/i.test(bodyText)) {
          planText = 'Pro';
        } else {
          planText = 'Ücretsiz';
        }
      }

      if (!displayName && avatarImg) {
        const alt = (avatarImg.getAttribute('alt') || '').trim();
        if (alt && !/profile|profil|avatar|image/i.test(alt)) displayName = alt;
      }

      const hash = displayName + '|' + (avatarUrl || '') + '|' + planText;
      if ((displayName || avatarUrl) && hash !== lastProfileHash) {
        lastProfileHash = hash;
        post({
          type: 'profile',
          name: displayName || 'Kullanıcı',
          avatar_url: avatarUrl,
          plan: planText
        });
      }
    } catch (_) {}
  }

  // -------------------------------------------------------------------------
  // 3. Gerçek Sohbet Geçmişi (Eksiksiz Tarama, Birebir Sıra ve 50+ Dış Çekmece Kaydırma)
  // -------------------------------------------------------------------------
  const INITIAL_HISTORY_TARGET = 50;
  let lastConvHash = '';
  let triedExpandingNav = false;
  // Kesin üstten-alta DOM/görsel sırasını koruyan sıralı dizi (asla HashMap/sondan ekleme ile sırayı bozmaz)
  let discoveredConversations = [];
  // Silinmekte olan veya silinmesi DOM'da doğrulanan sohbet ID'leri (Yenile/SyncAll hortlamasını engeller)
  const deletedConversationIds = new Set();
  let sidebarDeleteBusy = false;

  const RESERVED_APP_ROUTES = new Set([
    'settings', 'activity', 'myactivity', 'accounts', 'account', 'profile',
    'download', 'extensions', 'servicelogin', 'privacy', 'updates', 'gems', 'helpcenter'
  ]);

  /// Öğenin YALNIZCA gerçek sohbet mesajı veya yazma kutusu içinde olup olmadığını belirler.
  /// KRİTİK: Güncel `lr26` Gemini DOM'unda `<side-navigation-v2>` 0x0 boyutundadır ve
  /// gerçek sol kenar çubuğu `<bard-sidenav-content>` / `<chat-window>` / `<main>` içinde
  /// render edilebilir; bu dış kabuklar ASLA dışlama listesine alınmaz!
  function isInsideChatTurnOrComposer(el) {
    if (!el) return false;
    return !!closestAcrossShadow(
      el,
      'user-query, model-response, message-content, response-container, input-container, rich-textarea, [data-test-id="user-query"], [data-test-id="model-response"], [data-message-author-role]'
    );
  }

  /// Öğenin görsel olarak sol kenar çubuğu sütununda olup olmadığını doğrular;
  /// orta/sağ ana sohbet alanındaki olası `/app/...` metin bağlantılarını eler.
  function isElementInLeftSidebarBand(el) {
    if (!el || !el.getBoundingClientRect) return true;
    try {
      const r = el.getBoundingClientRect();
      if (!r || (r.width === 0 && r.height === 0)) return true;
      const maxLeft = Math.max(460, Math.round((window.innerWidth || 1280) * 0.42));
      return r.left < maxLeft && r.width <= 560;
    } catch (_) {
      return true;
    }
  }

  function parseConversationIdFromHref(href) {
    if (!href) return null;
    const hlow = href.toLowerCase();
    if (
      hlow.includes('accounts.google.com') ||
      hlow.includes('myactivity.google.com') ||
      hlow.includes('policies.google.com') ||
      hlow.includes('support.google.com') ||
      hlow.includes('one.google.com') ||
      hlow.startsWith('mailto:')
    ) {
      return null;
    }
    const pathOnly = href.replace(/^https?:\/\/[^/]+/i, '').split(/[?#]/)[0];
    const m = pathOnly.match(/^(?:\/u\/\d+)?\/app\/([a-zA-Z0-9_-]{8,128})$/);
    if (!m) return null;
    const id = m[1];
    if (RESERVED_APP_ROUTES.has(id.toLowerCase())) return null;
    return id;
  }

  function isDisallowedConversationTitle(text) {
    const t = (text || '').trim();
    if (!t || t.includes('@')) return true;
    const low = t.toLocaleLowerCase('tr-TR');
    if (
      low.includes('google hesabı') ||
      low.includes('google account') ||
      low.includes('google hesabınızı') ||
      low.includes('manage your google') ||
      low.includes('ip adresinizden') ||
      low.includes('from your ip address') ||
      low.includes('accounts.google.com') ||
      low.includes('myactivity.google.com') ||
      low.includes('google ai ultra') ||
      low.includes('aboneliği yönetin')
    ) {
      return true;
    }
    // Yalnızca tam arayüz/sistem menü etiketlerini ele; "Windowsta Gemini Uygulaması 2" gibi
    // gerçek sohbet başlıkları kesinlikle elenmez!
    return /^(yeni sohbet|new chat|yeni not defteri|not defterleri|notebooks|kitaplık|library|resimler|images|daha fazla|show more|tümü|all|все|etkinlik|activity|ayarlar|settings|yardım|help|gizlilik|privacy|geri bildirim gönder|send feedback|kullanım sınırları|oturum aç|sign in|giriş yap)$/i.test(low);
  }

  function isDisallowedConversationElement(el) {
    if (!el || el.nodeType !== Node.ELEMENT_NODE) return true;
    if (isInsideChatTurnOrComposer(el)) return true;
    if (!isElementInLeftSidebarBand(el)) return true;

    const href = (el.getAttribute('href') || '').trim();
    if (href && !parseConversationIdFromHref(href)) {
      return true;
    }

    // Profil, hesap, footer, ayar veya etkinlik kapsayıcılarını kesin dışla
    if (
      closestAcrossShadow(
        el,
        'footer, header, [data-test-id*="account" i], [data-test-id*="profile" i], [data-test-id*="settings" i], [data-test-id*="activity" i], [aria-label*="Google Hesabı" i], [aria-label*="Google Account" i]'
      )
    ) {
      return true;
    }

    // İçinde Google profil avatarı barındıran hiçbir düğüm sohbet değildir
    const avatarImg = el.querySelector && el.querySelector('img[src*="googleusercontent.com/a/"], img[src*="googleusercontent.com/a-/"], img[src*="googleusercontent.com/ogw/"]');
    if (avatarImg) return true;

    const aria = el.getAttribute('aria-label') || '';
    if (aria && isDisallowedConversationTitle(aria)) return true;

    return false;
  }

  function findSidebarToggleButton() {
    const direct = queryOneDeep(
      'button[data-test-id="side-nav-menu-button"], button[aria-label*="Ana menü" i], button[aria-label*="Main menu" i], button[aria-label*="kenar çubuğ" i], button[aria-label*="sidebar" i], button[aria-label*="Gezinme" i], button[aria-label*="Navigation" i], button[aria-label*="side_nav" i], button[aria-label*="Menüyü genişlet" i], button[aria-label*="Expand menu" i]',
      document
    );
    if (direct) return direct;

    // Güncel lr26 arayüzünde sol üstteki 36x36 `side_nav` / `menu` ikon düğmesini yakala
    const buttons = queryAllDeep('button, [role="button"]', document);
    for (let i = 0; i < buttons.length; i++) {
      const btn = buttons[i];
      if (!btn || isInsideChatTurnOrComposer(btn)) continue;
      const r = btn.getBoundingClientRect ? btn.getBoundingClientRect() : null;
      if (!r || r.width < 16 || r.width > 64 || r.height < 16 || r.height > 64 || r.left > 380 || r.top > 120) {
        continue;
      }
      const raw = (btn.textContent || '').trim().toLowerCase();
      if (raw === 'side_nav' || raw === 'menu' || raw === 'dock_to_right' || raw === 'left_panel_open' || raw === 'menu_open') {
        return btn;
      }
    }
    return null;
  }

  function ensureSideNavHydrated() {
    const existing = collectSidebarConversationCandidates();
    if (existing.length > 0 || triedExpandingNav) return;
    const toggle = findSidebarToggleButton();
    if (toggle) {
      triedExpandingNav = true;
      toggle.click();
      setTimeout(syncConversations, 700);
    }
  }

  /// Tek bir sohbet satırının en dar kapsayıcısını bulur; birden fazla sohbet içeren
  /// ortak listeye çıkıp pin durumunun komşu satırlara sızmasını kesinlikle önler.
  function findSingleConversationRow(el) {
    if (!el) return null;
    let row = el;
    let cur = parentAcrossShadow(el);
    for (let d = 0; d < 4 && cur && cur !== document.body && cur !== document.documentElement; d++) {
      if (isInsideChatTurnOrComposer(cur)) break;
      let convCount = 0;
      try {
        convCount = cur.querySelectorAll(
          'a[href*="/app/"], [data-test-id="conversation"], [data-test-id="conversation-item"], [data-conversation-id]'
        ).length;
      } catch (_) {
        convCount = 2;
      }
      if (convCount <= 1) {
        row = cur;
        const tag = (cur.tagName || '').toLowerCase();
        const role = (cur.getAttribute && cur.getAttribute('role')) || '';
        const tid = (cur.getAttribute && cur.getAttribute('data-test-id')) || '';
        if (tag === 'li' || role === 'listitem' || tid === 'conversation' || tid === 'conversation-item') {
          break;
        }
      } else {
        break;
      }
      cur = parentAcrossShadow(cur);
    }
    return row;
  }

  function isVisiblePinNode(node) {
    if (!node) return false;
    try {
      const view = (node.ownerDocument && node.ownerDocument.defaultView) || window;
      const st = view.getComputedStyle(node);
      if (!st || st.display === 'none' || st.visibility === 'hidden') return false;
      if (parseFloat(st.opacity || '1') <= 0.05) return false;
      const r = node.getBoundingClientRect ? node.getBoundingClientRect() : null;
      return !!(r && r.width > 1 && r.height > 1);
    } catch (_) {
      return false;
    }
  }

  function isElementPinned(el) {
    if (!el) return false;
    if (closestAcrossShadow(el, '[data-test-id*="pinned" i], .pinned-conversations')) {
      return true;
    }
    const row = findSingleConversationRow(el);
    if (!row) return false;
    if (row.querySelectorAll) {
      const pinNodes = row.querySelectorAll(
        'mat-icon[fonticon*="keep" i], mat-icon[fonticon*="pin" i], [data-mat-icon-name*="pin" i], [data-mat-icon-name*="keep" i], [data-test-id*="pin" i], [aria-label*="Sabitlen" i], [aria-label*="Pinned" i], [aria-label*="Sabitlemeyi kaldır" i], [aria-label*="Unpin" i], [aria-label*="Закреплен" i], [aria-label*="Открепить" i]'
      );
      for (let i = 0; i < pinNodes.length; i++) {
        const pn = pinNodes[i];
        const fi = (pn.getAttribute('fonticon') || pn.getAttribute('data-mat-icon-name') || '').toLowerCase();
        if (fi.includes('keep_off') || fi.includes('unpinned')) continue;
        if (isVisiblePinNode(pn)) return true;
      }

      // Güncel Base UI / lr26 Material Symbols pin ikonları (<span aria-hidden="true">keep</span> / push_pin)
      const iconSpans = row.querySelectorAll('[aria-hidden="true"], .google-symbols, [class*="material-symbols"], [class*="material-icons"], mat-icon');
      for (let i = 0; i < iconSpans.length; i++) {
        const sp = iconSpans[i];
        const glyph = (sp.textContent || '').trim().toLowerCase();
        if (glyph === 'keep' || glyph === 'keep_filled' || glyph === 'keep_pin' || glyph === 'push_pin' || glyph === 'pin') {
          if (isVisiblePinNode(sp)) return true;
        }
      }
    }
    return false;
  }

  function isConversationRowActiveOrHovered(el) {
    if (!el) return false;
    try {
      const row = findSingleConversationRow(el) || el;
      if (
        el.getAttribute('aria-current') === 'page' ||
        el.getAttribute('aria-selected') === 'true' ||
        row.getAttribute('aria-current') === 'page' ||
        row.getAttribute('aria-selected') === 'true' ||
        (el.matches && el.matches(':hover')) ||
        (row.matches && row.matches(':hover'))
      ) {
        return true;
      }
    } catch (_) {}
    return false;
  }

  function extractConversationIdFromElement(el) {
    if (!el || isDisallowedConversationElement(el)) return null;

    // 1. Doğrudan href (/app/<id> ve /u/<n>/app/<id>)
    const href = (el.getAttribute('href') || '').trim();
    if (href) {
      return parseConversationIdFromHref(href);
    }

    // 2. Satır kapsayıcısı içindeki alt <a> bağlantısı
    const childLink = el.querySelector && el.querySelector('a[href*="/app/"]');
    if (childLink) {
      const id = parseConversationIdFromHref((childLink.getAttribute('href') || '').trim());
      if (id) return id;
    }

    // 3. Veri öznitelikleri ve jslog (aktif/seçili satır veya button-tabanlı satırlar dahil)
    const inspectAttrs = (node) => {
      if (!node || !node.getAttribute) return null;
      for (const attr of ['data-conversation-id', 'data-id', 'data-item-id']) {
        const val = (node.getAttribute(attr) || '').trim();
        if (/^[a-zA-Z0-9_-]{8,128}$/.test(val) && !RESERVED_APP_ROUTES.has(val.toLowerCase())) {
          return val;
        }
      }
      const jslog = node.getAttribute('jslog') || '';
      const jm = jslog.match(/(?:"|'|\\"|\[|,|\s)c_([a-zA-Z0-9_-]{8,128})/);
      if (jm && !RESERVED_APP_ROUTES.has(jm[1].toLowerCase())) {
        return jm[1];
      }
      return null;
    };

    const directId = inspectAttrs(el);
    if (directId) return directId;

    const row = findSingleConversationRow(el);
    if (row && row !== el) {
      const rowId = inspectAttrs(row);
      if (rowId) return rowId;
    }

    // 4. WebView2'de o an açık/aktif olan sohbetin href'i kaldırıldıysa URL'deki aktif kimlikle eşleştir
    const isMarkedActive =
      el.getAttribute('aria-current') === 'page' ||
      el.getAttribute('aria-selected') === 'true' ||
      el.hasAttribute('data-active') ||
      el.hasAttribute('data-selected') ||
      (el.classList && (el.classList.contains('selected') || el.classList.contains('active')));
    if (isMarkedActive) {
      const activeId = currentRemoteIdFromUrl();
      if (activeId && /^[a-zA-Z0-9_-]{8,128}$/.test(activeId) && !RESERVED_APP_ROUTES.has(activeId.toLowerCase())) {
        return activeId;
      }
    }

    return null;
  }

  function cleanConversationTitle(el) {
    if (!el) return '';
    // Başlığı YALNIZCA bu sohbet satırının kendi metin düğümlerinden oku; asla hesap aria-label'ından türetme!
    const titleNode = el.querySelector && el.querySelector('.conversation-title, [data-test-id="conversation-title"], .gds-label-l');
    let cleanLines = titleNode ? extractCleanTextLines(titleNode) : extractCleanTextLines(el);
    if (cleanLines.length === 0) {
      cleanLines = titleNode ? extractFlexibleTextLines(titleNode) : extractFlexibleTextLines(el);
    }
    for (const line of cleanLines) {
      if (/^(more_vert|keep|keep_filled|push_pin|daha fazla|sabitlendi|pinned|okunmadı|unread)$/i.test(line)) continue;
      if (isDisallowedConversationTitle(line)) continue;
      return line;
    }
    return '';
  }

  /// Sohbet öğelerini Gemini sol menüsündeki birebir görsel (üstten alta) sıraya göre sıralar.
  /// Sanal (virtualized) listelerde `transform: translateY(...)` ile DOM düğümleri yeniden
  /// kullanılsa bile `rect.top` kesin kronolojik/görsel sırayı verir; görünür olmayan (0x0)
  /// düğümler geçişsiz (intransitive) sıralama bozukluğu yaratmasın diye her zaman sona alınır.
  function sortSidebarElementsTopToBottom(els) {
    const withMeta = els.map((el, idx) => {
      let top = null;
      try {
        const r = el.getBoundingClientRect ? el.getBoundingClientRect() : null;
        if (r && (r.width > 0 || r.height > 0)) {
          top = r.top;
        }
      } catch (_) {}
      return { el, idx, top };
    });
    withMeta.sort((a, b) => {
      const aVis = a.top !== null;
      const bVis = b.top !== null;
      if (aVis !== bVis) {
        return aVis ? -1 : 1;
      }
      if (aVis && bVis && Math.abs(a.top - b.top) > 1.0) {
        return a.top - b.top;
      }
      if (a.el !== b.el && typeof a.el.compareDocumentPosition === 'function') {
        try {
          const pos = a.el.compareDocumentPosition(b.el);
          if (pos & Node.DOCUMENT_POSITION_FOLLOWING) return -1;
          if (pos & Node.DOCUMENT_POSITION_PRECEDING) return 1;
        } catch (_) {}
      }
      return a.idx - b.idx;
    });
    return withMeta.map((m) => m.el);
  }

  /// Tüm sol kenar çubuğu bölümlerindeki (sabitlenmiş + tümü + aktif/seçili satır) sohbet öğelerini
  /// gerçek görsel/DOM sırasıyla toplar; tek bir ilk `conversations-list` konteyneriyle sınırlı kalmaz.
  function collectSidebarConversationCandidates() {
    const raw = queryAllDeep(
      'a[href*="/app/"], [data-test-id="conversation"], [data-test-id="conversation-item"], [data-conversation-id], [aria-current="page"]',
      document
    );
    return sortSidebarElementsTopToBottom(raw.filter((el) => !isDisallowedConversationElement(el)));
  }

  function collectVisibleConversationItems() {
    const seen = new Set();
    const items = [];
    const candidates = collectSidebarConversationCandidates();
    const prevPinnedIds = new Set(
      discoveredConversations.filter((c) => c && c.pinned).map((c) => c.id)
    );

    for (const el of candidates) {
      const id = extractConversationIdFromElement(el);
      if (!id || seen.has(id) || deletedConversationIds.has(id)) continue;
      const title = cleanConversationTitle(el);
      if (!title || isDisallowedConversationTitle(title)) continue;
      seen.add(id);
      const pinned = isElementPinned(el);
      const activeOrHover = isConversationRowActiveOrHovered(el);
      items.push({ id, title, pinned, _activeOrHover: activeOrHover });
      if (items.length >= 2000) break;
    }

    // Sabitlenmiş bir sohbet hover/seçili durumdayken Gemini sağdaki pin ikonunu geçici olarak
    // `more_vert` (3 nokta) düğmesiyle değiştirebilir. Görsel DOM sırasına göre sabitlenmiş
    // bloğun içinde duran bu tür satırların aşağı kaymasını önle.
    let lastPinnedIdx = -1;
    for (let i = 0; i < items.length; i++) {
      if (items[i].pinned) lastPinnedIdx = i;
    }
    if (lastPinnedIdx > 0) {
      for (let i = 0; i < lastPinnedIdx; i++) {
        if (!items[i].pinned && (items[i]._activeOrHover || prevPinnedIds.has(items[i].id))) {
          items[i].pinned = true;
        }
      }
    }

    return items.map(({ id, title, pinned }) => ({ id, title, pinned }));
  }

  function normalizeOrderedConversations(list) {
    const seen = new Set();
    const pinned = [];
    const unpinned = [];
    for (let i = 0; i < list.length; i++) {
      const item = list[i];
      if (!item || !item.id || seen.has(item.id) || deletedConversationIds.has(item.id)) continue;
      seen.add(item.id);
      const clean = { id: item.id, title: item.title, pinned: !!item.pinned };
      if (clean.pinned) {
        pinned.push(clean);
      } else {
        unpinned.push(clean);
      }
    }
    return pinned.concat(unpinned);
  }

  /// Yeni oluşturulan veya mesaj atılan sohbeti sabitlenmişlerin hemen altına (en üste) alır.
  function promoteDiscoveredConversationToTop(remoteId, title) {
    if (!remoteId) return;
    const cleanTitle = (title && !isDisallowedConversationTitle(title)) ? title.trim() : '';
    const idx = discoveredConversations.findIndex((c) => c.id === remoteId);
    if (idx >= 0) {
      const existing = discoveredConversations[idx];
      if (cleanTitle) existing.title = cleanTitle;
      if (!existing.pinned) {
        discoveredConversations.splice(idx, 1);
        const firstUnpinned = discoveredConversations.findIndex((c) => !c.pinned);
        const insertAt = firstUnpinned >= 0 ? firstUnpinned : discoveredConversations.length;
        discoveredConversations.splice(insertAt, 0, existing);
      }
    } else if (cleanTitle) {
      const firstUnpinned = discoveredConversations.findIndex((c) => !c.pinned);
      const insertAt = firstUnpinned >= 0 ? firstUnpinned : discoveredConversations.length;
      discoveredConversations.splice(insertAt, 0, { id: remoteId, title: cleanTitle, pinned: false });
    }
  }

  /// Kaydırılmış pencerede canlı DOM öğelerinin eski önbellek indeksleri arasında
  /// en uzun artan alt dizinin (LIS) başlangıç indeksini bularak pencerenin gerçek
  /// yerleşim çapasını hesaplar; yukarı veya aşağı taşınan aykırı öğeler doğru yere taşınır.
  function computeLisAnchorOldIndex(oldIndices) {
    const n = oldIndices.length;
    if (n === 0) return -1;
    const dpLen = new Array(n).fill(1);
    const dpFirst = oldIndices.slice();
    let bestLen = 1;
    let bestFirst = oldIndices[0];
    for (let i = 0; i < n; i++) {
      for (let j = 0; j < i; j++) {
        if (oldIndices[j] < oldIndices[i]) {
          const candLen = dpLen[j] + 1;
          const candFirst = dpFirst[j];
          if (candLen > dpLen[i] || (candLen === dpLen[i] && candFirst < dpFirst[i])) {
            dpLen[i] = candLen;
            dpFirst[i] = candFirst;
          }
        }
      }
      if (dpLen[i] > bestLen || (dpLen[i] === bestLen && dpFirst[i] < bestFirst)) {
        bestLen = dpLen[i];
        bestFirst = dpFirst[i];
      }
    }
    return bestFirst;
  }

  /// Canlı DOM'dan okunan görsel üstten-alta sohbet listesini tek yetkili kaynak (single source
  /// of truth) kabul ederek birleştirir:
  /// - Üstteyken (`resetFromTop`, `scrollTop <= 24` veya üst eşleşme): `visible` birebir öne konur;
  ///   eskiden altta kayıtlı olan bir sohbet canlı DOM'da üste çıktıysa anında gerçek konumuna taşınır.
  /// - Aşağı kaydırılmış sanal pencerede LIS çapa algoritmasıyla `visible` bloğu canlı DOM'daki
  ///   birebir sırasıyla yerleştirilir (eski önbellek indeksinde asla donup kalmaz), alttaki
  ///   chunk'lar da bozulmadan korunur.
  function mergeVisibleIntoDiscovered(resetFromTop) {
    const visible = collectVisibleConversationItems();
    if (visible.length === 0) return 0;

    const prevIds = new Set(discoveredConversations.map((c) => c.id));
    let newlyAdded = 0;
    for (let i = 0; i < visible.length; i++) {
      if (!prevIds.has(visible[i].id)) newlyAdded++;
    }

    const visibleIds = new Set(visible.map((v) => v.id));
    const scroller = findSidebarScrollContainer();
    const scrollerNearTop = !scroller || (scroller.scrollTop || 0) <= 24;
    const firstPrev = discoveredConversations.length > 0 ? discoveredConversations[0] : null;
    const firstPrevPinned = discoveredConversations.find((c) => c.pinned) || null;
    const firstVisPinned = visible.find((c) => c.pinned) || null;
    const visibleStartsAtTop =
      resetFromTop ||
      discoveredConversations.length === 0 ||
      scrollerNearTop ||
      visible.length >= discoveredConversations.length ||
      (firstPrev && visible[0].id === firstPrev.id) ||
      (firstPrevPinned && firstVisPinned && firstVisPinned.id === firstPrevPinned.id);

    if (visibleStartsAtTop) {
      const tail = discoveredConversations.filter((old) => !visibleIds.has(old.id));
      discoveredConversations = normalizeOrderedConversations(visible.concat(tail));
      return resetFromTop ? visible.length : newlyAdded;
    }

    // Aşağı kaydırılmış pencerede dahi `visible` içindeki öğeler canlı DOM sırasına göre
    // yeniden konumlandırılır; önceki önbellekte altta kalmış bir sohbet üste çıktıysa taşınır.
    const oldIndexById = new Map();
    for (let i = 0; i < discoveredConversations.length; i++) {
      oldIndexById.set(discoveredConversations[i].id, i);
    }
    const existingOldIndices = [];
    for (let i = 0; i < visible.length; i++) {
      const idx = oldIndexById.get(visible[i].id);
      if (idx !== undefined) existingOldIndices.push(idx);
    }

    const anchorOldIdx =
      existingOldIndices.length > 0
        ? computeLisAnchorOldIndex(existingOldIndices)
        : discoveredConversations.length;

    const before = [];
    const after = [];
    for (let i = 0; i < discoveredConversations.length; i++) {
      const old = discoveredConversations[i];
      if (visibleIds.has(old.id)) continue;
      if (i < anchorOldIdx) {
        before.push(old);
      } else {
        after.push(old);
      }
    }

    discoveredConversations = normalizeOrderedConversations(
      before.concat(visible).concat(after)
    );
    return newlyAdded;
  }

  function getOrderedDiscoveredConversations() {
    return discoveredConversations
      .filter((c) => c && c.id && !deletedConversationIds.has(c.id))
      .map(({ id, title, pinned }) => ({ id, title, pinned }));
  }

  // -------------------------------------------------------------------------
  // 3B. Gerçek Gemini DOM Sohbet Silme (3 Nokta Menü -> Sil -> Onay Dialogu -> Doğrulama)
  // -------------------------------------------------------------------------
  function findRawSidebarConversationElement(remoteId) {
    if (!remoteId) return null;
    const candidates = collectSidebarConversationCandidates();
    for (let i = 0; i < candidates.length; i++) {
      if (extractConversationIdFromElement(candidates[i]) === remoteId) {
        return candidates[i];
      }
    }
    return null;
  }

  function dispatchHoverEvents(el) {
    if (!el) return;
    try {
      const rect = el.getBoundingClientRect ? el.getBoundingClientRect() : null;
      const cx = rect ? rect.left + rect.width * 0.5 : 80;
      const cy = rect ? rect.top + rect.height * 0.5 : 80;
      const init = { bubbles: true, cancelable: true, clientX: cx, clientY: cy };
      el.dispatchEvent(new PointerEvent('pointerover', init));
      el.dispatchEvent(new PointerEvent('pointerenter', { ...init, bubbles: false }));
      el.dispatchEvent(new MouseEvent('mouseover', init));
      el.dispatchEvent(new MouseEvent('mouseenter', { ...init, bubbles: false }));
      el.dispatchEvent(new MouseEvent('mousemove', init));
    } catch (_) {}
  }

  function findRowActionMenuButton(convEl) {
    if (!convEl) return null;
    const searchScopes = [];
    const row = findSingleConversationRow(convEl);
    if (row) searchScopes.push(row);
    if (convEl !== row) searchScopes.push(convEl);
    // Bazı lr26 satırlarında `<a>` ve 3 nokta `<button>` aynı tek-sohbetli üst sarmalayıcıda kardeştir
    if (row) {
      const p = parentAcrossShadow(row);
      if (p && p !== document.body && !isInsideChatTurnOrComposer(p)) {
        try {
          const convCount = p.querySelectorAll(
            'a[href*="/app/"], [data-test-id="conversation"], [data-test-id="conversation-item"], [data-conversation-id]'
          ).length;
          if (convCount <= 1) searchScopes.push(p);
        } catch (_) {}
      }
    }

    for (const scope of searchScopes) {
      const direct = queryOneDeep(
        'button[data-test-id="actions-menu-button"], button[data-test-id*="actions-menu" i], button[data-test-id*="more-options" i], button[aria-haspopup="menu"]',
        scope
      );
      if (direct && !direct.disabled) return direct;

      const btns = queryAllDeep('button, [role="button"]', scope);
      for (let i = 0; i < btns.length; i++) {
        const b = btns[i];
        if (!b || b === convEl || b.disabled) continue;
        const aria = (b.getAttribute('aria-label') || '').toLowerCase();
        const tid = (b.getAttribute('data-test-id') || '').toLowerCase();
        const rawTxt = (b.textContent || '').trim().toLowerCase();
        if (
          tid.includes('menu') ||
          tid.includes('action') ||
          tid.includes('more') ||
          /seçenek|diğer|option|action|more|menü|menu|действ|ещё|еще|параметр/.test(aria) ||
          rawTxt === 'more_vert' ||
          rawTxt === 'more_horiz' ||
          hasIconKeyword(b, /more_vert|more_horiz/i)
        ) {
          return b;
        }
      }
    }
    return null;
  }

  function collectOpenContextOverlays() {
    const out = [];
    const seen = new Set();
    const sel = '[role="menu"], .mat-mdc-menu-panel, .cdk-overlay-pane [role="menu"], [data-base-ui-portal] [role="menu"], [data-base-ui-portal]';
    const found = queryAllDeep(sel, document);
    for (let i = 0; i < found.length; i++) {
      const el = found[i];
      if (!seen.has(el) && isElementUsable(el, false)) {
        seen.add(el);
        out.push(el);
      }
    }
    return out;
  }

  function findDeleteMenuItemInOverlay(menuRoot) {
    if (!menuRoot) return null;
    const direct = queryOneDeep(
      '[data-test-id="delete-button"], [data-test-id*="delete" i], [role="menuitem"][aria-label*="Sil" i], [role="menuitem"][aria-label*="Delete" i], [role="menuitem"][aria-label*="Удалить" i]',
      menuRoot
    );
    if (direct && isElementUsable(direct, false)) return direct;

    const items = queryAllDeep('[role="menuitem"], button, [role="option"]', menuRoot);
    for (let i = 0; i < items.length; i++) {
      const it = items[i];
      if (!isElementUsable(it, false)) continue;
      if (hasIconKeyword(it, /^(delete(_outline|_forever)?|trash|delete_sweep)$/i)) {
        return it;
      }
      const lines = extractCleanTextLines(it);
      const joined = lines.join(' ').trim().toLocaleLowerCase('tr-TR');
      if (/^(sil|sohbeti sil|delete|delete chat|remove|удалить|удалить чат)$/i.test(joined)) {
        return it;
      }
    }
    return null;
  }

  function findConfirmDeleteButtonInDialogs() {
    const dialogSels = [
      '[role="alertdialog"]',
      '[role="dialog"]',
      'mat-dialog-container',
      '.mat-mdc-dialog-container',
      '.cdk-overlay-pane',
      '[data-base-ui-portal]'
    ];
    const dialogs = queryAllDeep(dialogSels.join(', '), document).filter((d) => isElementUsable(d, false));

    // En son açılan üst katman dialogdan geriye doğru ara
    for (let dIdx = dialogs.length - 1; dIdx >= 0; dIdx--) {
      const dlg = dialogs[dIdx];
      // Menü panelini onay dialoguyla karıştırma
      if (dlg.getAttribute && dlg.getAttribute('role') === 'menu') continue;

      const directConfirm = queryOneDeep(
        'button[data-test-id="confirm-button"], button[data-test-id*="confirm" i], button[data-test-id*="delete-confirm" i]',
        dlg
      );
      if (directConfirm && !directConfirm.disabled && isElementUsable(directConfirm, false)) {
        return directConfirm;
      }

      const btns = queryAllDeep('button, [role="button"]', dlg);
      let candidate = null;
      for (let i = 0; i < btns.length; i++) {
        const b = btns[i];
        if (!b || b.disabled || !isElementUsable(b, false)) continue;
        // Bağlam menüsü öğelerini (role="menuitem") onay butonu sanma
        if (b.getAttribute('role') === 'menuitem') continue;
        const lines = extractCleanTextLines(b);
        const joined = lines.join(' ').trim().toLocaleLowerCase('tr-TR');
        const aria = (b.getAttribute('aria-label') || '').trim().toLocaleLowerCase('tr-TR');
        if (/^(iptal|vazgeç|cancel|close|kapat|отмена|закрыть)$/i.test(joined) || /^(iptal|cancel|close|отмена)$/i.test(aria)) {
          continue;
        }
        if (
          /^(sil|evet,?\s*sil|kalıcı olarak sil|sohbeti sil|onayla|delete|delete chat|confirm|remove|удалить|подтвердить)$/i.test(joined) ||
          /^(sil|delete|confirm|удалить)$/i.test(aria)
        ) {
          candidate = b;
        }
      }
      if (candidate) return candidate;
    }
    return null;
  }

  async function deleteConversation(remoteId) {
    const cleanId = (remoteId || '').trim();
    if (!cleanId) return;

    // 1. Anında tombstone ekle ve yerel önbellekten sil (arada çalışan sync/Yenile geri getiremesin)
    deletedConversationIds.add(cleanId);
    discoveredConversations = discoveredConversations.filter((c) => c && c.id !== cleanId);
    lastConvHash = '';

    // Devam eden sayfalama/model işlemi varsa çakışmadan kısa süre bekle
    if (sidebarPagingBusy || modelOpBusy || sidebarDeleteBusy) {
      await waitUntil(() => !sidebarPagingBusy && !modelOpBusy && !sidebarDeleteBusy, 4500, 100);
    }

    sidebarDeleteBusy = true;
    let failReason = null;
    try {
      await ensureSidebarOpenForScroll();
      await sleep(120);

      // 2. Hedef sohbet satırını bul (ekran dışındaysa yukarı/aşağı tarayarak DOM'a getir)
      let targetEl = findRawSidebarConversationElement(cleanId);
      if (!targetEl) {
        const scrollers = findSidebarScrollContainers();
        const savedTops = scrollers.map((sc) => (sc ? sc.scrollTop : 0));
        for (const sc of scrollers) {
          if (sc) sc.scrollTop = 0;
        }
        await sleep(120);
        targetEl = findRawSidebarConversationElement(cleanId);
        for (let step = 0; !targetEl && step < 12; step++) {
          scrollSidebarDownStep(false);
          await sleep(120);
          targetEl = findRawSidebarConversationElement(cleanId);
        }
        if (!targetEl) {
          scrollers.forEach((sc, i) => {
            if (sc) sc.scrollTop = savedTops[i] || 0;
          });
        }
      }

      if (!targetEl) {
        failReason = 'stage=row_not_found';
      } else {
        const row = findSingleConversationRow(targetEl) || targetEl;
        try {
          row.scrollIntoView({ block: 'center', behavior: 'instant' });
        } catch (_) {}
        await sleep(80);

        // Hover-gizli 3 nokta butonunu uyandır
        dispatchHoverEvents(row);
        dispatchHoverEvents(targetEl);
        await sleep(140);

        let menuBtn = findRowActionMenuButton(targetEl);
        if (!menuBtn) {
          dispatchHoverEvents(row);
          await sleep(180);
          menuBtn = findRowActionMenuButton(targetEl);
        }

        if (!menuBtn) {
          failReason = 'stage=menu_btn_not_found';
        } else {
          const beforeOverlays = new Set(collectOpenContextOverlays());
          clickSingleElement(menuBtn);

          let openedMenu = null;
          await waitUntil(() => {
            const ctrlId = menuBtn.getAttribute && menuBtn.getAttribute('aria-controls');
            if (ctrlId) {
              const controlled = findElementByIdDeep(ctrlId);
              if (controlled && isElementUsable(controlled, false)) {
                openedMenu = controlled;
                return true;
              }
            }
            const cur = collectOpenContextOverlays();
            for (let i = cur.length - 1; i >= 0; i--) {
              if (!beforeOverlays.has(cur[i]) && findDeleteMenuItemInOverlay(cur[i])) {
                openedMenu = cur[i];
                return true;
              }
            }
            for (let i = cur.length - 1; i >= 0; i--) {
              if (findDeleteMenuItemInOverlay(cur[i])) {
                openedMenu = cur[i];
                return true;
              }
            }
            return false;
          }, 1100, 60);

          const deleteItem = openedMenu ? findDeleteMenuItemInOverlay(openedMenu) : null;
          if (!deleteItem) {
            failReason = 'stage=delete_item_not_found';
          } else {
            clickSingleElement(deleteItem);

            // 3. Onay penceresini (confirmation dialog) bekle ve asıl Sil/Delete onay butonuna bas
            let confirmBtn = null;
            await waitUntil(() => {
              confirmBtn = findConfirmDeleteButtonInDialogs();
              return !!confirmBtn;
            }, 1400, 60);

            if (confirmBtn) {
              clickSingleElement(confirmBtn);
            }

            // 4. Öğenin Gemini DOM'undan GERÇEKTEN kaybolmasını doğrula (readback verification)
            const vanished = await waitUntil(() => {
              return !findRawSidebarConversationElement(cleanId);
            }, 3800, 120);

            if (!vanished) {
              failReason = confirmBtn ? 'stage=dom_still_present' : 'stage=confirm_btn_not_found';
            }
          }
        }
      }

      if (!failReason) {
        // Silme DOM'da kesin doğrulandı: tombstone korunur, önbellek temizlenir ve güncel liste yayınlanır
        discoveredConversations = discoveredConversations.filter((c) => c && c.id !== cleanId);
        lastConvHash = '';
        emitDiscoveredConversations(sidebarHasMoreKnown);
        post({
          type: 'conversation_delete_result',
          remote_id: cleanId,
          succeeded: true,
          reason: null
        });
      } else {
        // Açık kalmış menü/dialog varsa temizce kapat
        try {
          document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', code: 'Escape', bubbles: true }));
        } catch (_) {}
        deletedConversationIds.delete(cleanId);
        post({
          type: 'conversation_delete_result',
          remote_id: cleanId,
          succeeded: false,
          reason: failReason
        });
      }
    } catch (err) {
      deletedConversationIds.delete(cleanId);
      post({
        type: 'conversation_delete_result',
        remote_id: cleanId,
        succeeded: false,
        reason: 'stage=exception ' + String(err && err.message ? err.message : err)
      });
    } finally {
      sidebarDeleteBusy = false;
    }
  }

  function isSidebarCurrentlyOpen() {
    try {
      const candidates = collectSidebarConversationCandidates();
      for (let i = 0; i < Math.min(candidates.length, 6); i++) {
        const r = candidates[i].getBoundingClientRect ? candidates[i].getBoundingClientRect() : null;
        if (r && r.width > 40 && r.height > 12 && r.right > 24 && r.left < 460) {
          return true;
        }
      }
      const markers = queryAllDeep('button, a, h2, h3, nav, [role="navigation"]', document);
      for (let i = 0; i < markers.length; i++) {
        const el = markers[i];
        if (isInsideChatTurnOrComposer(el)) continue;
        const r = el.getBoundingClientRect ? el.getBoundingClientRect() : null;
        if (!r || r.width < 40 || r.height < 14 || r.right <= 24 || r.left > 380 || r.width > 540) {
          continue;
        }
        const label = extractCleanTextLines(el).join(' ').trim().toLocaleLowerCase('tr-TR');
        if (/^(yeni sohbet|new chat|tümü|all|все|not defterleri|notebooks|kitaplık|library)$/.test(label)) {
          return true;
        }
      }
    } catch (_) {}
    return false;
  }

  async function ensureAllChatsSectionExpanded() {
    try {
      const buttons = queryAllDeep('button, [role="button"]', document);
      for (let i = 0; i < buttons.length; i++) {
        const btn = buttons[i];
        if (!btn || isInsideChatTurnOrComposer(btn)) continue;
        if (btn.getAttribute('aria-expanded') !== 'false') continue;
        const r = btn.getBoundingClientRect ? btn.getBoundingClientRect() : null;
        if (!r || r.width < 32 || r.width > 420 || r.left > 380 || r.right <= 24) continue;
        const label = extractCleanTextLines(btn).join(' ').trim().toLocaleLowerCase('tr-TR');
        if (/^(tümü|all|все|sohbetler|chats|recent)$/.test(label)) {
          btn.click();
          await sleep(220);
          return true;
        }
      }
    } catch (_) {}
    return false;
  }

  async function ensureSidebarOpenForScroll() {
    if (!isSidebarCurrentlyOpen()) {
      const toggle = findSidebarToggleButton();
      if (toggle) {
        try { toggle.click(); } catch (_) {}
        await waitUntil(() => isSidebarCurrentlyOpen(), 750, 75);
      }
    }
    await ensureAllChatsSectionExpanded();
    return isSidebarCurrentlyOpen();
  }

  /// Öğenin `scrollTop` değeri değiştirildiğinde GERÇEKTEN kaydığını kanıtlar
  /// (`overflow: visible/hidden` yüzünden sahte `scrollHeight > clientHeight` veren kapsayıcıları eler).
  function verifyElementActuallyScrolls(el) {
    if (!el || (el.scrollHeight || 0) <= (el.clientHeight || 0) + 8) return false;
    try {
      const orig = el.scrollTop;
      const maxScroll = Math.max(0, el.scrollHeight - el.clientHeight);
      if (maxScroll <= 4) return false;
      const probe = orig < maxScroll - 4 ? Math.min(maxScroll, orig + 14) : Math.max(0, orig - 14);
      el.scrollTop = probe;
      const moved = Math.abs(el.scrollTop - orig) >= 1;
      el.scrollTop = orig;
      return moved;
    } catch (_) {
      return false;
    }
  }

  function wrapsMainChatContent(el) {
    if (!el || !el.querySelector) return false;
    try {
      return !!el.querySelector(
        'user-query, model-response, rich-textarea, [data-test-id="user-query"], [data-test-id="model-response"]'
      );
    } catch (_) {
      return false;
    }
  }

  /// Güncel `lr26` ve klasik Gemini arayüzlerindeki gerçek sol çekmece kaydırma kapsayıcısını
  /// geometri + içerik + `scrollTop` hareket testiyle kanıtlayarak bulur.
  function findSidebarScrollContainers() {
    const candidates = [];
    const seen = new Set();

    const consider = (el, depthHint) => {
      if (!el || seen.has(el) || el === document.body || el === document.documentElement) return;
      if (isInsideChatTurnOrComposer(el)) return;
      if (wrapsMainChatContent(el)) return;
      try {
        const rect = el.getBoundingClientRect ? el.getBoundingClientRect() : null;
        // Ana sohbet alanını dışla; gerçek sol çekmece dar sol sütundur (x < 420, 120 <= w <= 560, h >= 120)
        if (!rect || rect.width < 120 || rect.width > 560 || rect.height < 120 || rect.left > 420 || rect.right <= 24) {
          return;
        }
        const view = (el.ownerDocument && el.ownerDocument.defaultView) || window;
        const st = view.getComputedStyle(el);
        const oy = (st.overflowY || st.overflow || '').toLowerCase();
        const hasScrollStyle = oy.includes('auto') || oy.includes('scroll') || oy.includes('overlay');
        const overflowPx = (el.scrollHeight || 0) - (el.clientHeight || 0);
        const hasOverflow = overflowPx > 8 && (el.clientHeight || 0) >= 100;
        if (!hasOverflow && !(hasScrollStyle && (el.scrollHeight || 0) > 180)) return;

        seen.add(el);
        const provenScrollable = hasOverflow && verifyElementActuallyScrolls(el);
        const txtSample = (el.textContent || '').slice(0, 800).toLocaleLowerCase('tr-TR');
        const wrapsHeaderSections =
          /(kitaplık|library|resimler|images|not defterleri|notebooks|yeni sohbet|new chat)/.test(txtSample) &&
          /(tümü|all|все)/.test(txtSample);
        const hasConvs = !!(el.querySelector && el.querySelector('a[href*="/app/"], [data-test-id="conversation"], [data-test-id="conversation-item"], [data-conversation-id]'));
        const tag = (el.tagName || '').toLowerCase();
        const isInfiniteScroller = tag === 'infinite-scroller' || (el.getAttribute && el.getAttribute('role') === 'navigation');
        const score =
          (provenScrollable ? 3000 : 0) +
          (hasConvs ? 1200 : 0) +
          (wrapsHeaderSections ? 800 : 0) +
          (isInfiniteScroller ? 220 : 0) +
          (hasOverflow ? 250 : 0) +
          (hasScrollStyle ? 150 : 0) +
          Math.min(overflowPx, 3000) * 0.15 +
          depthHint * 10;
        candidates.push({ el, score, overflowPx, provenScrollable, hasConvs });
      } catch (_) {}
    };

    // 1. İlk ve son sohbet öğesinden yukarı doğru 32 katman boyunca tüm sol çekmece atalarını tara
    const convItems = collectSidebarConversationCandidates();
    const anchorItems = [];
    if (convItems.length > 0) anchorItems.push(convItems[0]);
    if (convItems.length > 1) anchorItems.push(convItems[convItems.length - 1]);
    for (const anchor of anchorItems) {
      let cur = parentAcrossShadow(anchor);
      for (let depth = 1; depth <= 32 && cur && cur !== document.body && cur !== document.documentElement; depth++) {
        consider(cur, depth);
        cur = parentAcrossShadow(cur);
      }
    }

    // 2. "Kitaplık / Resimler / Not defterleri / Tümü / Yeni sohbet" başlıklarını saran sol çekmece atalarını tara
    const sectionLabels = queryAllDeep('button, a, h2, h3, span', document);
    let labelHits = 0;
    for (let i = 0; i < sectionLabels.length; i++) {
      const el = sectionLabels[i];
      if (isInsideChatTurnOrComposer(el)) continue;
      const r = el.getBoundingClientRect ? el.getBoundingClientRect() : null;
      if (!r || r.width < 16 || r.width > 420 || r.left > 380 || r.right <= 24) continue;
      const txt = extractCleanTextLines(el).join(' ').trim().toLocaleLowerCase('tr-TR');
      if (/^(kitaplık|library|resimler|images|not defterleri|notebooks|tümü|all|все|библиотека|yeni sohbet|new chat)$/.test(txt)) {
        let p = parentAcrossShadow(el);
        for (let d = 1; d <= 20 && p && p !== document.body && p !== document.documentElement; d++) {
          consider(p, d + 4);
          p = parentAcrossShadow(p);
        }
        labelHits++;
        if (labelHits >= 5) break;
      }
    }

    // 3. Klasik ve Shadow DOM sol menü kaydırıcı adayları
    const fallbackSels = [
      'infinite-scroller',
      '[role="navigation"]',
      '.overflow-container',
      '.sidenav-with-history-container',
      '[data-test-id="all-conversations"]',
      'conversations-list',
      'side-navigation-content',
      'side-navigation-v2',
      'mat-sidenav'
    ];
    for (const sel of fallbackSels) {
      queryAllDeep(sel, document).forEach((fb) => consider(fb, 2));
    }

    // 4. Tüm belgede sol şeritte (x < 420, 120 <= w <= 560) gerçekten taşan StyleX/React kapsayıcılarını tara
    if (!candidates.some((c) => c.provenScrollable)) {
      const allNodes = queryAllDeep('div, section, ul, aside, nav, infinite-scroller', document);
      for (let i = 0; i < allNodes.length; i++) {
        const n = allNodes[i];
        if ((n.scrollHeight || 0) > (n.clientHeight || 0) + 8) {
          consider(n, 3);
        }
      }
    }

    candidates.sort((a, b) => b.score - a.score);
    // Gerçekten scrollTop hareketi kanıtlanmış kapsayıcı varsa sahte kapsayıcıları öne alma
    const provenOnly = candidates.filter((c) => c.provenScrollable);
    const ordered = provenOnly.length > 0 ? provenOnly : candidates;
    return ordered.map((c) => c.el);
  }

  function findSidebarScrollContainer() {
    const list = findSidebarScrollContainers();
    return list.length > 0 ? list[0] : null;
  }

  function getMaxSidebarScrollHeight(scrollers) {
    let maxH = 0;
    for (const sc of scrollers) {
      if (sc && sc.scrollHeight > maxH) maxH = sc.scrollHeight;
    }
    return maxH;
  }

  function clickSidebarShowMore() {
    const convs = collectSidebarConversationCandidates();
    let lastConvBottom = null;
    if (convs.length > 0) {
      const lr = convs[convs.length - 1].getBoundingClientRect
        ? convs[convs.length - 1].getBoundingClientRect()
        : null;
      if (lr && lr.height > 0) lastConvBottom = lr.bottom;
    }

    const btns = queryAllDeep('button, [role="button"]', document).filter(
      (btn) =>
        !isInsideChatTurnOrComposer(btn) &&
        !btn.disabled &&
        btn.getAttribute('aria-disabled') !== 'true' &&
        !closestAcrossShadow(btn, 'footer, [data-test-id*="account" i], [data-test-id*="profile" i]')
    );
    for (const btn of btns) {
      const r = btn.getBoundingClientRect ? btn.getBoundingClientRect() : null;
      if (!r || r.width < 20 || r.width > 420 || r.height < 12 || r.left > 420 || r.right <= 24) continue;

      const testId = btn.getAttribute('data-test-id') || '';
      const lines = extractCleanTextLines(btn);
      const joined = lines.join(' ').trim().toLocaleLowerCase('tr-TR');
      const isExplicitLoadMore =
        testId === 'load-more-button' ||
        testId === 'show-more-button' ||
        /^(daha fazla sohbet|daha fazlasını yükle|show more chats|load more|load more conversations)$/i.test(joined);
      // Üst menüdeki "more_horiz Daha fazla" (Not defterleri üstü) menü düğmesine ASLA yanlışlıkla basma!
      const isGenericBottomMore =
        /^(daha fazla|daha fazla göster|daha fazlasını göster|tümünü göster|show more|more|показать больше|показать ещё|ещё|еще)$/i.test(joined) &&
        !hasIconKeyword(btn, /more_horiz/i) &&
        lastConvBottom !== null &&
        r.top >= lastConvBottom - 24;

      if (isExplicitLoadMore || isGenericBottomMore) {
        try {
          btn.scrollIntoView({ block: 'center', behavior: 'instant' });
          btn.click();
        } catch (_) {}
        return true;
      }
    }
    return false;
  }

  function scrollLastItemAndSentinelIntoView() {
    const links = collectSidebarConversationCandidates();
    if (links.length === 0) return;
    const last = links[links.length - 1];
    try {
      last.scrollIntoView({ block: 'end', behavior: 'instant' });
      const row = findSingleConversationRow(last) || last;
      const nextSib = row && row.nextElementSibling;
      if (nextSib && !isInsideChatTurnOrComposer(nextSib) && isElementInLeftSidebarBand(nextSib)) {
        nextSib.scrollIntoView({ block: 'end', behavior: 'instant' });
      }
    } catch (_) {}
  }

  function dispatchRealScrollEvents(el) {
    if (!el) return;
    try {
      el.dispatchEvent(new Event('scroll', { bubbles: true }));
      el.dispatchEvent(new Event('scroll', { bubbles: false }));
      el.dispatchEvent(new Event('scrollend', { bubbles: false }));
      el.dispatchEvent(new WheelEvent('wheel', { deltaY: 640, deltaMode: 0, bubbles: true, cancelable: true }));
    } catch (_) {}
  }

  function scrollSidebarDownStep(jumpToBottom) {
    const scrollers = findSidebarScrollContainers();
    let moved = false;

    for (const sc of scrollers) {
      if (!sc) continue;
      const prevTop = sc.scrollTop;
      const step = Math.max(Math.round((sc.clientHeight || 500) * 0.65), 280);
      if (jumpToBottom) {
        sc.scrollTop = sc.scrollHeight;
      } else if (typeof sc.scrollBy === 'function') {
        try {
          sc.scrollBy({ top: step, left: 0, behavior: 'instant' });
        } catch (_) {
          sc.scrollTop = Math.min(sc.scrollHeight, prevTop + step);
        }
      } else {
        sc.scrollTop = Math.min(sc.scrollHeight, prevTop + step);
      }
      dispatchRealScrollEvents(sc);
      if (Math.abs(sc.scrollTop - prevTop) >= 1) {
        moved = true;
      }
    }

    scrollLastItemAndSentinelIntoView();
    return { moved, scrollers };
  }

  function isSidebarAtBottom(scrollers) {
    if (!scrollers || scrollers.length === 0) return false;
    const checkCount = Math.min(scrollers.length, 3);
    for (let i = 0; i < checkCount; i++) {
      const sc = scrollers[i];
      if (!sc || (sc.scrollHeight || 0) <= (sc.clientHeight || 0) + 8) continue;
      if ((sc.scrollTop + sc.clientHeight) < (sc.scrollHeight - 18)) {
        return false;
      }
    }
    return true;
  }

  function getNetworkActivityCountSince(perfBefore, netBefore) {
    let perfCount = 0;
    try {
      if (typeof performance !== 'undefined' && typeof performance.getEntriesByType === 'function') {
        const entries = performance.getEntriesByType('resource');
        for (let i = perfBefore; i < entries.length; i++) {
          const e = entries[i];
          if (e && (e.initiatorType === 'fetch' || e.initiatorType === 'xmlhttprequest')) {
            perfCount++;
          }
        }
      }
    } catch (_) {}
    const hookCount = Math.max(0, bridgeNetActivityCount - netBefore);
    return Math.max(perfCount, hookCount);
  }

  function hasSidebarLoadingSpinner() {
    const spinners = queryAllDeep(
      'mat-progress-spinner, [role="progressbar"], .loading-spinner, [data-test-id*="loading" i]',
      document
    );
    for (const sp of spinners) {
      if (isInsideChatTurnOrComposer(sp)) continue;
      if (!isElementInLeftSidebarBand(sp)) continue;
      if (isElementUsable(sp, false)) return true;
    }
    return false;
  }

  /// Dış sol çekmeceyi kaldığı konumdan kademeli olarak gerçek en dibe indirir;
  /// sanal (virtualized) listelerde ara öğeler atlanmaz ve sentinel görünür alana girer.
  async function driveSidebarToTrueBottom() {
    let anyMoved = false;
    for (let step = 0; step < 10; step++) {
      const scrollers = findSidebarScrollContainers();
      if (scrollers.length === 0) break;
      const beforeTop = scrollers[0].scrollTop;
      const beforeH = scrollers[0].scrollHeight;
      const res = scrollSidebarDownStep(step >= 7);
      if (res.moved) anyMoved = true;
      mergeVisibleIntoDiscovered(false);
      await sleep(95);
      const after = findSidebarScrollContainers();
      const atBottom = isSidebarAtBottom(after);
      const moved = after.length > 0 && (Math.abs(after[0].scrollTop - beforeTop) > 2 || after[0].scrollHeight > beforeH + 8);
      if (moved) anyMoved = true;
      if (atBottom && !moved) break;
    }
    mergeVisibleIntoDiscovered(false);
    return anyMoved;
  }

  /// En dipte beklerken Chromium IntersectionObserver ve scroll dinleyicilerini yeniden
  /// ateşlemek için çekmeceyi 140px yukarı çekip kademeli tekrar en dibe vurur.
  async function nudgeSidebarBottom() {
    let showMoreFound = false;
    const scrollers = findSidebarScrollContainers();
    for (const sc of scrollers) {
      if (!sc || sc.scrollHeight <= sc.clientHeight + 8) continue;
      sc.scrollTop = Math.max(0, sc.scrollHeight - sc.clientHeight - 140);
      dispatchRealScrollEvents(sc);
    }
    await sleep(100);
    if (clickSidebarShowMore()) showMoreFound = true;
    const midRes = scrollSidebarDownStep(false);
    await sleep(75);
    const endRes = scrollSidebarDownStep(true);
    return { moved: midRes.moved || endRes.moved, showMoreFound };
  }

  /// Hiçbir sohbet başlığı, sohbet ID'si veya kişisel veri içermeyen saf teknik sayfalama teşhis özeti.
  function buildSidebarPaginationDiagnostic(sidebarOpen, anyMoved, showMoreFound, netCount) {
    try {
      const scrollers = findSidebarScrollContainers();
      const sc = scrollers.length > 0 ? scrollers[0] : null;
      const tag = sc ? (sc.tagName || 'NONE') : 'NONE';
      const top = sc ? Math.round(sc.scrollTop || 0) : 0;
      const sh = sc ? Math.round(sc.scrollHeight || 0) : 0;
      const ch = sc ? Math.round(sc.clientHeight || 0) : 0;
      const proven = sc ? verifyElementActuallyScrolls(sc) : false;
      const visState = (typeof document !== 'undefined' && document.visibilityState) ? document.visibilityState : 'unknown';
      const networkFired = netCount > 0;
      const rawAppLinks = queryAllDeep('a[href*="/app/"]', document).length;
      const safeRoute = (location.pathname || '/').replace(/\/app\/[a-zA-Z0-9_-]{4,}/g, '/app/:id');
      const scSummary = scrollers.slice(0, 3).map((el) => {
        const t = el.tagName || 'EL';
        const p = verifyElementActuallyScrolls(el) ? 1 : 0;
        return `${t}(p=${p},${Math.round(el.scrollTop || 0)}/${Math.round(el.scrollHeight || 0)}/${Math.round(el.clientHeight || 0)})`;
      }).join(';');
      return `sidebar_open=${sidebarOpen} found_count=${discoveredConversations.length} raw_a_app=${rawAppLinks} route=${safeRoute} scroll_el_tag=${tag} proven=${proven} scroll=${top}/${sh}/${ch} moved=${anyMoved} show_more_found=${showMoreFound} visibilityState=${visState} network_fired=${networkFired}(${netCount}) vp=${window.innerWidth}x${window.innerHeight} scrollers=[${scSummary}]`;
    } catch (_) {
      return `sidebar_open=${sidebarOpen} found_count=${discoveredConversations.length} diag_err=1`;
    }
  }

  function emitDiscoveredConversations(hasMore) {
    const items = getOrderedDiscoveredConversations();
    if (items.length === 0) return;
    const hash = (hasMore ? '1|' : '0|') + JSON.stringify(items);
    if (hash !== lastConvHash) {
      lastConvHash = hash;
      post({ type: 'conversations', items, has_more: hasMore });
    }
  }

  let sidebarPagingBusy = false;
  let initialHistoryHydrated = false;
  let sidebarHasMoreKnown = true;
  let lastSidebarScrollTop = 0;

  function captureSidebarScrollTop() {
    const scrollers = findSidebarScrollContainers();
    let maxTop = 0;
    for (let i = 0; i < scrollers.length; i++) {
      const t = scrollers[i] ? (scrollers[i].scrollTop || 0) : 0;
      if (t > maxTop) maxTop = t;
    }
    if (maxTop > lastSidebarScrollTop) {
      lastSidebarScrollTop = maxTop;
    }
    return maxTop;
  }

  function scrollSidebarBackToTop() {
    const scrollers = findSidebarScrollContainers();
    for (let i = 0; i < scrollers.length; i++) {
      if (scrollers[i]) {
        scrollers[i].scrollTop = 0;
        try {
          scrollers[i].dispatchEvent(new Event('scroll', { bubbles: true }));
        } catch (_) {}
      }
    }
  }

  async function forceRefreshConversationsFromTop() {
    if (sidebarPagingBusy) {
      await waitUntil(() => !sidebarPagingBusy, 2800, 90);
    }
    discoveredConversations = [];
    lastSidebarScrollTop = 0;
    lastConvHash = '';
    initialHistoryHydrated = false;
    sidebarHasMoreKnown = true;
    await ensureSidebarOpenForScroll();
    scrollSidebarBackToTop();
    await sleep(140);
    mergeVisibleIntoDiscovered(true);
    emitDiscoveredConversations(true);
    await hydrateInitialConversations(INITIAL_HISTORY_TARGET);
  }

  function syncConversations() {
    try {
      const scroller = findSidebarScrollContainer();
      const nearTop = !scroller || scroller.scrollTop <= 24;
      mergeVisibleIntoDiscovered(nearTop);

      if (discoveredConversations.length === 0) {
        ensureSideNavHydrated();
        return;
      }

      emitDiscoveredConversations(sidebarHasMoreKnown);

      // İlk yüklemede en az 50 sohbet dolana kadar ana sol çekmeceyi adım adım aşağı kaydırarak hidrate et
      if (!initialHistoryHydrated && discoveredConversations.length < INITIAL_HISTORY_TARGET && !sidebarPagingBusy) {
        hydrateInitialConversations(INITIAL_HISTORY_TARGET);
      }
    } catch (_) {}
  }

  async function hydrateInitialConversations(minTarget) {
    if (sidebarPagingBusy) return;
    sidebarPagingBusy = true;
    try {
      await ensureSidebarOpenForScroll();
      await sleep(220);

      // İlk açılışta en üstten başla ki 5 sabitlenmiş + hemen altındaki sohbetler birebir 0..N sırasıyla yakalansın
      const topScrollers = findSidebarScrollContainers();
      for (const sc of topScrollers) {
        if (sc) sc.scrollTop = 0;
      }
      await sleep(100);
      mergeVisibleIntoDiscovered(true);
      emitDiscoveredConversations(true);

      let stagnantRounds = 0;
      let trulyExhausted = false;
      for (let round = 0; round < 28 && discoveredConversations.length < minTarget && stagnantRounds < 4; round++) {
        const prevSize = discoveredConversations.length;
        const scrollersBefore = findSidebarScrollContainers();
        const prevMaxH = getMaxSidebarScrollHeight(scrollersBefore);

        if (stagnantRounds >= 1) {
          await nudgeSidebarBottom();
        } else {
          clickSidebarShowMore();
          scrollSidebarDownStep(false);
        }

        const progressed = await waitUntil(() => {
          mergeVisibleIntoDiscovered(false);
          if (discoveredConversations.length > prevSize) return true;
          const curMaxH = getMaxSidebarScrollHeight(findSidebarScrollContainers());
          return curMaxH > prevMaxH + 20;
        }, 1250, 140);

        mergeVisibleIntoDiscovered(false);
        const curScrollers = findSidebarScrollContainers();
        const grew =
          progressed &&
          (discoveredConversations.length > prevSize || getMaxSidebarScrollHeight(curScrollers) > prevMaxH + 20);
        if (grew) {
          stagnantRounds = 0;
          emitDiscoveredConversations(true);
        } else if (isSidebarAtBottom(curScrollers) && !hasSidebarLoadingSpinner()) {
          stagnantRounds++;
        } else {
          await sleep(220);
        }
      }

      if (discoveredConversations.length < minTarget && stagnantRounds >= 4) {
        trulyExhausted = isSidebarAtBottom(findSidebarScrollContainers()) && !hasSidebarLoadingSpinner();
      }

      initialHistoryHydrated = true;
      captureSidebarScrollTop();
      sidebarHasMoreKnown = discoveredConversations.length >= minTarget || !trulyExhausted;

      // Hidrasyon bittiğinde sol çekmeceyi en üste geri al ve canlı üst sırayı (`rect.top`)
      // tek yetkili kaynak olarak son kez kilitle; derin chunk'lar altta korunur ve sonraki
      // `loadMoreConversations` kaldığı `lastSidebarScrollTop` konumundan anında devam eder.
      scrollSidebarBackToTop();
      await sleep(120);
      mergeVisibleIntoDiscovered(true);

      if (discoveredConversations.length > 0) {
        lastConvHash = '';
        emitDiscoveredConversations(sidebarHasMoreKnown);
      }
    } catch (_) {
    } finally {
      sidebarPagingBusy = false;
    }
  }

  async function loadMoreConversations(requestId) {
    // İlk hidrasyon devam ediyorsa boş yanıt dönüp has_more'u kapatmak yerine kilidin bitmesini bekle
    if (sidebarPagingBusy) {
      await waitUntil(() => !sidebarPagingBusy, 5000, 100);
      if (sidebarPagingBusy) {
        post({
          type: 'conversations_page',
          request_id: requestId,
          items: getOrderedDiscoveredConversations(),
          added_count: 0,
          has_more: true,
          diagnostic: 'sidebar_paging_busy_timeout'
        });
        return;
      }
    }

    sidebarPagingBusy = true;
    try {
      // 1. Önce sol çekmecenin gerçekten açık olduğunu doğrula (DPI daralması yüzünden kapalıysa aç!)
      const sidebarOpen = await ensureSidebarOpenForScroll();
      const perfBefore = (typeof performance !== 'undefined' && typeof performance.getEntriesByType === 'function')
        ? performance.getEntriesByType('resource').length
        : 0;
      const netBefore = bridgeNetActivityCount;
      const beforeCount = discoveredConversations.length;
      let addedTotal = 0;
      let stagnantAtBottom = 0;
      let anyMoved = false;
      let showMoreFound = false;

      // Üste dönülmüşse önceki sayfalama derinliğine anında atla ki chunk-by-chunk akışı beklemesin
      if (lastSidebarScrollTop > 40) {
        const resumeScrollers = findSidebarScrollContainers();
        for (let i = 0; i < resumeScrollers.length; i++) {
          const sc = resumeScrollers[i];
          if (!sc || sc.scrollHeight <= sc.clientHeight + 8) continue;
          const targetTop = Math.min(sc.scrollHeight - sc.clientHeight, lastSidebarScrollTop);
          if (targetTop > sc.scrollTop + 8) {
            sc.scrollTop = targetTop;
            dispatchRealScrollEvents(sc);
            anyMoved = true;
          }
        }
        await sleep(85);
        mergeVisibleIntoDiscovered(false);
      }

      if (clickSidebarShowMore()) showMoreFound = true;
      // 2. Kaldığımız yerden kademeli olarak gerçek en dibe in (asla scrollTop=0'a sıfırlama!)
      if (await driveSidebarToTrueBottom()) anyMoved = true;
      addedTotal = discoveredConversations.length - beforeCount;

      // 3. Gerçek en dipte en az 4 ardışık bekleme/dürtme denemesi (~4+ sn) yapmadan has_more=false dönme
      for (let attempt = 0; attempt < 14 && addedTotal < 24 && stagnantAtBottom < 4; attempt++) {
        const stepBefore = discoveredConversations.length;
        const prevMaxH = getMaxSidebarScrollHeight(findSidebarScrollContainers());
        const netBeforeStep = getNetworkActivityCountSince(perfBefore, netBefore);

        if (stagnantAtBottom >= 1) {
          const nudge = await nudgeSidebarBottom();
          if (nudge.moved) anyMoved = true;
          if (nudge.showMoreFound) showMoreFound = true;
        } else {
          if (clickSidebarShowMore()) showMoreFound = true;
          const stepRes = scrollSidebarDownStep(false);
          if (stepRes.moved) anyMoved = true;
        }

        const progressed = await waitUntil(() => {
          mergeVisibleIntoDiscovered(false);
          if (discoveredConversations.length > stepBefore) return true;
          const curMaxH = getMaxSidebarScrollHeight(findSidebarScrollContainers());
          return curMaxH > prevMaxH + 20;
        }, 1050, 140);

        mergeVisibleIntoDiscovered(false);
        const curScrollers = findSidebarScrollContainers();
        const nowAdded = discoveredConversations.length - beforeCount;
        const heightGrew = getMaxSidebarScrollHeight(curScrollers) > prevMaxH + 20;
        const stepNetDelta = getNetworkActivityCountSince(perfBefore, netBefore) - netBeforeStep;

        if (progressed && (discoveredConversations.length > stepBefore || heightGrew)) {
          addedTotal = nowAdded;
          stagnantAtBottom = 0;
        } else if (stepNetDelta > 0) {
          // Ağ isteği yeni ateşlendi -> yanıtın DOM'a düşmesi için ek süre ver
          await waitUntil(() => {
            mergeVisibleIntoDiscovered(false);
            return discoveredConversations.length > stepBefore;
          }, 900, 120);
          addedTotal = discoveredConversations.length - beforeCount;
          if (addedTotal > nowAdded) {
            stagnantAtBottom = 0;
          } else if (isSidebarAtBottom(curScrollers) && !hasSidebarLoadingSpinner()) {
            stagnantAtBottom++;
          }
        } else if (isSidebarAtBottom(curScrollers) && !hasSidebarLoadingSpinner()) {
          stagnantAtBottom++;
        } else {
          if (await driveSidebarToTrueBottom()) anyMoved = true;
          addedTotal = discoveredConversations.length - beforeCount;
          if (addedTotal > nowAdded) {
            stagnantAtBottom = 0;
          } else {
            await sleep(240);
          }
        }
      }

      captureSidebarScrollTop();
      const items = getOrderedDiscoveredConversations();
      const totalNetCount = getNetworkActivityCountSince(perfBefore, netBefore);
      const confirmedExhausted =
        addedTotal === 0 &&
        stagnantAtBottom >= 4 &&
        isSidebarAtBottom(findSidebarScrollContainers()) &&
        !hasSidebarLoadingSpinner();
      const hasMore = !confirmedExhausted;
      sidebarHasMoreKnown = hasMore;
      if (items.length > 0) {
        lastConvHash = (hasMore ? '1|' : '0|') + JSON.stringify(items);
      }
      const diagnostic = addedTotal === 0
        ? buildSidebarPaginationDiagnostic(sidebarOpen, anyMoved, showMoreFound, totalNetCount)
        : null;
      post({
        type: 'conversations_page',
        request_id: requestId,
        items,
        added_count: Math.max(0, addedTotal),
        has_more: hasMore,
        diagnostic
      });
    } catch (_) {
      post({
        type: 'conversations_page',
        request_id: requestId,
        items: getOrderedDiscoveredConversations(),
        added_count: 0,
        has_more: true,
        diagnostic: buildSidebarPaginationDiagnostic(isSidebarCurrentlyOpen(), false, false, 0)
      });
    } finally {
      sidebarPagingBusy = false;
    }
  }

  // -------------------------------------------------------------------------
  // 4. Geçmiş Sohbet Mesajlarını Yükleme (request_id + Takılma Korumalı Motor)
  // -------------------------------------------------------------------------
  let loadWatchTimer = null;
  let loadMutationObserver = null;
  let loadFallbackNavTimer = null;
  let activeLoadRequestId = 0;

  function stopLoadWatchers() {
    if (loadWatchTimer) { clearInterval(loadWatchTimer); loadWatchTimer = null; }
    if (loadMutationObserver) { loadMutationObserver.disconnect(); loadMutationObserver = null; }
    if (loadFallbackNavTimer) { clearTimeout(loadFallbackNavTimer); loadFallbackNavTimer = null; }
  }

  function extractAllTurnsFromCurrentDom() {
    const turns = [];
    let nodes = queryAllDeep(
      'user-query, model-response, [data-test-id="user-query"], [data-test-id="model-response"], [data-message-author-role="user"], [data-message-author-role="model"]',
      document
    );
    if (nodes.length === 0) {
      nodes = queryAllDeep(
        'user-query-content, response-container, [data-test-id="conversation-turn"]',
        document
      );
    }

    const filtered = nodes.filter(n => !nodes.some(other => other !== n && other.contains(n)));

    for (const node of filtered) {
      const tag = (node.tagName || '').toLowerCase();
      const tid = (node.getAttribute && node.getAttribute('data-test-id')) || '';
      const authorRole = (node.getAttribute && node.getAttribute('data-message-author-role')) || '';
      const isUser =
        tag === 'user-query' ||
        tag === 'user-query-content' ||
        tid === 'user-query' ||
        authorRole === 'user';

      let md = '';
      if (isUser) {
        const textHost =
          (node.querySelector && node.querySelector('.query-text, [data-test-id="query-text"], .user-query-bubble-with-background, p')) ||
          node;
        md = htmlNodeToMarkdown(textHost).replace(/\n{3,}/g, '\n\n').trim();
        if (!md) {
          md = extractCleanTextLines(textHost).join('\n').trim() || extractFlexibleTextLines(node).join('\n').trim();
        }
      } else {
        md = extractResponseMarkdown(node);
        if (!md) {
          md = extractCleanTextLines(node).join('\n').trim();
        }
      }

      const images = extractImagesFromElement(node);
      if (md.length > 0 || images.length > 0) {
        turns.push({ is_user: isUser, markdown: md, images });
      }
    }
    return turns;
  }

  function turnsFingerprint(turns) {
    if (!turns || turns.length === 0) return '';
    const first = turns[0].markdown.slice(0, 64);
    const last = turns[turns.length - 1].markdown.slice(-64);
    return turns.length + '|' + first + '|' + last;
  }

  function observeLoadedConversation(requestId, remoteId, prevFingerprint, requireChange) {
    // Aynı requestId için gözlemci zaten çalışıyorsa sıfırlama (SourceChanged yarışını önle)
    if (activeLoadRequestId === requestId && loadWatchTimer !== null) {
      return;
    }
    stopLoadWatchers();
    activeLoadRequestId = requestId;

    let ticks = 0;
    let onTargetTicks = 0;
    let lastFp = '';
    let stableTicks = 0;
    let directNavTried = false;
    let reloadTried = false;

    const finishSuccess = (turns) => {
      // KURAL: Mevcut bir uzak sohbet için ASLA 0 mesajlı erken ConversationLoaded gönderme!
      if (!turns || turns.length === 0) return false;
      stopLoadWatchers();
      const title = findSidebarTitleForRemoteId(remoteId);
      post({
        type: 'conversation_loaded',
        request_id: requestId,
        remote_id: remoteId,
        title,
        turns
      });
      return true;
    };

    const checkDom = (isTick) => {
      if (requestId !== activeLoadRequestId) {
        stopLoadWatchers();
        return;
      }

      if (isTick) ticks++;

      const curRemote = currentRemoteIdFromUrl();
      if (curRemote !== remoteId) {
        // 450 ms (3 tick) içinde URL hedefe dönmediyse vakit kaybetmeden doğrudan adrese git
        if (!directNavTried && ticks >= 3) {
          directNavTried = true;
          location.assign('https://gemini.google.com/app/' + encodeURIComponent(remoteId));
        }
        if (ticks >= 36) {
          stopLoadWatchers();
          post({
            type: 'conversation_load_failed',
            request_id: requestId,
            remote_id: remoteId,
            reason: 'Sohbet adresine geçiş zaman aşımına uğradı.'
          });
        }
        return;
      }

      if (isTick) onTargetTicks++;

      const turns = extractAllTurnsFromCurrentDom();
      const fp = turnsFingerprint(turns);

      // Yalnızca gerçek user-query / model-response düğümleri oluşup stabilize olunca bildir
      if (turns.length > 0 && (!requireChange || fp !== prevFingerprint || onTargetTicks >= 7)) {
        if (fp === lastFp) {
          if (isTick) stableTicks++;
        } else {
          lastFp = fp;
          stableTicks = 0;
        }
        if (stableTicks >= 2 || onTargetTicks >= 18) {
          finishSuccess(turns);
          return;
        }
      }

      // Hedef URL'de 2.7 saniye boyunca hâlâ hiç mesaj oluşmadıysa bir kez temiz yenileme yap;
      // Rust tarafındaki active_load_target NavigationCompleted ile aynı request_id'yi devralır.
      if (turns.length === 0 && !reloadTried && onTargetTicks >= 18) {
        reloadTried = true;
        stopLoadWatchers();
        location.reload();
        return;
      }

      if (ticks >= 38) {
        if (!finishSuccess(turns)) {
          stopLoadWatchers();
          post({
            type: 'conversation_load_failed',
            request_id: requestId,
            remote_id: remoteId,
            reason: 'Sohbet mesajları zamanında yüklenemedi.'
          });
        }
      }
    };

    if (document.body) {
      loadMutationObserver = new MutationObserver(() => checkDom(false));
      loadMutationObserver.observe(document.body, { childList: true, subtree: true });
    }
    loadWatchTimer = setInterval(() => checkDom(true), 150);
  }

  function selectConversation(requestId, remoteId, forceNavigate) {
    stopLoadWatchers();
    clearUnauthConfirmTimer();
    activeLoadRequestId = requestId;

    const alreadyOnTarget = currentRemoteIdFromUrl() === remoteId;
    if (alreadyOnTarget && !forceNavigate) {
      const existing = extractAllTurnsFromCurrentDom();
      if (existing.length > 0) {
        const title = findSidebarTitleForRemoteId(remoteId);
        post({
          type: 'conversation_loaded',
          request_id: requestId,
          remote_id: remoteId,
          title,
          turns: existing
        });
        return;
      }
      // Aynı URL'deyiz ama DOM henüz boş: SPA hidrasyonunu gözle (gerekirse 2.7 sn'de otomatik reload)
      observeLoadedConversation(requestId, remoteId, '', false);
      return;
    }

    if (alreadyOnTarget && forceNavigate) {
      // Aynı URL'de zorla yenileme istendiyse location.href no-op kalmasın, gerçek reload tetikle
      location.reload();
      return;
    }

    const prevFp = turnsFingerprint(extractAllTurnsFromCurrentDom());
    const link = !forceNavigate
      ? collectSidebarConversationCandidates().find(el => extractConversationIdFromElement(el) === remoteId)
      : null;

    if (link) {
      link.click();
      // İlk tıklama garantisi: 450 ms içinde SPA URL'yi değiştirmezse doğrudan hedef URL'ye git
      loadFallbackNavTimer = setTimeout(() => {
        if (requestId === activeLoadRequestId && currentRemoteIdFromUrl() !== remoteId) {
          location.assign('https://gemini.google.com/app/' + encodeURIComponent(remoteId));
        }
      }, 450);
    } else {
      location.assign('https://gemini.google.com/app/' + encodeURIComponent(remoteId));
    }

    observeLoadedConversation(requestId, remoteId, prevFp, true);
  }

  // -------------------------------------------------------------------------
  // 5. Canlı Model İsimlerini Çekme + Model & Düşünme Düzeyi Canlı Teyit Motoru
  // -------------------------------------------------------------------------
  let lastModelsHash = '';
  let lastActiveModelSeen = '';
  let modelsHydrated = false;
  let modelOpBusy = false;

  const ICON_LIGATURE_RE = /^(check(_small|_circle)?|done|lock(_outline)?|keyboard_arrow_(down|up|left|right)|chevron_(right|left)|expand_(more|less)|arrow_drop_(down|up)|more_(vert|horiz)|keep(_off)?|push_pin|auto_awesome|spark(le|les)?|bolt|stars|tune|info|upgrade|new_releases|verified|workspace_premium|close|add|search|side_nav)$/i;

  function isIconElement(el) {
    if (!el || el.nodeType !== Node.ELEMENT_NODE) return false;
    const tag = el.tagName.toLowerCase();
    if (tag === 'mat-icon' || tag === 'svg' || tag === 'style' || tag === 'script' || tag === 'img') {
      return true;
    }
    if (el.getAttribute('aria-hidden') === 'true') return true;
    const cls = typeof el.className === 'string' ? el.className : '';
    if (/(^|\s)(google-symbols|material-symbols[\w-]*|material-icons[\w-]*|mat-icon|mat-mdc-icon|icon-glyph)(\s|$)/i.test(cls)) {
      return true;
    }
    try {
      const ff = (window.getComputedStyle(el).fontFamily || '').toLowerCase();
      if (ff.includes('material symbols') || ff.includes('google symbols') || ff.includes('material icons')) {
        return true;
      }
    } catch (_) {}
    return false;
  }

  function extractCleanTextLines(root) {
    if (!root) return [];
    const chunks = [];
    const walk = (node) => {
      if (!node) return;
      if (node.nodeType === Node.TEXT_NODE) {
        const t = (node.textContent || '').replace(/\s+/g, ' ').trim();
        if (t) chunks.push(t);
        return;
      }
      if (node.nodeType !== Node.ELEMENT_NODE) return;
      if (isIconElement(node)) return;
      const tag = node.tagName.toLowerCase();
      const isBlock = tag === 'div' || tag === 'p' || tag === 'span' || tag === 'li' || tag === 'br';
      if (tag === 'br') {
        chunks.push('\n');
        return;
      }
      const before = chunks.length;
      for (const child of node.childNodes) {
        walk(child);
      }
      if (isBlock && chunks.length > before) {
        chunks.push('\n');
      }
    };
    walk(root);

    const joined = chunks.join(' ');
    const lines = joined
      .split('\n')
      .map(s => s.replace(/\s+/g, ' ').trim())
      .filter((s) => {
        if (!s) return false;
        if (ICON_LIGATURE_RE.test(s)) return false;
        if (/^[a-z0-9]+(_[a-z0-9]+)+$/.test(s)) return false;
        return true;
      });

    const dedup = [];
    for (const line of lines) {
      if (dedup.length === 0 || dedup[dedup.length - 1] !== line) {
        dedup.push(line);
      }
    }
    return dedup;
  }

  function hasIconKeyword(el, keywordRe) {
    if (!el) return false;
    const iconNodes = el.querySelectorAll('mat-icon, .google-symbols, [class*="material-symbols"], [class*="material-icons"], [aria-hidden="true"]');
    for (const node of iconNodes) {
      const txt = (node.textContent || '').trim();
      const fontIcon = node.getAttribute('fonticon') || node.getAttribute('data-mat-icon-name') || '';
      if (keywordRe.test(txt) || keywordRe.test(fontIcon)) return true;
    }
    return false;
  }

  function isElementUsable(el, strictVisible) {
    if (!el || !el.isConnected) return false;
    if (el.hasAttribute && (el.hasAttribute('hidden') || el.hasAttribute('inert'))) return false;
    try {
      const view = (el.ownerDocument && el.ownerDocument.defaultView) || window;
      const st = view.getComputedStyle(el);
      if (st.display === 'none' || st.visibility === 'hidden') return false;
      // Ekran dışı/gizli WebView2 altında CSS geçişleri geçici opacity:0 veya 0x0 rect dönebilir;
      // strictVisible=false iken öğeyi geometriden dolayı asla eleme!
      if (strictVisible && !document.hidden) {
        if (parseFloat(st.opacity || '1') === 0) return false;
        const r = el.getBoundingClientRect();
        return r.width > 2 && r.height > 2;
      }
      return true;
    } catch (_) {
      return true;
    }
  }

  const CHAT_CONTEXT_MENU_RE = /^(paylaş|sabitle|sabitlemeyi kaldır|yeniden adlandır|okunmadı olarak işaretle|okundu olarak işaretle|sil|sohbeti sil|kopyala|bağlantıyı kopyala|bildir|share|pin|unpin|rename|delete|delete chat|mark as unread|mark as read|copy link|report|поделиться|закрепить|открепить|переименовать|удалить|удалить чат|отметить как непрочитанное)$/i;
  const MODEL_ACTION_BLACKLIST_RE = /^(paylaş|sabitle|sabitlemeyi kaldır|yeniden adlandır|okunmadı olarak işaretle|okundu olarak işaretle|sil|sohbeti sil|kopyala|bağlantıyı kopyala|bildir|share|pin|unpin|rename|delete|delete chat|mark as unread|mark as read|copy link|report|поделиться|закрепить|открепить|переименовать|удалить|удалить чат|отметить как непрочитанное|etkinlik|activity|ayarlar|settings|yardım|yardım merkezi|help|help center|справка|помощь|gizlilik|privacy|oturumu kapat|çıkış yap|sign out|dosya yükle|dosya yükleyin|drive'dan ekle|görüntü oluştur|video oluştur|diğer yüklemeler|diğer araçlar|google'da ara|ekranı paylaş|share screen|поделиться экраном)$/i;
  const THINKING_TRIGGER_RE = /(düşünme\s+düzeyi|thinking\s+level|уровень\s+размышления|уровень\s+мышления)/i;
  const UPGRADE_ROW_RE = /(yükselt|upgrade|обновить\s+план|перейти\s+на)/i;
  const KNOWN_MODEL_WORD_RE = /\b(neon|helium|carbon|argon|flash|pro|ultra|auto|otomatik|авто|thinking|reasoning|hızlı|fast|gemini)\b/i;

  function isChatContextActionLabel(text) {
    const low = (text || '').trim().toLocaleLowerCase('tr-TR');
    return !!low && CHAT_CONTEXT_MENU_RE.test(low);
  }

  function isDisallowedModelActionLabel(text) {
    const low = (text || '').trim().toLocaleLowerCase('tr-TR');
    if (!low || low.includes('@')) return true;
    return MODEL_ACTION_BLACKLIST_RE.test(low);
  }

  function extractFlexibleTextLines(el) {
    if (!el) return [];
    const raw = (el.innerText || el.textContent || '');
    const lines = raw
      .split(/\r?\n/)
      .map(s => s.replace(/\s+/g, ' ').trim())
      .filter((s) => {
        if (!s) return false;
        if (ICON_LIGATURE_RE.test(s)) return false;
        if (/^[a-z0-9]+(_[a-z0-9]+)+$/.test(s)) return false;
        return true;
      });
    const dedup = [];
    for (const line of lines) {
      if (dedup.length === 0 || dedup[dedup.length - 1] !== line) {
        dedup.push(line);
      }
    }
    return dedup;
  }

  function normalizeModelToken(s) {
    return (s || '').trim().toLocaleLowerCase('tr-TR').replace(/\s+/g, ' ');
  }

  function detectThinkingLevelKey(text) {
    const low = normalizeModelToken(text);
    if (!low) return null;
    if (/^(düşük|dusuk|low|низкий)\b/.test(low) || low.includes('hızlı ve verimli') || low.includes('fast and efficient') || low.includes('быстро и эффективно')) {
      return 'low';
    }
    if (/^(orta|medium|средний)\b/.test(low) || low.includes('dengeli') || low.includes('balanced') || low.includes('сбалансирован')) {
      return 'medium';
    }
    if (/^(yüksek|yuksek|high|высокий)\b/.test(low) || low.includes('ekstra kapsamlı') || low.includes('extra thorough') || low.includes('максимальн')) {
      return 'high';
    }
    return null;
  }

  function findComposerContainerFromInput(input) {
    if (!input) return null;
    const ownerDoc = input.ownerDocument || document;
    let container = parentAcrossShadow(input);
    let bestFallback = null;
    for (
      let depth = 0;
      depth < 10 && container && container !== ownerDoc.body && container !== ownerDoc.documentElement;
      depth++
    ) {
      if (isInsideSidebarNav(container)) break;
      const btns = queryAllDeep('button, [role="button"]', container).filter(
        b => isElementUsable(b, false) && !isInsideSidebarNav(b)
      );
      if (btns.length >= 2) {
        const r = container.getBoundingClientRect ? container.getBoundingClientRect() : null;
        if (!r || r.width === 0 || (r.width >= 220 && r.width <= 1320 && r.height <= 520)) {
          bestFallback = container;
          // Model butonu veya en az 3 buton (+, model, mic/send) barındıran ilk ortak kapsayıcıyı seç
          if (
            btns.length >= 3 ||
            btns.some(
              b =>
                b.getAttribute('data-test-id') === 'bard-mode-menu-button' ||
                b.getAttribute('aria-haspopup') === 'menu'
            )
          ) {
            return container;
          }
        }
      }
      container = parentAcrossShadow(container);
    }
    return bestFallback;
  }

  function findModelSwitcherButton() {
    // 1. Öncelik: Kesin ve benzersiz Base UI / Angular seçicileri (Light DOM, Shadow DOM ve same-origin iframe).
    // Bu seçiciler sol menüde bulunmadığı için hiçbir üst kapsayıcı (bard-sidenav vb.) yüzünden elenmez!
    const directSelectors = [
      'button[data-test-id="bard-mode-menu-button"]',
      '[data-test-id="bard-mode-menu-button"]',
      'button[aria-keyshortcuts="Control+Shift+M"]',
      'button[aria-label*="Seçili model" i]',
      'button[aria-label*="Selected model" i]',
      'button[aria-label*="Выбранная модель" i]',
      'bard-mode-switcher button',
      '[data-test-id*="mode-switcher"] button',
      '[data-test-id*="model-switcher"] button',
      'button[aria-label*="Mod seç" i]',
      'button[aria-label*="Switch model" i]',
      'button[aria-label*="Choose model" i]'
    ];
    for (const sel of directSelectors) {
      let directEl = null;
      try { directEl = document.querySelector(sel); } catch (_) {}
      if (directEl && isElementUsable(directEl, false)) {
        return directEl;
      }
      const matches = queryAllDeep(sel, document);
      for (const el of matches) {
        if (isElementUsable(el, false)) {
          return el;
        }
      }
    }

    // 2. Öncelik: Ortadaki yazma kutusu (composer pill) kapsayıcısı içindeki SAĞ taraf model düğmesi
    const input = findComposerInput();
    const composerBox = findComposerContainerFromInput(input);
    if (composerBox) {
      const boxRect = composerBox.getBoundingClientRect ? composerBox.getBoundingClientRect() : null;
      const midX = boxRect && boxRect.width > 0 ? boxRect.left + boxRect.width * 0.42 : 0;
      const btns = queryAllDeep('button, [role="button"]', composerBox).filter(
        b => isElementUsable(b, false) && !isInsideSidebarNav(b)
      );
      let bestBtn = null;
      let bestScore = -1;

      for (const b of btns) {
        const lines = extractCleanTextLines(b);
        const txt = lines[0] || '';
        const aria = (b.getAttribute('aria-label') || '').trim();
        const combined = (txt + ' ' + aria).trim();
        if (!combined) continue;
        if (txt && txt.length > 36) continue;
        if (txt && isDisallowedModelActionLabel(txt)) continue;
        // Sol '+' ekleme, ekran paylaş, mikrofon, gönder, durdur düğmelerini dışla
        if (/^(ekle|add|\+|dosya|upload|ekranı paylaş|share screen|gönder|send|durdur|stop|mikrofon|microphone|mic|canlı|live|ses|voice|araçlar|tools|kapat|close)$/i.test(txt)) {
          continue;
        }
        if (/mikrofon|microphone|gönder|send\s+message|durdur|stop\s+response|dosya\s+yükle|upload\s+file|ekranı\s+paylaş|share\s+screen/i.test(aria)) {
          continue;
        }

        let score = 0;
        if (b.getAttribute('data-test-id') === 'bard-mode-menu-button') score += 30;
        if (b.getAttribute('aria-keyshortcuts') === 'Control+Shift+M') score += 25;
        const hasPopup = b.getAttribute('aria-haspopup');
        if (hasPopup === 'menu' || hasPopup === 'listbox' || hasPopup === 'true') score += 8;
        if (b.hasAttribute('aria-expanded')) score += 6;
        if (b.hasAttribute('aria-controls')) score += 4;
        if (hasIconKeyword(b, /keyboard_arrow_down|arrow_drop_down|expand_more|chevron/i) || b.querySelector('svg')) score += 5;
        if (txt.length >= 2 && txt.length <= 24) score += 4;
        if (KNOWN_MODEL_WORD_RE.test(combined)) score += 10;
        const bRect = b.getBoundingClientRect ? b.getBoundingClientRect() : null;
        if (bRect && bRect.width > 0 && midX > 0 && bRect.left >= midX) score += 5;

        if (score > bestScore) {
          bestScore = score;
          bestBtn = b;
        }
      }
      if (bestBtn && bestScore >= 7) {
        return bestBtn;
      }
    }

    // 3. Öncelik: Sayfa geneli yedek (sidebar dışındaki aria-haspopup="menu" / model isimli butonlar)
    const allButtons = queryAllDeep('button[aria-haspopup], button[aria-expanded], [role="button"][aria-haspopup]', document);
    for (const b of allButtons) {
      if (!isElementUsable(b, false) || isInsideSidebarNav(b)) continue;
      const lines = extractCleanTextLines(b);
      const txt = lines[0] || '';
      const aria = (b.getAttribute('aria-label') || '').trim();
      if (txt && isDisallowedModelActionLabel(txt)) continue;
      if (KNOWN_MODEL_WORD_RE.test(txt + ' ' + aria)) {
        return b;
      }
    }
    return null;
  }

  /// Kişisel veri, query veya hash sızdırmadan yalnızca host+pathname ve temel DOM sayaçlarını döndürür.
  function collectPageDiagTokens() {
    try {
      const safeUrl = ((location && location.host) || '') + ((location && location.pathname) || '');
      const btnCount = queryAllDeep('button, [role="button"]', document).length;
      const inputCount = queryAllDeep(
        'textarea, [contenteditable]:not([contenteditable="false"]), input:not([type="hidden"]), [role="textbox"]',
        document
      ).length;
      const iframeCount = document.querySelectorAll('iframe').length;
      return `url=${safeUrl || 'none'} btns=${btnCount} inputs=${inputCount} iframes=${iframeCount}`;
    } catch (_) {
      return 'url=err btns=? inputs=? iframes=?';
    }
  }

  function extractShortModelLabel(btn) {
    if (!btn) return '';
    // A: Önce butonun görünen temiz metnini oku (ör. <span>Helium</span> / <span>Neon</span>)
    const lines = extractCleanTextLines(btn);
    if (lines.length > 0 && lines[0] && !isDisallowedModelActionLabel(lines[0])) {
      return lines[0];
    }
    // B: Yedek olarak aria-label="Seçili model: Helium" / "Selected model: Neon" biçiminden çıkar
    const aria = (btn.getAttribute('aria-label') || '').trim();
    const m = aria.match(/(?:seçili\s+model|selected\s+model|выбранная\s+модель|model)\s*:\s*([^,\n()]+)/i);
    if (m && m[1]) {
      const candidate = m[1].trim();
      if (candidate && !isDisallowedModelActionLabel(candidate)) {
        return candidate;
      }
    }
    return '';
  }

  /// Kişisel sohbet içeriği veya e-posta içermeyen güvenli composer buton teşhis özeti üretir.
  function collectComposerDiagnosticSummary() {
    try {
      const input = findComposerInput();
      const box = findComposerContainerFromInput(input);
      const sourceRoot = box || document;
      const btns = queryAllDeep('button, [role="button"]', sourceRoot)
        .filter(b => !isInsideSidebarNav(b))
        .slice(0, 14);
      const cleanToken = (s, maxLen) => {
        const v = String(s || '').replace(/[\r\n\t]+/g, ' ').replace(/\s+/g, ' ').trim();
        if (!v || v.includes('@')) return '-';
        return v.length > maxLen ? v.slice(0, maxLen) + '…' : v;
      };
      const items = btns.map((b) => {
        const tag = (b.tagName || '').toUpperCase();
        const role = cleanToken(b.getAttribute('role'), 16);
        const testId = cleanToken(b.getAttribute('data-test-id'), 28);
        const aria = cleanToken(b.getAttribute('aria-label'), 36);
        const popup = cleanToken(b.getAttribute('aria-haspopup'), 12);
        const exp = cleanToken(b.getAttribute('aria-expanded'), 8);
        const txt = cleanToken(extractCleanTextLines(b).join(' '), 24);
        return `${tag}[role=${role},tid=${testId},aria="${aria}",popup=${popup},exp=${exp},txt="${txt}"]`;
      });
      return `${collectPageDiagTokens()} vp=${window.innerWidth}x${window.innerHeight} hidden=${document.hidden} input=${!!input} box=${!!box} count=${btns.length} btns=[${items.join('; ')}]`;
    } catch (e) {
      return 'diag_err=' + String(e);
    }
  }

  function clickSingleElement(el) {
    if (!el) return;
    try {
      if (el.focus) el.focus();
      el.click();
    } catch (_) {}
  }

  async function dispatchPointerOnlyTap(el) {
    if (!el) return;
    try {
      if (el.focus) el.focus();
      const rect = el.getBoundingClientRect ? el.getBoundingClientRect() : { left: 0, top: 0, width: 0, height: 0 };
      const cx = rect.left + rect.width * 0.5;
      const cy = rect.top + rect.height * 0.5;
      const pOpts = { bubbles: true, cancelable: true, view: window, clientX: cx, clientY: cy, pointerId: 1, pointerType: 'mouse', isPrimary: true, button: 0, buttons: 1 };
      if (typeof PointerEvent !== 'undefined') {
        el.dispatchEvent(new PointerEvent('pointerdown', pOpts));
        await sleep(35);
        el.dispatchEvent(new PointerEvent('pointerup', Object.assign({}, pOpts, { buttons: 0 })));
      } else {
        const mOpts = { bubbles: true, cancelable: true, view: window, clientX: cx, clientY: cy, button: 0, buttons: 1 };
        el.dispatchEvent(new MouseEvent('mousedown', mOpts));
        await sleep(35);
        el.dispatchEvent(new MouseEvent('mouseup', Object.assign({}, mOpts, { buttons: 0 })));
      }
    } catch (_) {}
  }

  function isButtonExpanded(btn) {
    if (!btn) return false;
    return btn.getAttribute('aria-expanded') === 'true' || btn.hasAttribute('data-popup-open');
  }

  function getControlledIds(btn) {
    if (!btn) return [];
    const raw = (btn.getAttribute('aria-controls') || btn.getAttribute('aria-owns') || '').trim();
    if (!raw) return [];
    return raw.split(/\s+/).filter(Boolean);
  }

  function getControlledElement(btn) {
    const ids = getControlledIds(btn);
    for (const id of ids) {
      const el = findElementByIdDeep(id);
      if (el && isElementUsable(el, false)) return el;
    }
    return null;
  }

  const OVERLAY_MENU_SELECTOR = [
    '[data-popup-open][role="menu"]',
    '[data-popup-open][role="listbox"]',
    '[data-base-ui-portal] [role="menu"]',
    '[data-base-ui-portal] [role="listbox"]',
    '.cdk-overlay-pane .mat-mdc-menu-panel',
    '.cdk-overlay-pane [role="menu"]',
    '.cdk-overlay-pane [role="listbox"]',
    '.cdk-overlay-pane [role="dialog"]',
    '.mat-mdc-menu-panel',
    '[role="menu"]',
    '[role="listbox"]',
    'div[data-test-id*="mode-menu" i]',
    'div[data-test-id*="model-menu" i]'
  ].join(', ');

  function collectOverlayMenuPanels() {
    return queryAllDeep(OVERLAY_MENU_SELECTOR, document).filter(el => isElementUsable(el, false));
  }

  function snapshotBodyPortals() {
    const set = new Set();
    if (!document.body) return set;
    Array.from(document.body.children).forEach((ch) => set.add(ch));
    return set;
  }

  function countNewBodyPortals(preBodyPortals) {
    if (!preBodyPortals || !document.body) return 0;
    let count = 0;
    const children = document.body.children;
    for (let i = 0; i < children.length; i++) {
      if (!preBodyPortals.has(children[i])) count++;
    }
    return count;
  }

  function findOpenedMenuPanel(btn, preExistingPanels, preBodyPortals) {
    // 1. Kesin Base UI bağlantısı: button[aria-controls="_r_37_"] -> doğrudan hedef menü DOM öğesi
    const direct = getControlledElement(btn);
    if (direct) return direct;

    // 2. Yeni açılan veya sonradan [data-popup-open] alan overlay menü panelleri
    const currentPanels = collectOverlayMenuPanels();
    for (let i = currentPanels.length - 1; i >= 0; i--) {
      const p = currentPanels[i];
      if (!preExistingPanels.has(p) || p.hasAttribute('data-popup-open') || p.hasAttribute('data-open')) {
        return p;
      }
    }

    // 3. document.body altına yeni eklenen Base UI / Floating UI portallarını esnek yakala
    if (preBodyPortals && document.body) {
      const children = Array.from(document.body.children);
      for (let i = children.length - 1; i >= 0; i--) {
        const ch = children[i];
        if (!preBodyPortals.has(ch) && isElementUsable(ch, false)) {
          const innerMenu = queryOneDeep('[role="menu"], [role="listbox"], .mat-mdc-menu-panel, [data-popup-open]', ch) || ch;
          const rows = collectClickableRowsInPanel(innerMenu);
          if (rows.length >= 1) {
            return innerMenu;
          }
        }
      }
    }

    return null;
  }

  function collectClickableRowsInPanel(panel) {
    if (!panel) return [];
    const primarySel = '[role="menuitem"], [role="menuitemradio"], [role="menuitemcheckbox"], [role="option"], [role="radio"], .mat-mdc-menu-content button, button, [role="button"]';
    let raw = queryAllDeep(primarySel, panel).filter(el => el !== panel && isElementUsable(el, false));
    if (raw.length === 0) {
      raw = queryAllDeep('[tabindex="0"], [tabindex="-1"], li, a[href]', panel).filter(el => el !== panel && isElementUsable(el, false));
    }
    // Eğer bir kapsayıcı içinde birden fazla gerçek menuitem/option varsa doğrudan iç öğeleri tercih et
    const menuItemsOnly = raw.filter(el => {
      const role = (el.getAttribute('role') || '').toLowerCase();
      return role === 'menuitem' || role === 'menuitemradio' || role === 'menuitemcheckbox' || role === 'option' || role === 'radio';
    });
    const source = menuItemsOnly.length >= 1 ? menuItemsOnly : raw;
    return source.filter(el => !source.some(other => other !== el && other.contains(el)));
  }

  function isRowSelected(el) {
    if (!el) return false;
    return (
      el.getAttribute('aria-checked') === 'true' ||
      el.getAttribute('aria-selected') === 'true' ||
      el.getAttribute('aria-current') === 'true' ||
      el.hasAttribute('data-checked') ||
      el.hasAttribute('data-selected') ||
      el.classList.contains('mdc-list-item--selected') ||
      el.classList.contains('selected') ||
      hasIconKeyword(el, /check|done/i)
    );
  }

  function isRowLocked(el) {
    if (!el) return false;
    return (
      el.disabled === true ||
      el.getAttribute('aria-disabled') === 'true' ||
      el.hasAttribute('data-disabled') ||
      hasIconKeyword(el, /lock/i)
    );
  }

  function parseModelItemsFromPanel(panel) {
    if (!panel) {
      return { items: [], hasThinkingTrigger: false, rawRowCount: 0, rejectedReason: 'no_panel' };
    }
    const menuEls = collectClickableRowsInPanel(panel);
    if (menuEls.length === 0) {
      return { items: [], hasThinkingTrigger: false, rawRowCount: 0, rejectedReason: 'no_rows' };
    }
    const items = [];
    const seen = new Set();
    let hasThinkingTrigger = false;
    let emptyTextRows = 0;

    for (const el of menuEls) {
      let cleanLines = extractCleanTextLines(el);
      if (cleanLines.length === 0) {
        cleanLines = extractFlexibleTextLines(el);
      }
      if (cleanLines.length === 0) {
        emptyTextRows++;
        continue;
      }
      const title = cleanLines[0];
      const subtitle = cleanLines.length > 1 ? cleanLines[1] : '';

      if (THINKING_TRIGGER_RE.test(cleanLines.join(' '))) {
        hasThinkingTrigger = true;
        continue;
      }

      if (UPGRADE_ROW_RE.test(title)) {
        continue;
      }

      // Sohbet 3-nokta bağlam menüsü (Paylaş/Sabitle/Sil vb.) tespit edilirse TÜM menüyü kesin reddet
      if (isChatContextActionLabel(title) || (subtitle && isChatContextActionLabel(subtitle))) {
        return { items: [], hasThinkingTrigger: false, rawRowCount: menuEls.length, rejectedReason: 'context_menu' };
      }

      // Diğer ilgisiz yardımcı/footer satırlarını sadece atla (tüm geçerli listeyi çöpe atma)
      if (isDisallowedModelActionLabel(title) || (subtitle && isDisallowedModelActionLabel(subtitle))) {
        continue;
      }

      // Bozuk tekrarlı (Paylaş / Paylaş) öğeleri atla
      if (subtitle && normalizeModelToken(title) === normalizeModelToken(subtitle)) {
        continue;
      }

      // Kısa model adı: alt satır kısa gerçek model adıysa (Neon, Helium, Carbon, Argon, Pro, Flash vb.) onu kullan
      let shortName = title;
      if (
        subtitle &&
        subtitle.length <= 28 &&
        subtitle.split(' ').length <= 3 &&
        !/sağlar|yardım|analiz|görev|adapts|everyday|complex|daily|потребност|задач/i.test(subtitle)
      ) {
        shortName = subtitle;
      }
      if (isChatContextActionLabel(shortName) || isDisallowedModelActionLabel(shortName)) {
        continue;
      }

      const key = normalizeModelToken(title) + '|' + normalizeModelToken(subtitle);
      if (seen.has(key)) continue;
      seen.add(key);

      items.push({
        id: shortName.toLowerCase().replace(/\s+/g, '_'),
        short_name: shortName,
        title,
        subtitle,
        selected: isRowSelected(el),
        locked: isRowLocked(el)
      });
    }

    const rejectedReason = items.length > 0
      ? null
      : (emptyTextRows === menuEls.length ? 'empty_text' : 'all_filtered');
    return { items, hasThinkingTrigger, rawRowCount: menuEls.length, rejectedReason };
  }

  function findThinkingTriggerInPanel(panel) {
    if (!panel) return null;
    const rows = collectClickableRowsInPanel(panel);
    for (const el of rows) {
      const joined = (extractCleanTextLines(el).join(' ') || extractFlexibleTextLines(el).join(' '));
      if (THINKING_TRIGGER_RE.test(joined)) {
        return el;
      }
    }
    return null;
  }

  function parseThinkingSubmenuPanel(subPanel) {
    if (!subPanel) return [];
    const rows = collectClickableRowsInPanel(subPanel);
    const levels = [];
    for (const el of rows) {
      let lines = extractCleanTextLines(el);
      if (lines.length === 0) lines = extractFlexibleTextLines(el);
      if (lines.length === 0) continue;
      const key = detectThinkingLevelKey(lines.join(' '));
      if (!key) continue;
      levels.push({ key, el, selected: isRowSelected(el) });
    }
    return levels;
  }

  async function openThinkingSubmenu(modelPanel) {
    const trigger = findThinkingTriggerInPanel(modelPanel);
    if (!trigger) return null;
    const prePanels = new Set(collectOverlayMenuPanels());
    const prePortals = snapshotBodyPortals();
    try {
      trigger.dispatchEvent(new MouseEvent('mouseenter', { bubbles: true }));
      trigger.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
      clickSingleElement(trigger);
    } catch (_) {}

    let subPanel = null;
    await waitUntil(() => {
      const candidate = findOpenedMenuPanel(trigger, prePanels, prePortals);
      if (candidate && candidate !== modelPanel && parseThinkingSubmenuPanel(candidate).length > 0) {
        subPanel = candidate;
        return true;
      }
      for (const p of collectOverlayMenuPanels()) {
        if (p !== modelPanel && parseThinkingSubmenuPanel(p).length > 0) {
          subPanel = p;
          return true;
        }
      }
      return false;
    }, 650, 65);

    if (!subPanel) {
      try {
        trigger.focus();
        trigger.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', code: 'ArrowRight', keyCode: 39, which: 39, bubbles: true, cancelable: true }));
      } catch (_) {}
      await waitUntil(() => {
        const candidate = findOpenedMenuPanel(trigger, prePanels, prePortals);
        if (candidate && candidate !== modelPanel && parseThinkingSubmenuPanel(candidate).length > 0) {
          subPanel = candidate;
          return true;
        }
        return false;
      }, 450, 65);
    }

    return subPanel;
  }

  async function closeOpenMenus(btn) {
    try {
      const target = document.activeElement || document;
      target.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', code: 'Escape', keyCode: 27, which: 27, bubbles: true, cancelable: true }));
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', code: 'Escape', keyCode: 27, which: 27, bubbles: true, cancelable: true }));
      const backdrop = document.querySelector('.cdk-overlay-backdrop.cdk-overlay-backdrop-showing');
      if (backdrop) backdrop.click();
      if (btn && isButtonExpanded(btn)) {
        await sleep(90);
        if (isButtonExpanded(btn)) {
          // Yalnızca Escape kapatamadıysa tekil click gönder; asla çifte olay basma
          clickSingleElement(btn);
        }
      }
    } catch (_) {}
  }

  /// Base UI çifte tıklama (aç-kapa) tuzağı olmadan menüyü tekil adımlarla güvenli şekilde açar
  /// ve her adım için kesin aşama teşhisi döndürür.
  async function openModelMenuSafely(btn) {
    const prePanels = new Set(collectOverlayMenuPanels());
    const prePortals = snapshotBodyPortals();
    const attempts = [];
    let winningMethod = '';

    const pollMenu = async (initialDelayMs, maxWaitMs) => {
      if (initialDelayMs > 0) await sleep(initialDelayMs);
      const deadline = Date.now() + maxWaitMs;
      let lastPanel = null;
      let lastParsed = { items: [], hasThinkingTrigger: false, rawRowCount: 0, rejectedReason: 'no_panel' };
      while (true) {
        const panel = findOpenedMenuPanel(btn, prePanels, prePortals);
        if (panel) {
          lastPanel = panel;
          lastParsed = parseModelItemsFromPanel(panel);
          if (lastParsed.items.length > 0) {
            return { panel, parsed: lastParsed, expanded: isButtonExpanded(btn) };
          }
        }
        if (Date.now() >= deadline) break;
        await sleep(50);
      }
      // aria-expanded="true" olduysa portalın DOM'a mount olması için ek kısa pencere tanı
      if (isButtonExpanded(btn) && lastParsed.items.length === 0) {
        const extraDeadline = Date.now() + 260;
        while (Date.now() < extraDeadline) {
          const panel = findOpenedMenuPanel(btn, prePanels, prePortals);
          if (panel) {
            lastPanel = panel;
            lastParsed = parseModelItemsFromPanel(panel);
            if (lastParsed.items.length > 0) {
              return { panel, parsed: lastParsed, expanded: true };
            }
          }
          await sleep(50);
        }
      }
      return { panel: lastPanel, parsed: lastParsed, expanded: isButtonExpanded(btn) };
    };

    const buildResult = (res) => {
      const ctrlIds = getControlledIds(btn);
      const ctrlEl = getControlledElement(btn);
      return {
        panel: res.panel,
        parsed: res.parsed,
        expanded: isButtonExpanded(btn),
        ctrlId: ctrlIds.join(',') || '-',
        ctrlFound: !!ctrlEl,
        method: winningMethod || (attempts.length > 0 ? attempts[attempts.length - 1] : 'none'),
        attempts,
        portalDelta: countNewBodyPortals(prePortals)
      };
    };

    // Adım 0: Zaten açıksa asla tıklayıp kapatma!
    if (isButtonExpanded(btn)) {
      winningMethod = 'already_open';
      const res = await pollMenu(40, 220);
      return buildResult(res);
    }

    const methods = [
      {
        name: 'click',
        run: async () => {
          clickSingleElement(btn);
        }
      },
      {
        name: 'enter',
        run: async () => {
          try {
            btn.focus();
            btn.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', keyCode: 13, which: 13, bubbles: true, cancelable: true }));
            btn.dispatchEvent(new KeyboardEvent('keyup', { key: 'Enter', code: 'Enter', keyCode: 13, which: 13, bubbles: true, cancelable: true }));
          } catch (_) {}
        }
      },
      {
        name: 'space',
        run: async () => {
          try {
            btn.focus();
            btn.dispatchEvent(new KeyboardEvent('keydown', { key: ' ', code: 'Space', keyCode: 32, which: 32, bubbles: true, cancelable: true }));
            btn.dispatchEvent(new KeyboardEvent('keyup', { key: ' ', code: 'Space', keyCode: 32, which: 32, bubbles: true, cancelable: true }));
          } catch (_) {}
        }
      },
      {
        name: 'ctrl_shift_m',
        run: async () => {
          try {
            btn.focus();
            const target = document.activeElement || document.body || document;
            target.dispatchEvent(new KeyboardEvent('keydown', { key: 'M', code: 'KeyM', keyCode: 77, which: 77, ctrlKey: true, shiftKey: true, bubbles: true, cancelable: true }));
          } catch (_) {}
        }
      },
      {
        name: 'pointer',
        run: async () => {
          // Yalnızca pointerdown + pointerup (arkasından click gönderme!)
          await dispatchPointerOnlyTap(btn);
        }
      },
      {
        name: 'arrow_down',
        run: async () => {
          try {
            btn.focus();
            btn.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', code: 'ArrowDown', keyCode: 40, which: 40, bubbles: true, cancelable: true }));
          } catch (_) {}
        }
      }
    ];

    let lastRes = { panel: null, parsed: { items: [], hasThinkingTrigger: false, rawRowCount: 0, rejectedReason: 'no_panel' }, expanded: false };
    for (const m of methods) {
      // KURAL: Menü bir kez açıldıysa (aria-expanded="true" veya panel geldi) ASLA ikinci bir açma olayı gönderme!
      if (isButtonExpanded(btn) || lastRes.panel) {
        break;
      }
      attempts.push(m.name);
      await m.run();
      lastRes = await pollMenu(170, 230);
      if (lastRes.parsed.items.length > 0) {
        winningMethod = m.name;
        break;
      }
      if (lastRes.expanded || lastRes.panel) {
        winningMethod = m.name;
        break;
      }
    }

    return buildResult(lastRes);
  }

  async function probeLiveModels(force, emitFailure) {
    if (modelOpBusy) return;
    modelOpBusy = true;
    let activeBtn = null;
    try {
      // İlk denemede DOM henüz hidrate olmadıysa butonun belirmesini saf setTimeout ile bekle
      await waitUntil(() => !!findModelSwitcherButton(), force ? 3200 : 1200, 100);
      const btn = findModelSwitcherButton();
      activeBtn = btn;
      const vpInfo = `vp=${window.innerWidth}x${window.innerHeight} hid=${document.hidden}`;
      if (!btn) {
        if (emitFailure) {
          const inputFound = !!findComposerInput();
          const pageInfo = collectPageDiagTokens();
          post({
            type: 'models_sync_failed',
            reason: `stage=find_btn btn=false input=${inputFound} ${pageInfo} ${vpInfo}`,
            active_model: null,
            diagnostic: collectComposerDiagnosticSummary()
          });
        }
        return;
      }

      const activeLabel = extractShortModelLabel(btn);
      const openInfo = await openModelMenuSafely(btn);
      const panel = openInfo.panel;
      const parsed = openInfo.parsed;

      let detectedThinkingLevel = null;
      const thinkingAvailable = parsed.hasThinkingTrigger;

      if (panel && parsed.hasThinkingTrigger) {
        const subPanel = await openThinkingSubmenu(panel);
        if (subPanel) {
          const levels = parseThinkingSubmenuPanel(subPanel);
          const sel = levels.find(l => l.selected);
          if (sel) detectedThinkingLevel = sel.key;
        }
      }

      await closeOpenMenus(btn);

      if (parsed.items.length > 0) {
        const selectedItem = parsed.items.find(i => i.selected);
        const active = activeLabel || (selectedItem && selectedItem.short_name) || parsed.items[0].short_name;
        const hash = active + '|' + (detectedThinkingLevel || '') + '|' + thinkingAvailable + '|' + JSON.stringify(parsed.items);
        modelsHydrated = true;
        lastActiveModelSeen = active;
        if (force || hash !== lastModelsHash) {
          lastModelsHash = hash;
          post({
            type: 'models',
            active_model: active,
            items: parsed.items,
            thinking_level: detectedThinkingLevel,
            thinking_available: thinkingAvailable
          });
        }
      } else if (emitFailure) {
        const stage = (!openInfo.expanded && !panel) ? 'open_menu' : 'read_items';
        const reason = `stage=${stage} btn=true exp=${openInfo.expanded} ctrl=${openInfo.ctrlId} panel=${!!panel} rows=${parsed.rawRowCount} items=0 rej=${parsed.rejectedReason || 'none'} try=${openInfo.attempts.join(',') || openInfo.method} p+=${openInfo.portalDelta} ${vpInfo}`;
        if (activeLabel) lastActiveModelSeen = activeLabel;
        post({
          type: 'models_sync_failed',
          reason,
          active_model: activeLabel || null,
          diagnostic: reason + ' | ' + collectComposerDiagnosticSummary()
        });
      }
    } catch (err) {
      await closeOpenMenus(activeBtn);
      if (emitFailure) {
        const msg = String(err && err.message ? err.message : err).slice(0, 120);
        post({
          type: 'models_sync_failed',
          reason: `stage=exception err=${msg} vp=${window.innerWidth}x${window.innerHeight} hid=${document.hidden}`,
          active_model: extractShortModelLabel(activeBtn) || null,
          diagnostic: collectComposerDiagnosticSummary()
        });
      }
    } finally {
      setTimeout(() => { modelOpBusy = false; }, 120);
    }
  }

  function syncLiveModels(allowMenuProbe) {
    if (modelOpBusy) return;
    const btn = findModelSwitcherButton();
    const curLabel = extractShortModelLabel(btn);
    // Sayfadaki gerçek aktif model (ör. Neon) son bilinen değerden farklıysa hemen taze tarama başlat
    if (curLabel && curLabel !== lastActiveModelSeen) {
      probeLiveModels(true, false);
      return;
    }
    if (!allowMenuProbe && modelsHydrated) return;
    if (allowMenuProbe) {
      probeLiveModels(false, false);
    }
  }

  async function refreshModelsNow() {
    // Arka plan senkronizasyonu sürüyorsa yenileme isteğini asla sessizce düşürme; kilidin açılmasını bekle
    if (modelOpBusy) {
      const released = await waitUntil(() => !modelOpBusy, 3000, 60);
      if (!released) {
        modelOpBusy = false;
      }
    }
    lastModelsHash = '';
    await probeLiveModels(true, true);
  }

  async function selectModelInWeb(requestId, targetName) {
    await waitUntil(() => !modelOpBusy, 2500, 60);
    modelOpBusy = true;
    try {
      await waitUntil(() => !!findModelSwitcherButton(), 2000, 100);
      const btn = findModelSwitcherButton();
      if (!btn) {
        post({
          type: 'model_selection_result',
          request_id: requestId,
          requested_model: targetName,
          actual_model: '',
          succeeded: false,
          items: [],
          thinking_level: null,
          thinking_available: false,
          reason: 'stage=select_find_btn btn=false'
        });
        return;
      }

      const openInfo = await openModelMenuSafely(btn);
      const panel = openInfo.panel;
      const parsedBefore = openInfo.parsed;
      if (!panel || parsedBefore.items.length === 0) {
        const currentActual = extractShortModelLabel(btn);
        await closeOpenMenus(btn);
        post({
          type: 'model_selection_result',
          request_id: requestId,
          requested_model: targetName,
          actual_model: currentActual,
          succeeded: false,
          items: [],
          thinking_level: null,
          thinking_available: false,
          reason: `stage=select_open exp=${openInfo.expanded} ctrl=${openInfo.ctrlId} rows=${parsedBefore.rawRowCount}`
        });
        return;
      }

      const normTarget = normalizeModelToken(targetName);
      const rows = collectClickableRowsInPanel(panel);
      const matchEl = rows.find((el) => {
        let lines = extractCleanTextLines(el);
        if (lines.length === 0) lines = extractFlexibleTextLines(el);
        if (lines.length === 0 || isChatContextActionLabel(lines[0]) || isDisallowedModelActionLabel(lines[0])) return false;
        if (THINKING_TRIGGER_RE.test(lines.join(' ')) || UPGRADE_ROW_RE.test(lines[0])) return false;
        return lines.some(l => {
          const nl = normalizeModelToken(l);
          return nl === normTarget || nl.includes(normTarget) || normTarget.includes(nl);
        });
      });

      if (!matchEl || isRowLocked(matchEl)) {
        const currentActual = (parsedBefore.items.find(i => i.selected)?.short_name) || extractShortModelLabel(btn);
        await closeOpenMenus(btn);
        post({
          type: 'model_selection_result',
          request_id: requestId,
          requested_model: targetName,
          actual_model: currentActual,
          succeeded: false,
          items: parsedBefore.items,
          thinking_level: null,
          thinking_available: parsedBefore.hasThinkingTrigger,
          reason: matchEl ? 'Seçilen model bu hesap planında kilitli.' : 'Hedef model menüde bulunamadı.'
        });
        return;
      }

      // 1. Seçilen Base UI menü satırına tekil temiz tıklama gönder
      clickSingleElement(matchEl);

      // 2. DOM'un güncellenmesini bekle ve buton metninden + menüden GERİ OKU (readback verification)
      await sleep(340);
      await waitUntil(() => {
        const freshBtn = findModelSwitcherButton();
        const lbl = normalizeModelToken(extractShortModelLabel(freshBtn));
        return lbl.length > 0 && (lbl === normTarget || lbl.includes(normTarget));
      }, 1200, 90);

      const freshBtn = findModelSwitcherButton();
      const readbackLabel = extractShortModelLabel(freshBtn);
      let verifiedItems = parsedBefore.items;
      let verifiedThinkingLevel = null;
      let verifiedThinkingAvail = parsedBefore.hasThinkingTrigger;

      if (freshBtn) {
        await closeOpenMenus(freshBtn);
        await sleep(140);
        const verifyOpen = await openModelMenuSafely(freshBtn);
        const verifyPanel = verifyOpen.panel;
        const parsedAfter = verifyOpen.parsed;
        if (parsedAfter.items.length > 0) {
          verifiedItems = parsedAfter.items;
          verifiedThinkingAvail = parsedAfter.hasThinkingTrigger;
          if (verifyPanel && parsedAfter.hasThinkingTrigger) {
            const sub = await openThinkingSubmenu(verifyPanel);
            if (sub) {
              const selLvl = parseThinkingSubmenuPanel(sub).find(l => l.selected);
              if (selLvl) verifiedThinkingLevel = selLvl.key;
            }
          }
        }
        await closeOpenMenus(freshBtn);
      }

      const verifiedSelected = verifiedItems.find(i => i.selected);
      const actualModel = readbackLabel || (verifiedSelected && verifiedSelected.short_name) || '';
      const normActual = normalizeModelToken(actualModel);
      const normSelTitle = verifiedSelected ? normalizeModelToken(verifiedSelected.title) : '';
      const succeeded =
        (normActual.length > 0 && (normActual === normTarget || normActual.includes(normTarget) || normTarget.includes(normActual))) ||
        (normSelTitle.length > 0 && (normSelTitle === normTarget || normSelTitle.includes(normTarget)));

      lastModelsHash = actualModel + '|' + (verifiedThinkingLevel || '') + '|' + verifiedThinkingAvail + '|' + JSON.stringify(verifiedItems);
      if (actualModel) lastActiveModelSeen = actualModel;
      modelsHydrated = verifiedItems.length > 0;

      post({
        type: 'model_selection_result',
        request_id: requestId,
        requested_model: targetName,
        actual_model: actualModel,
        succeeded,
        items: verifiedItems,
        thinking_level: verifiedThinkingLevel,
        thinking_available: verifiedThinkingAvail,
        reason: succeeded ? null : 'Gemini arayüzü model değişimini onaylamadı.'
      });
    } catch (err) {
      await closeOpenMenus(null);
      post({
        type: 'model_selection_result',
        request_id: requestId,
        requested_model: targetName,
        actual_model: extractShortModelLabel(findModelSwitcherButton()),
        succeeded: false,
        items: [],
        thinking_level: null,
        thinking_available: false,
        reason: String(err && err.message ? err.message : err)
      });
    } finally {
      setTimeout(() => { modelOpBusy = false; }, 140);
    }
  }

  async function selectThinkingLevelInWeb(requestId, targetLevelKey) {
    await waitUntil(() => !modelOpBusy, 2500, 60);
    modelOpBusy = true;
    try {
      await waitUntil(() => !!findModelSwitcherButton(), 2000, 100);
      const btn = findModelSwitcherButton();
      if (!btn) {
        post({
          type: 'thinking_level_result',
          request_id: requestId,
          requested_level: targetLevelKey,
          actual_level: null,
          succeeded: false,
          reason: 'stage=thinking_find_btn btn=false'
        });
        return;
      }

      const openInfo = await openModelMenuSafely(btn);
      const panel = openInfo.panel;
      if (!panel) {
        await closeOpenMenus(btn);
        post({
          type: 'thinking_level_result',
          request_id: requestId,
          requested_level: targetLevelKey,
          actual_level: null,
          succeeded: false,
          reason: `stage=thinking_open exp=${openInfo.expanded} ctrl=${openInfo.ctrlId}`
        });
        return;
      }

      const subPanel = await openThinkingSubmenu(panel);
      if (!subPanel) {
        await closeOpenMenus(btn);
        post({
          type: 'thinking_level_result',
          request_id: requestId,
          requested_level: targetLevelKey,
          actual_level: null,
          succeeded: false,
          reason: 'Aktif modelde düşünme düzeyi alt menüsü bulunamadı.'
        });
        return;
      }

      const optionsBefore = parseThinkingSubmenuPanel(subPanel);
      const targetOpt = optionsBefore.find(o => o.key === targetLevelKey);
      if (!targetOpt) {
        const curSel = optionsBefore.find(o => o.selected);
        await closeOpenMenus(btn);
        post({
          type: 'thinking_level_result',
          request_id: requestId,
          requested_level: targetLevelKey,
          actual_level: curSel ? curSel.key : null,
          succeeded: false,
          reason: 'İstenen düşünme düzeyi menüde bulunamadı.'
        });
        return;
      }

      // 1. Hedef düşünme düzeyine tekil temiz tıklama gönder
      clickSingleElement(targetOpt.el);
      await sleep(340);
      await closeOpenMenus(btn);
      await sleep(160);

      // 2. Canlı DOM'dan geri oku (readback verification)
      let verifiedLevel = null;
      const freshBtn = findModelSwitcherButton();
      if (freshBtn) {
        const vOpen = await openModelMenuSafely(freshBtn);
        if (vOpen.panel) {
          const vSub = await openThinkingSubmenu(vOpen.panel);
          if (vSub) {
            const selAfter = parseThinkingSubmenuPanel(vSub).find(o => o.selected);
            if (selAfter) verifiedLevel = selAfter.key;
          }
        }
        await closeOpenMenus(freshBtn);
      }

      const succeeded = verifiedLevel === targetLevelKey;
      post({
        type: 'thinking_level_result',
        request_id: requestId,
        requested_level: targetLevelKey,
        actual_level: verifiedLevel,
        succeeded,
        reason: succeeded ? null : 'Gemini arayüzü düşünme düzeyi değişimini onaylamadı.'
      });
    } catch (err) {
      await closeOpenMenus(null);
      post({
        type: 'thinking_level_result',
        request_id: requestId,
        requested_level: targetLevelKey,
        actual_level: null,
        succeeded: false,
        reason: String(err && err.message ? err.message : err)
      });
    } finally {
      setTimeout(() => { modelOpBusy = false; }, 140);
    }
  }

  // -------------------------------------------------------------------------
  // 6. Canlı Yanıt Akışı, Yeni Sohbet URL Birleştirme & Prompt Gönderimi
  // -------------------------------------------------------------------------
  let activeObserver = null;
  let settleTimer = null;
  let pollTimer = null;
  let activeStreamTurnId = 0;
  let activeStreamTarget = null;
  let lastSnapshot = '';

  function stopWatchingStream() {
    if (activeObserver) { activeObserver.disconnect(); activeObserver = null; }
    if (settleTimer) { clearTimeout(settleTimer); settleTimer = null; }
    if (pollTimer) { clearInterval(pollTimer); pollTimer = null; }
  }

  function findNewResponseContainer(baselineSet, baselineUrl, baselineLastMd) {
    const containers = collectResponseContainers();
    if (containers.length === 0) return null;

    // 1. Öncelik: Gönderim öncesinde DOM'da olmayan yepyeni yanıt düğümü (SPA sıfırlansa bile çalışır)
    for (let i = containers.length - 1; i >= 0; i--) {
      if (!baselineSet.has(containers[i])) {
        return containers[i];
      }
    }

    // 2. Öncelik: URL /app -> /app/<yeni_id> olarak değiştiyse son yanıt düğümü
    const last = containers[containers.length - 1];
    if (location.pathname !== baselineUrl) {
      return last;
    }

    // 3. Öncelik: Angular mevcut düğümü yerinde güncellediyse metin farkından yakala
    const curMd = extractResponseMarkdown(last);
    if (curMd.length > 0 && curMd !== baselineLastMd) {
      return last;
    }

    return null;
  }

  function watchLatestResponse(turnId, baselineSet, baselineUrl, baselineLastMd) {
    stopWatchingStream();
    activeStreamTurnId = turnId;
    activeStreamTarget = null;
    lastSnapshot = '';
    post({ type: 'stream_started', turn_id: turnId });

    let unchangedTicks = 0;
    let sawContent = false;
    let firstContentMs = 0;
    let lastBoundRemoteId = null;
    let lastBoundTitle = null;
    let lastSampleMs = 0;
    let lastMetaCheckMs = 0;
    let lastImages = [];
    const startMs = Date.now();

    const maybeEmitBinding = (forceCheck) => {
      const now = Date.now();
      const rid = currentRemoteIdFromUrl();
      if (!rid) return { remoteId: null, remoteTitle: null };
      const title = (forceCheck || (now - lastMetaCheckMs) >= 240 || rid !== lastBoundRemoteId)
        ? findSidebarTitleForRemoteId(rid)
        : lastBoundTitle;
      if (rid !== lastBoundRemoteId || (title && title !== lastBoundTitle)) {
        lastBoundRemoteId = rid;
        if (title) lastBoundTitle = title;
        post({
          type: 'conversation_bound',
          turn_id: turnId,
          remote_id: rid,
          title: title || null
        });
      }
      return { remoteId: rid, remoteTitle: lastBoundTitle || title || null };
    };

    const sample = () => {
      if (turnId !== activeStreamTurnId) {
        stopWatchingStream();
        return;
      }

      const now = Date.now();
      lastSampleMs = now;
      const binding = maybeEmitBinding(false);
      const target = findNewResponseContainer(baselineSet, baselineUrl, baselineLastMd);
      if (target) {
        activeStreamTarget = target;
      }
      const generating = isGeneratingNow();

      if (target) {
        const md = extractResponseMarkdown(target);
        // Görsel taramasını 220 ms aralıkla yaparak 50Hz metin akışında CPU'yu hafif tut
        if ((now - lastMetaCheckMs) >= 220) {
          lastMetaCheckMs = now;
          lastImages = extractImagesFromElement(target);
        }
        const images = lastImages;
        if (md.length > 0 || images.length > 0) {
          if (!sawContent) {
            sawContent = true;
            firstContentMs = now;
          }
          if (md !== lastSnapshot) {
            lastSnapshot = md;
            unchangedTicks = 0;
            post({
              type: 'stream_snapshot',
              turn_id: turnId,
              markdown: md,
              images,
              remote_id: binding.remoteId,
              remote_title: binding.remoteTitle
            });
          } else {
            unchangedTicks++;
          }
        }
      }

      const quickDone = sawContent && !generating && (now - firstContentMs >= 420) && unchangedTicks >= 3;
      const steadyDone = sawContent && !generating && unchangedTicks >= 5;
      if (quickDone || steadyDone) {
        const finalMd = activeStreamTarget ? (extractResponseMarkdown(activeStreamTarget) || lastSnapshot) : lastSnapshot;
        const images = activeStreamTarget ? extractImagesFromElement(activeStreamTarget) : [];
        const finalBind = maybeEmitBinding(true);
        stopWatchingStream();
        post({
          type: 'stream_complete',
          turn_id: turnId,
          markdown: finalMd || null,
          images,
          remote_id: finalBind.remoteId,
          remote_title: finalBind.remoteTitle
        });
        if (finalBind.remoteId) {
          promoteDiscoveredConversationToTop(finalBind.remoteId, finalBind.remoteTitle);
        }
        // Gemini'nin yeni sohbete otomatik başlık atamasını yakalamak için art arda eşitle
        [450, 1500, 3200].forEach((delay) => {
          setTimeout(() => {
            const rid = currentRemoteIdFromUrl() || finalBind.remoteId;
            if (rid) {
              const title = findSidebarTitleForRemoteId(rid);
              promoteDiscoveredConversationToTop(rid, title || finalBind.remoteTitle);
              if (title) {
                post({ type: 'conversation_bound', turn_id: turnId, remote_id: rid, title });
              }
            }
            syncConversations();
          }, delay);
        });
        return;
      }

      if (now - startMs > 180000) {
        stopWatchingStream();
        post({
          type: 'stream_error',
          turn_id: turnId,
          reason: 'Yanıt 180 saniye içinde tamamlanamadı.'
        });
      }
    };

    // Leading + trailing 20 ms throttle: yeni token gelir gelmez 0 ms gecikmeyle UI'a akar,
    // yoğun parçalarda sürekli zamanlayıcı sıfırlayıp akışı geciktirmez!
    activeObserver = new MutationObserver(() => {
      const elapsed = Date.now() - lastSampleMs;
      if (elapsed >= 20) {
        if (settleTimer) {
          clearTimeout(settleTimer);
          settleTimer = null;
        }
        sample();
      } else if (!settleTimer) {
        settleTimer = setTimeout(() => {
          settleTimer = null;
          sample();
        }, 20 - elapsed);
      }
    });
    activeObserver.observe(document.body, { childList: true, subtree: true, characterData: true });
    pollTimer = setInterval(sample, 65);
  }

  async function waitUntil(pred, timeoutMs, stepMs) {
    const end = Date.now() + timeoutMs;
    while (Date.now() < end) {
      if (pred()) return true;
      await new Promise(r => setTimeout(r, stepMs));
    }
    return pred();
  }

  function clickNewChatButton() {
    const btn = document.querySelector(
      'a[href="/app"], button[data-test-id="new-chat-button"], button[aria-label*="Yeni sohbet" i], button[aria-label*="New chat" i]'
    );
    if (btn) {
      btn.click();
    } else if (location.pathname !== '/app') {
      location.href = 'https://gemini.google.com/app';
    }
  }

  async function attachFilesToComposer(attachments, inputEl) {
    if (!attachments || attachments.length === 0) return;
    const dt = new DataTransfer();
    for (const att of attachments) {
      const bin = atob(att.base64_data);
      const bytes = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
      const file = new File([bytes], att.filename || 'photo.png', { type: att.mime_type || 'image/png' });
      dt.items.add(file);
    }

    const fileInput = document.querySelector('input[type="file"]');
    if (fileInput) {
      fileInput.files = dt.files;
      fileInput.dispatchEvent(new Event('change', { bubbles: true }));
    } else if (inputEl) {
      const pasteEvent = new ClipboardEvent('paste', {
        bubbles: true,
        cancelable: true,
        clipboardData: dt
      });
      inputEl.dispatchEvent(pasteEvent);
    }
    await new Promise(r => setTimeout(r, 350));
  }

  async function sendPrompt(payload) {
    const turnId = payload.turn_id || 0;
    try {
      // Yeni sohbetten gönderiliyorsa WebView2'nin eski sohbet yerine temiz /app ekranında olduğundan emin ol
      if (payload.is_new_chat && currentRemoteIdFromUrl() !== null) {
        clickNewChatButton();
        await waitUntil(() => currentRemoteIdFromUrl() === null && !!findComposerInput(), 3200, 100);
      } else if (!payload.is_new_chat && payload.expected_remote_id && currentRemoteIdFromUrl() !== payload.expected_remote_id) {
        const link = Array.from(document.querySelectorAll('a[href*="/app/"], [data-test-id="conversation"]'))
          .find(el => extractConversationIdFromElement(el) === payload.expected_remote_id);
        if (link) {
          link.click();
          await waitUntil(() => currentRemoteIdFromUrl() === payload.expected_remote_id && !!findComposerInput(), 3200, 100);
        }
      }

      await waitUntil(() => !!findComposerInput(), 2500, 80);
      const input = findComposerInput();
      if (!input) {
        post({
          type: 'stream_error',
          turn_id: turnId,
          reason: 'Gemini yazma alanı henüz hazır değil. Lütfen oturumunuzun açık olduğunu doğrulayın.'
        });
        return;
      }

      const existingContainers = collectResponseContainers();
      const baselineSet = new Set(existingContainers);
      const baselineUrl = location.pathname;
      const baselineLastMd = existingContainers.length > 0
        ? extractResponseMarkdown(existingContainers[existingContainers.length - 1])
        : '';

      if (payload.attachments && payload.attachments.length > 0) {
        await attachFilesToComposer(payload.attachments, input);
      }

      input.focus();
      const promptText = payload.prompt || '';
      if (input.tagName.toLowerCase() === 'textarea') {
        input.value = promptText;
        input.dispatchEvent(new Event('input', { bubbles: true }));
      } else {
        input.textContent = promptText;
        input.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertText', data: promptText }));
      }

      await waitUntil(() => {
        const b = findSendButton();
        return b && !b.disabled && b.getAttribute('aria-disabled') !== 'true';
      }, 900, 60);

      const sendBtn = findSendButton();
      if (sendBtn && !sendBtn.disabled && sendBtn.getAttribute('aria-disabled') !== 'true') {
        sendBtn.click();
      } else {
        input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true }));
      }

      watchLatestResponse(turnId, baselineSet, baselineUrl, baselineLastMd);
    } catch (err) {
      post({
        type: 'stream_error',
        turn_id: turnId,
        reason: String(err && err.message ? err.message : err)
      });
    }
  }

  function stopGeneration() {
    // Durdurmadan hemen önce o ana kadar üretilmiş son metni Rust'a aktar
    if (activeStreamTurnId && activeStreamTarget) {
      try {
        const md = extractResponseMarkdown(activeStreamTarget);
        const images = extractImagesFromElement(activeStreamTarget);
        if (md && md !== lastSnapshot) {
          lastSnapshot = md;
          post({
            type: 'stream_snapshot',
            turn_id: activeStreamTurnId,
            markdown: md,
            images,
            remote_id: currentRemoteIdFromUrl(),
            remote_title: findSidebarTitleForRemoteId(currentRemoteIdFromUrl())
          });
        }
      } catch (_) {}
    }

    activeStreamTurnId = 0;
    stopWatchingStream();
    const btn =
      document.querySelector('button[aria-label*="Durdur" i]') ||
      document.querySelector('button[aria-label*="Stop" i]') ||
      document.querySelector('button[data-test-id*="stop" i]') ||
      (document.querySelector('mat-icon[fonticon="stop"]') && document.querySelector('mat-icon[fonticon="stop"]').closest('button'));
    if (btn) btn.click();
  }

  async function fetchMedia(requestId, url) {
    try {
      const controller = new AbortController();
      const timer = setTimeout(() => controller.abort(), 7500);
      const resp = await fetch(url, { credentials: 'include', signal: controller.signal });
      clearTimeout(timer);
      if (!resp.ok) {
        post({ type: 'media_err', request_id: requestId, reason: 'HTTP ' + resp.status });
        return;
      }
      const mime = resp.headers.get('content-type') || 'application/octet-stream';
      const buf = await resp.arrayBuffer();
      const bytes = new Uint8Array(buf);
      let binary = '';
      const chunk = 0x8000;
      for (let i = 0; i < bytes.length; i += chunk) {
        binary += String.fromCharCode.apply(null, bytes.subarray(i, i + chunk));
      }
      post({ type: 'media_ok', request_id: requestId, mime, data: btoa(binary) });
    } catch (err) {
      post({
        type: 'media_err',
        request_id: requestId,
        reason: String(err && err.message ? err.message : err)
      });
    }
  }

  const AUTH_LOSS_CONFIRM_MS = 2800;
  let lastAuthSent = null;
  let everSignedInInPage = false;
  let unauthFirstSeenMs = 0;
  let unauthConfirmTimer = null;

  function isHardSignInPage() {
    if (location.hostname.includes('accounts.google.')) return true;
    const signInCta = document.querySelector(
      'a[href*="accounts.google.com/ServiceLogin"], a[href*="accounts.google.com/v3/signin"]'
    );
    if (signInCta && isElementUsable(signInCta, false)) {
      const txt = (signInCta.innerText || signInCta.getAttribute('aria-label') || '').trim();
      if (/^(sign in|oturum aç|giriş yap)/i.test(txt)) return true;
    }
    return false;
  }

  function clearUnauthConfirmTimer() {
    unauthFirstSeenMs = 0;
    if (unauthConfirmTimer) {
      clearTimeout(unauthConfirmTimer);
      unauthConfirmTimer = null;
    }
  }

  function reportAuthState(authed, hardRedirect) {
    if (authed) {
      everSignedInInPage = true;
      clearUnauthConfirmTimer();
      if (lastAuthSent !== true) {
        lastAuthSent = true;
        post({ type: 'auth_state', authenticated: true, hard_redirect: false, confirmed_unauth: false });
      }
      return;
    }

    // Gerçek accounts.google.* yönlendirmesinde beklemeden hemen bildir
    if (hardRedirect || location.hostname.includes('accounts.google.')) {
      clearUnauthConfirmTimer();
      if (lastAuthSent !== false) {
        lastAuthSent = false;
        post({ type: 'auth_state', authenticated: false, hard_redirect: true, confirmed_unauth: true });
      }
      return;
    }

    // Sohbet geçişi, SPA hidrasyonu veya aktif yanıt akışı sırasında DOM geçici olarak boşalabilir;
    // oturum düşmesi sayma ve bekleyen sayacı sıfırla.
    if (loadWatchTimer !== null || activeStreamTurnId !== 0) {
      clearUnauthConfirmTimer();
      return;
    }

    const now = Date.now();
    if (unauthFirstSeenMs === 0) {
      unauthFirstSeenMs = now;
    }
    const elapsed = now - unauthFirstSeenMs;
    if (elapsed >= AUTH_LOSS_CONFIRM_MS) {
      clearUnauthConfirmTimer();
      if (lastAuthSent !== false) {
        lastAuthSent = false;
        post({
          type: 'auth_state',
          authenticated: false,
          hard_redirect: isHardSignInPage(),
          confirmed_unauth: true
        });
      }
      return;
    }

    if (!unauthConfirmTimer) {
      const delay = Math.min(500, Math.max(200, AUTH_LOSS_CONFIRM_MS - elapsed + 30));
      unauthConfirmTimer = setTimeout(() => {
        unauthConfirmTimer = null;
        reportAuthState(isUserSignedIn(), location.hostname.includes('accounts.google.'));
      }, delay);
    }
  }

  function syncAll(allowModelProbe) {
    const authed = isUserSignedIn();
    reportAuthState(authed, location.hostname.includes('accounts.google.'));
    if (authed) {
      syncUserProfile(!!allowModelProbe);
      syncConversations();
      syncLiveModels(!!allowModelProbe || !modelsHydrated);
    }
  }

  // SPA hidrasyonunu yakalamak için kademeli eşitleme + CPU dostu (throttled/debounced) DOM gözlemcisi
  let bgDebounce = null;
  let lastBgSyncMs = 0;
  const startBackgroundHydrationWatcher = () => {
    [700, 2000, 4500].forEach((ms) => {
      setTimeout(() => {
        if (modelOpBusy || sidebarPagingBusy || sidebarDeleteBusy || activeStreamTurnId !== 0) return;
        syncAll(!modelsHydrated);
      }, ms);
    });
    if (document.body) {
      const obs = new MutationObserver(() => {
        // Aktif akış, sohbet yükleme, silme veya sayfalama sırasında arka plan taramasını uyandırıp CPU harcama
        if (modelOpBusy || sidebarPagingBusy || sidebarDeleteBusy || activeStreamTurnId !== 0 || loadWatchTimer !== null) {
          return;
        }
        const fullyHydrated = modelsHydrated && discoveredConversations.length > 0 && !!lastProfileHash;
        const minCooldown = fullyHydrated ? 4000 : 1200;
        const debounceDelay = fullyHydrated ? 1800 : 900;
        const elapsed = Date.now() - lastBgSyncMs;
        const waitMs = Math.max(debounceDelay, minCooldown - elapsed);
        if (bgDebounce) clearTimeout(bgDebounce);
        bgDebounce = setTimeout(() => {
          bgDebounce = null;
          if (modelOpBusy || sidebarPagingBusy || sidebarDeleteBusy || activeStreamTurnId !== 0 || loadWatchTimer !== null) {
            return;
          }
          lastBgSyncMs = Date.now();
          syncAll(!modelsHydrated);
        }, waitMs);
      });
      obs.observe(document.body, { childList: true, subtree: true });
    }
  };

  window.__geminiDesktop = {
    sendPrompt,
    stopGeneration,
    syncConversations,
    loadMoreConversations,
    deleteConversation,
    refreshModels: refreshModelsNow,
    syncAll: () => {
      const authed = isUserSignedIn();
      reportAuthState(authed, location.hostname.includes('accounts.google.'));
      if (authed) {
        syncUserProfile(true);
        syncLiveModels(true);
        forceRefreshConversationsFromTop();
      }
    },
    selectConversation,
    observeLoadedConversation: (reqId, rid) => observeLoadedConversation(reqId, rid, '', false),
    selectModel: selectModelInWeb,
    selectThinkingLevel: selectThinkingLevelInWeb,
    fetchMedia,
    newChat: () => {
      activeLoadRequestId = 0;
      stopLoadWatchers();
      clearUnauthConfirmTimer();
      clickNewChatButton();
    }
  };

  if (document.readyState === 'loading') {
    window.addEventListener('DOMContentLoaded', startBackgroundHydrationWatcher);
  } else {
    startBackgroundHydrationWatcher();
  }
})();"#;

/// Canlı DOM geri okumasından (readback) dönen gerçek model adı ile istenen modelin
/// gerçekten uyuşup uyuşmadığını Türkçe karakter uyumlu olarak doğrular.
pub fn does_verified_model_match(
    requested: &str,
    actual: &str,
    models: &[LiveModelOption],
) -> bool {
    let req = crate::backend::session::tr_lower(requested.trim());
    let act = crate::backend::session::tr_lower(actual.trim());
    if req.is_empty() || act.is_empty() {
        return false;
    }
    if req == act || act.contains(&req) || req.contains(&act) {
        return true;
    }
    // Seçili (checkmark'lı) model satırının başlığı veya kısa adı istenen modelle örtüşüyorsa teyit et
    if let Some(sel) = models.iter().find(|m| m.selected) {
        let sel_short = crate::backend::session::tr_lower(sel.short_name.trim());
        let sel_title = crate::backend::session::tr_lower(sel.title.trim());
        if (!sel_short.is_empty() && (sel_short == req || sel_short.contains(&req)))
            || (!sel_title.is_empty() && (sel_title == req || sel_title.contains(&req)))
        {
            return true;
        }
    }
    false
}

/// `WebMessageReceived` köprü (IPC) mesajlarının yalnızca resmi `https://gemini.google.com`
/// kökeninden geldiğini doğrular; üçüncü parti iframe'ler veya sahte origin'ler reddedilir.
pub fn is_allowed_bridge_origin(source_uri: &str) -> bool {
    let Ok(parsed) = url::Url::parse(source_uri.trim()) else {
        return false;
    };
    parsed.scheme().eq_ignore_ascii_case("https")
        && parsed.port().is_none()
        && parsed
            .host_str()
            .map(|h| h.eq_ignore_ascii_case("gemini.google.com"))
            .unwrap_or(false)
}

/// Gizli WebView2 içinde yalnızca Gemini ve Google kimlik doğrulama / oturum alan adlarına
/// gezintiye izin verir; alakasız harici adresler veya tehlikeli şemalar engellenir.
pub fn is_allowed_webview_navigation_url(raw_uri: &str) -> bool {
    let trimmed = raw_uri.trim();
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return true;
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return false;
    };
    if !parsed.scheme().eq_ignore_ascii_case("https") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host_lower = host.to_ascii_lowercase();
    if matches!(
        host_lower.as_str(),
        "gemini.google.com"
            | "accounts.google.com"
            | "accounts.youtube.com"
            | "myaccount.google.com"
            | "ogs.google.com"
            | "consent.google.com"
            | "consent.youtube.com"
            | "gds.google.com"
            | "www.google.com"
            | "ssl.gstatic.com"
    ) {
        return true;
    }
    // Bölgesel Google oturum ve onay alanları (örn. accounts.google.com.tr, consent.google.com.tr, www.google.com.tr)
    for prefix in ["accounts.google.", "consent.google.", "www.google."] {
        if let Some(suffix) = host_lower.strip_prefix(prefix) {
            let parts: Vec<&str> = suffix.split('.').collect();
            if (parts.len() == 1 || parts.len() == 2)
                && parts
                    .iter()
                    .all(|p| (2..=3).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_lowercase()))
            {
                return true;
            }
        }
    }
    false
}

/// URL'nin aktif Google Gemini sohbet uygulaması rotasında (`/app` veya `/u/<n>/app`) olup olmadığını kontrol eder.
pub fn is_gemini_app_route(raw_uri: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw_uri.trim()) else {
        return false;
    };
    if !parsed.scheme().eq_ignore_ascii_case("https") {
        return false;
    }
    if !parsed
        .host_str()
        .map(|h| h.eq_ignore_ascii_case("gemini.google.com"))
        .unwrap_or(false)
    {
        return false;
    }
    let path = parsed.path();
    if path == "/app" || path.starts_with("/app/") {
        return true;
    }
    if let Some(rest) = path.strip_prefix("/u/") {
        let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits_len > 0 {
            let after_idx = &rest[digits_len..];
            return after_idx == "/app" || after_idx.starts_with("/app/");
        }
    }
    false
}

/// URL'nin Google giriş veya çerez onay ekranına yönlenip yönlenmediğini kontrol eder.
pub fn is_auth_or_consent_uri(raw_uri: &str) -> bool {
    let lower = raw_uri.trim().to_ascii_lowercase();
    lower.contains("accounts.google.")
        || lower.contains("servicelogin")
        || lower.contains("consent.google.")
}

/// Sorgu (query), parça (hash) ve kullanıcı bilgisi olmadan yalnızca güvenli `host+pathname` üretir.
pub fn safe_host_and_path(raw_uri: &str) -> String {
    let trimmed = raw_uri.trim();
    if trimmed.is_empty() {
        return "none".to_owned();
    }
    if trimmed.eq_ignore_ascii_case("about:blank") {
        return "about:blank".to_owned();
    }
    match url::Url::parse(trimmed) {
        Ok(parsed) => {
            let host = parsed.host_str().unwrap_or("");
            let path = parsed.path();
            if host.is_empty() {
                "unknown".to_owned()
            } else {
                format!("{host}{path}")
            }
        }
        Err(_) => "invalid".to_owned(),
    }
}

/// Oturumsuz durumun geçici SPA hidrasyon boşluğu olmadığını doğrulamak için gereken kesintisiz süre.
pub const AUTH_LOSS_CONFIRM_DURATION: std::time::Duration =
    std::time::Duration::from_millis(2800);

/// WebView2 GPU çocuk sürecini (`--type=gpu-process`) devre dışı bırakarak belirgin RAM tasarrufu
/// sağlar. Etkileşimli Google girişi veya uzun yanıt akışı sırasında yazılımsal çizim CPU artışı
/// oluşturursa tek satırda `false` yapılarak donanım GPU geri açılabilir.
pub const WEBVIEW_DISABLE_GPU: bool = true;

/// Gizli WebView2 köprüsünün tamamen boşta kaldıktan sonra `ICoreWebView2_3::TrySuspend` ile
/// askıya alınmadan önce bekleyeceği hareketsizlik süresi (45 saniye).
pub const IDLE_SUSPEND_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(45);

/// Çökme riski olmayan, yalın ve gizlilik-sertleştirilmiş WebView2 Chromium başlatma argümanlarını üretir.
/// Bilinçli olarak `--single-process` veya agresif V8 heap sınırı kullanmaz.
pub fn build_webview_browser_arguments(disable_gpu: bool) -> String {
    let mut args = String::from(
        "--disable-extensions \
         --disable-background-networking \
         --disable-component-update \
         --disable-sync \
         --mute-audio \
         --disable-default-apps \
         --disable-features=msWebOOUI,msPdfOOUI,Translate,OptimizationHints,MediaRouter \
         --renderer-process-limit=1 \
         --autoplay-policy=no-user-gesture-required \
         --disable-breakpad \
         --disable-crash-reporter \
         --no-pings \
         --disable-background-timer-throttling \
         --disable-renderer-backgrounding \
         --disable-backgrounding-occluded-windows",
    );
    if disable_gpu {
        args.push_str(" --disable-gpu");
    }
    args
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuspendLifecycle {
    Active,
    Suspending {
        generation: u64,
        started_at: std::time::Instant,
        cancel_requested: bool,
    },
    Suspended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeDecision {
    AlreadyActive,
    NeedResumeNow,
    WaitForSuspendCompletion,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuspendCompletionAction {
    StaySuspended,
    ResumeAndDrainQueued,
    RestoreVisibleAndStayActive,
}

/// Yalnızca STA iş parçacığına ait, yarış-durumsuz (race-free) `TrySuspend` / `Resume`
/// yaşam döngüsü durum makinesi.
/// - Giriş penceresi açıkken, yanıt akarken, sohbet yüklenirken, sayfalama/model/medya
///   veya gezinti aktifken kesinlikle askıya almaz.
/// - Son tamamlanan etkinlikten itibaren en az 45 saniye tam hareketsizlik bekler.
#[derive(Debug)]
pub struct WebViewSuspendStateMachine {
    lifecycle: SuspendLifecycle,
    generation: u64,
    suspend_supported: bool,
    auth_visible: bool,
    active_stream: bool,
    active_load: bool,
    navigation_in_flight: bool,
    pending_model_ops: Vec<std::time::Instant>,
    pending_sidebar_ops: Vec<std::time::Instant>,
    pending_media_fetches: Vec<std::time::Instant>,
    last_activity_at: std::time::Instant,
}

impl WebViewSuspendStateMachine {
    const MODEL_OP_STALE_SECS: u64 = 18;
    const SIDEBAR_OP_STALE_SECS: u64 = 20;
    const MEDIA_OP_STALE_SECS: u64 = 12;
    const SUSPENDING_STALL_SECS: u64 = 5;

    pub fn new(now: std::time::Instant) -> Self {
        Self {
            lifecycle: SuspendLifecycle::Active,
            generation: 0,
            suspend_supported: true,
            auth_visible: false,
            active_stream: false,
            active_load: false,
            navigation_in_flight: false,
            pending_model_ops: Vec::new(),
            pending_sidebar_ops: Vec::new(),
            pending_media_fetches: Vec::new(),
            last_activity_at: now,
        }
    }

    #[cfg(test)]
    pub fn lifecycle(&self) -> SuspendLifecycle {
        self.lifecycle
    }

    pub fn mark_unsupported(&mut self) {
        self.suspend_supported = false;
        self.lifecycle = SuspendLifecycle::Active;
    }

    pub fn note_activity(&mut self, now: std::time::Instant) {
        self.last_activity_at = now;
    }

    pub fn set_auth_visible(&mut self, visible: bool, now: std::time::Instant) {
        self.auth_visible = visible;
        self.last_activity_at = now;
    }

    pub fn set_active_stream(&mut self, active: bool, now: std::time::Instant) {
        self.active_stream = active;
        self.last_activity_at = now;
    }

    pub fn set_active_load(&mut self, active: bool, now: std::time::Instant) {
        self.active_load = active;
        self.last_activity_at = now;
    }

    pub fn set_navigation_in_flight(&mut self, in_flight: bool, now: std::time::Instant) {
        self.navigation_in_flight = in_flight;
        self.last_activity_at = now;
    }

    pub fn begin_model_op(&mut self, now: std::time::Instant) {
        self.prune_stale_ops(now);
        self.pending_model_ops.push(now);
        self.last_activity_at = now;
    }

    pub fn finish_model_op(&mut self, now: std::time::Instant) {
        self.prune_stale_ops(now);
        if !self.pending_model_ops.is_empty() {
            self.pending_model_ops.remove(0);
        }
        self.last_activity_at = now;
    }

    pub fn begin_sidebar_op(&mut self, now: std::time::Instant) {
        self.prune_stale_ops(now);
        self.pending_sidebar_ops.push(now);
        self.last_activity_at = now;
    }

    pub fn finish_sidebar_op(&mut self, now: std::time::Instant) {
        self.prune_stale_ops(now);
        if !self.pending_sidebar_ops.is_empty() {
            self.pending_sidebar_ops.remove(0);
        }
        self.last_activity_at = now;
    }

    pub fn begin_media_fetch(&mut self, now: std::time::Instant) {
        self.prune_stale_ops(now);
        self.pending_media_fetches.push(now);
        self.last_activity_at = now;
    }

    pub fn finish_media_fetch(&mut self, now: std::time::Instant) {
        self.prune_stale_ops(now);
        if !self.pending_media_fetches.is_empty() {
            self.pending_media_fetches.remove(0);
        }
        self.last_activity_at = now;
    }

    fn prune_stale_ops(&mut self, now: std::time::Instant) {
        let model_max = std::time::Duration::from_secs(Self::MODEL_OP_STALE_SECS);
        let sidebar_max = std::time::Duration::from_secs(Self::SIDEBAR_OP_STALE_SECS);
        let media_max = std::time::Duration::from_secs(Self::MEDIA_OP_STALE_SECS);
        self.pending_model_ops
            .retain(|t| now.saturating_duration_since(*t) < model_max);
        self.pending_sidebar_ops
            .retain(|t| now.saturating_duration_since(*t) < sidebar_max);
        self.pending_media_fetches
            .retain(|t| now.saturating_duration_since(*t) < media_max);
    }

    pub fn is_busy(&mut self, now: std::time::Instant) -> bool {
        self.prune_stale_ops(now);
        self.auth_visible
            || self.active_stream
            || self.active_load
            || self.navigation_in_flight
            || !self.pending_model_ops.is_empty()
            || !self.pending_sidebar_ops.is_empty()
            || !self.pending_media_fetches.is_empty()
    }

    pub fn can_begin_suspend(&mut self, now: std::time::Instant) -> bool {
        if !self.suspend_supported || !matches!(self.lifecycle, SuspendLifecycle::Active) {
            return false;
        }
        if self.is_busy(now) {
            return false;
        }
        now.saturating_duration_since(self.last_activity_at) >= IDLE_SUSPEND_COOLDOWN
    }

    /// Yalnızca `Active` ve tamamen boştayken bir sonraki tek-seferlik Win32 timer gecikmesini (ms)
    /// döndürür; meşgul, askıda veya desteklenmeyen durumlarda `None` döner (0 arka plan tik).
    pub fn remaining_cooldown_ms(&mut self, now: std::time::Instant) -> Option<u32> {
        if !self.suspend_supported || !matches!(self.lifecycle, SuspendLifecycle::Active) {
            return None;
        }
        if self.is_busy(now) {
            return None;
        }
        let elapsed = now.saturating_duration_since(self.last_activity_at);
        let remaining = IDLE_SUSPEND_COOLDOWN.saturating_sub(elapsed);
        Some(remaining.as_millis().clamp(1_000, 60_000) as u32)
    }

    pub fn begin_suspend(&mut self, now: std::time::Instant) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        let gen = self.generation;
        self.lifecycle = SuspendLifecycle::Suspending {
            generation: gen,
            started_at: now,
            cancel_requested: false,
        };
        gen
    }

    /// Herhangi bir komut, JS çağrısı, gezinti veya giriş penceresi açma öncesinde çağrılır.
    pub fn request_wake(&mut self, now: std::time::Instant) -> WakeDecision {
        self.last_activity_at = now;
        match &mut self.lifecycle {
            SuspendLifecycle::Active => WakeDecision::AlreadyActive,
            SuspendLifecycle::Suspended => {
                self.lifecycle = SuspendLifecycle::Active;
                WakeDecision::NeedResumeNow
            }
            SuspendLifecycle::Suspending {
                cancel_requested, ..
            } => {
                *cancel_requested = true;
                WakeDecision::WaitForSuspendCompletion
            }
        }
    }

    pub fn on_suspend_completed(
        &mut self,
        generation: u64,
        succeeded: bool,
        now: std::time::Instant,
    ) -> SuspendCompletionAction {
        let matches_active = matches!(
            self.lifecycle,
            SuspendLifecycle::Suspending { generation: g, .. } if g == generation
        );
        if !matches_active {
            return if succeeded {
                SuspendCompletionAction::ResumeAndDrainQueued
            } else {
                SuspendCompletionAction::RestoreVisibleAndStayActive
            };
        }

        let cancelled = matches!(
            self.lifecycle,
            SuspendLifecycle::Suspending {
                cancel_requested: true,
                ..
            }
        );

        if cancelled || self.is_busy(now) {
            self.lifecycle = SuspendLifecycle::Active;
            self.last_activity_at = now;
            if succeeded {
                SuspendCompletionAction::ResumeAndDrainQueued
            } else {
                SuspendCompletionAction::RestoreVisibleAndStayActive
            }
        } else if succeeded {
            self.lifecycle = SuspendLifecycle::Suspended;
            SuspendCompletionAction::StaySuspended
        } else {
            self.lifecycle = SuspendLifecycle::Active;
            self.last_activity_at = now;
            SuspendCompletionAction::RestoreVisibleAndStayActive
        }
    }

    pub fn is_suspending_stalled(&self, now: std::time::Instant) -> bool {
        matches!(
            self.lifecycle,
            SuspendLifecycle::Suspending { started_at, .. }
                if now.saturating_duration_since(started_at)
                    >= std::time::Duration::from_secs(Self::SUSPENDING_STALL_SECS)
        )
    }

    pub fn force_recover_from_stall(&mut self, now: std::time::Instant) {
        self.lifecycle = SuspendLifecycle::Active;
        self.last_activity_at = now;
    }
}

/// Oturum zaten doğrulanmışken sohbet değiştirme veya SPA yönlendirmesi sırasında oluşan
/// anlık DOM boşluklarının sahte `AuthRequired` uyarısı üretmesini engeller.
#[derive(Debug, Default)]
pub struct AuthLossGuard {
    authenticated_once: bool,
    last_navigation_at: Option<std::time::Instant>,
    unauth_since: Option<std::time::Instant>,
}

impl AuthLossGuard {
    pub fn on_authenticated(&mut self) {
        self.authenticated_once = true;
        self.unauth_since = None;
    }

    pub fn on_explicit_sign_out(&mut self) {
        self.authenticated_once = false;
        self.last_navigation_at = None;
        self.unauth_since = None;
    }

    pub fn on_hard_auth_redirect(&mut self) {
        self.authenticated_once = false;
        self.last_navigation_at = None;
        self.unauth_since = None;
    }

    pub fn on_navigation_or_load_activity(&mut self, now: std::time::Instant) {
        self.last_navigation_at = Some(now);
        self.unauth_since = None;
    }

    /// `true` dönerse `AuthRequired` durumu kesin olarak doğrulanmıştır (gerçek `accounts.google.*`
    /// yönlendirmesi veya yüklenme dışı kesintisiz >= 2.8 sn oturumsuzluk).
    pub fn should_emit_auth_required(
        &mut self,
        now: std::time::Instant,
        is_accounts_redirect: bool,
        is_loading_conversation: bool,
        confirmed_by_bridge_timer: bool,
    ) -> bool {
        if is_accounts_redirect {
            self.on_hard_auth_redirect();
            return true;
        }
        if is_loading_conversation {
            self.unauth_since = None;
            return false;
        }
        if self.authenticated_once {
            if let Some(nav_at) = self.last_navigation_at {
                if now.duration_since(nav_at) < AUTH_LOSS_CONFIRM_DURATION {
                    self.unauth_since = None;
                    return false;
                }
            }
        }
        if confirmed_by_bridge_timer {
            self.authenticated_once = false;
            self.unauth_since = None;
            return true;
        }
        let started = *self.unauth_since.get_or_insert(now);
        if now.duration_since(started) >= AUTH_LOSS_CONFIRM_DURATION {
            self.authenticated_once = false;
            self.unauth_since = None;
            true
        } else {
            false
        }
    }
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use base64::Engine;
    use super::{
        is_allowed_bridge_origin, is_allowed_webview_navigation_url, is_auth_or_consent_uri,
        is_gemini_app_route, safe_host_and_path,
    };
    use std::cell::RefCell;
    use std::rc::{Rc, Weak};
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2, ICoreWebView2Controller,
        ICoreWebView2Environment, ICoreWebView2EnvironmentOptions, ICoreWebView2Settings3,
        ICoreWebView2Settings4, ICoreWebView2_19, ICoreWebView2_2, ICoreWebView2_3,
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_PERMISSION_STATE_DENY,
    };
    use webview2_com::{
        take_pwstr, AddScriptToExecuteOnDocumentCreatedCompletedHandler,
        CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
        CreateCoreWebView2EnvironmentCompletedHandler, ExecuteScriptCompletedHandler,
        GetCookiesCompletedHandler, NavigationCompletedEventHandler,
        NavigationStartingEventHandler, PermissionRequestedEventHandler, SourceChangedEventHandler,
        TrySuspendCompletedHandler, WebMessageReceivedEventHandler,
    };
    use windows::core::{w, Interface, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
        GetMessageW, GetWindowLongPtrW, KillTimer, PostQuitMessage, RegisterClassW,
        SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
        TranslateMessage, GWLP_USERDATA, GWL_EXSTYLE, MSG, SWP_FRAMECHANGED, SWP_NOACTIVATE,
        SWP_NOZORDER, SWP_SHOWWINDOW, SW_SHOW, SW_SHOWNOACTIVATE, WM_CLOSE, WM_DESTROY, WM_SIZE,
        WM_TIMER, WNDCLASSW, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        WS_OVERLAPPEDWINDOW,
    };

    const IDLE_SUSPEND_TIMER_ID: usize = 0x5756;
    const SUSPEND_FAILSAFE_TIMER_ID: usize = 0x5757;

    /// Gizli WebView2 penceresini `SetIsVisible(false)` ile uyutup Chromium IntersectionObserver
    /// ve portal motorunu dondurmak yerine ekran dışında (`-24000, -24000`, `TOOLWINDOW | NOACTIVATE`,
    /// Windows'un `-32000` simge-durumu koordinatından da kaçınarak) `SetIsVisible(true)` ile
    /// canlı tutar. 1920×1160 fiziksel boyut sayesinde %125–%150 Windows DPI'da bile sol çekmece açıktır.
    const HIDDEN_HOST_X: i32 = -24000;
    const HIDDEN_HOST_Y: i32 = -24000;
    const HIDDEN_HOST_W: i32 = 1920;
    const HIDDEN_HOST_H: i32 = 1160;

    struct StaContext {
        hwnd: HWND,
        self_weak: Weak<RefCell<StaContext>>,
        controller: Option<ICoreWebView2Controller>,
        webview: Option<ICoreWebView2>,
        job_handle: Option<HANDLE>,
        cmd_rx: Receiver<BridgeCommand>,
        event_tx: Sender<BridgeEvent>,
        cookie_vault: CookieVault,
        egui_ctx: egui::Context,
        auth_visible: bool,
        pending_commands: Vec<BridgeCommand>,
        /// `TrySuspend` tamamlanmayı beklerken gelen komutların yarış olmadan sırayla işleneceği kuyruk.
        post_resume_commands: Vec<BridgeCommand>,
        /// Yalnızca STA iş parçacığında yaşayan boşta `TrySuspend` / `Resume` durum makinesi.
        suspend_sm: WebViewSuspendStateMachine,
        /// Hızlı sohbet değiştirme yarışlarını (race condition) elemek için en son yükleme isteği.
        latest_load_request_id: u64,
        /// Tam sayfa gezintisi olursa yükleme gözlemcisini kaldığı yerden sürdürecek hedef.
        active_load_target: Option<(u64, String)>,
        /// Aktif yanıt akışının tur kimliği (URL /app/<id> olduğunda yerel sohbetle birleştirilir).
        active_stream_turn_id: Option<u64>,
        /// Gizli WebView2 `/app` dışındayken model yenileme istendiyse gezinti sonrası otomatik tetiklenir.
        pending_model_refresh_after_nav: bool,
        /// Sohbet geçişlerinde anlık sahte `AuthRequired` uyarılarını bastıran doğrulama koruyucusu.
        auth_guard: AuthLossGuard,
    }

    impl StaContext {
        fn emit(&self, event: BridgeEvent) {
            let _ = self.event_tx.send(event);
            self.egui_ctx.request_repaint();
        }

        fn kill_suspend_timers(&self) {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), IDLE_SUSPEND_TIMER_ID);
                let _ = KillTimer(Some(self.hwnd), SUSPEND_FAILSAFE_TIMER_ID);
            }
        }

        /// Yalnızca WebView2 tamamen boşta ve gizliyken tek-seferlik 45 sn Win32 zamanlayıcısı kurar;
        /// meşgul veya askıda iken zamanlayıcı tamamen kapalıdır (0 CPU, 0 egui repaint).
        fn schedule_idle_suspend_timer(&mut self) {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), IDLE_SUSPEND_TIMER_ID);
            }
            if self.webview.is_none() || self.controller.is_none() {
                return;
            }
            let now = std::time::Instant::now();
            if let Some(delay_ms) = self.suspend_sm.remaining_cooldown_ms(now) {
                unsafe {
                    let _ = SetTimer(Some(self.hwnd), IDLE_SUSPEND_TIMER_ID, delay_ms, None);
                }
            }
        }

        fn resume_webview_immediately(&mut self) {
            if let Some(wv) = &self.webview {
                if let Ok(wv3) = wv.cast::<ICoreWebView2_3>() {
                    unsafe {
                        if let Err(err) = wv3.Resume() {
                            tracing::debug!(
                                "ICoreWebView2_3::Resume uyarısı: {}",
                                scrub(&err.to_string())
                            );
                        } else {
                            tracing::debug!("WebView2 uykudan uyandırıldı (ICoreWebView2_3::Resume)");
                        }
                    }
                }
            }
            if let Some(ctrl) = &self.controller {
                unsafe {
                    let _ = ctrl.SetIsVisible(true);
                }
            }
            self.resize_controller_to_client();
        }

        /// Herhangi bir komut, JS yürütme veya pencere gösterme öncesinde WebView2'nin aktif
        /// olduğundan emin olur; `TrySuspend` havadaysa yarışı önlemek için komutu sıraya alır.
        fn ensure_awake_or_queue(&mut self, cmd: BridgeCommand) -> Option<BridgeCommand> {
            let now = std::time::Instant::now();
            match self.suspend_sm.request_wake(now) {
                WakeDecision::AlreadyActive => {
                    self.schedule_idle_suspend_timer();
                    Some(cmd)
                }
                WakeDecision::NeedResumeNow => {
                    self.resume_webview_immediately();
                    self.schedule_idle_suspend_timer();
                    Some(cmd)
                }
                WakeDecision::WaitForSuspendCompletion => {
                    self.post_resume_commands.push(cmd);
                    None
                }
            }
        }

        fn set_window_visible(&mut self, visible: bool) {
            let now = std::time::Instant::now();
            self.auth_visible = visible;
            self.suspend_sm.set_auth_visible(visible, now);
            unsafe {
                if visible {
                    SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, WS_EX_APPWINDOW.0 as isize);
                    let _ = SetWindowPos(
                        self.hwnd,
                        None,
                        100,
                        80,
                        1280,
                        880,
                        SWP_NOZORDER | SWP_FRAMECHANGED | SWP_SHOWWINDOW,
                    );
                    let _ = ShowWindow(self.hwnd, SW_SHOW);
                    let _ = SetForegroundWindow(self.hwnd);
                } else {
                    SetWindowLongPtrW(
                        self.hwnd,
                        GWL_EXSTYLE,
                        (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE).0 as isize,
                    );
                    let _ = SetWindowPos(
                        self.hwnd,
                        None,
                        HIDDEN_HOST_X,
                        HIDDEN_HOST_Y,
                        HIDDEN_HOST_W,
                        HIDDEN_HOST_H,
                        SWP_NOACTIVATE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_SHOWWINDOW,
                    );
                    let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                }
            }
            self.resize_controller_to_client();
            if let Some(ctrl) = &self.controller {
                unsafe {
                    // Aktif modda Chromium'un portal/DOM motorunu dondurmaması için görünür tut
                    let _ = ctrl.SetIsVisible(true);
                }
            }
            self.schedule_idle_suspend_timer();
            self.emit(BridgeEvent::AuthWindowVisibilityChanged(visible));
        }

        fn resize_controller_to_client(&self) {
            if let Some(ctrl) = &self.controller {
                let mut rc = RECT {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 1140,
                };
                unsafe {
                    if self.auth_visible
                        && GetClientRect(self.hwnd, &mut rc).is_ok()
                        && (rc.right - rc.left < 640 || rc.bottom - rc.top < 480)
                    {
                        rc = RECT {
                            left: 0,
                            top: 0,
                            right: 1280,
                            bottom: 860,
                        };
                    }
                    let _ = ctrl.SetBounds(rc);
                }
            }
        }

        fn execute_js(&self, script: &str) {
            let Some(wv) = &self.webview else {
                return;
            };
            let wide: Vec<u16> = script.encode_utf16().chain(std::iter::once(0)).collect();
            let handler = ExecuteScriptCompletedHandler::create(Box::new(|_, _| Ok(())));
            unsafe {
                let _ = wv.ExecuteScript(PCWSTR(wide.as_ptr()), &handler);
            }
        }

        fn current_source_uri(&self) -> String {
            let Some(wv) = &self.webview else {
                return String::new();
            };
            let mut uri_raw = PWSTR::null();
            if unsafe { wv.Source(&mut uri_raw) }.is_ok() {
                take_pwstr(uri_raw)
            } else {
                String::new()
            }
        }

        fn navigate_to_gemini_app(&self) {
            let Some(wv) = &self.webview else {
                return;
            };
            let wide: Vec<u16> = GEMINI_HOME_URL
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                let _ = wv.Navigate(PCWSTR(wide.as_ptr()));
            }
        }

        fn sync_cookies(&self) {
            let Some(wv) = &self.webview else {
                return;
            };
            let Ok(wv2) = wv.cast::<ICoreWebView2_2>() else {
                return;
            };
            let Ok(cookie_mgr) = (unsafe { wv2.CookieManager() }) else {
                return;
            };

            let domains = [
                "https://gemini.google.com",
                "https://www.google.com",
                "https://accounts.google.com",
                "https://lh3.googleusercontent.com",
            ];

            for uri in domains {
                let vault = self.cookie_vault.clone();
                let event_tx = self.event_tx.clone();
                let egui_ctx = self.egui_ctx.clone();
                let wide_uri: Vec<u16> = uri.encode_utf16().chain(std::iter::once(0)).collect();

                let handler = GetCookiesCompletedHandler::create(Box::new(move |res, list| {
                    if res.is_err() {
                        return Ok(());
                    }
                    let Some(list) = list else {
                        return Ok(());
                    };
                    let mut count = 0u32;
                    unsafe {
                        if list.Count(&mut count).is_err() {
                            return Ok(());
                        }
                    }

                    let mut batch = Vec::with_capacity(count as usize);
                    for i in 0..count {
                        let Ok(cookie) = (unsafe { list.GetValueAtIndex(i) }) else {
                            continue;
                        };
                        let mut name_raw = PWSTR::null();
                        let mut val_raw = PWSTR::null();
                        let mut dom_raw = PWSTR::null();
                        let mut path_raw = PWSTR::null();
                        let mut is_secure = windows_core::BOOL(0);

                        unsafe {
                            let _ = cookie.Name(&mut name_raw);
                            let _ = cookie.Value(&mut val_raw);
                            let _ = cookie.Domain(&mut dom_raw);
                            let _ = cookie.Path(&mut path_raw);
                            let _ = cookie.IsSecure(&mut is_secure);
                        }

                        let name = take_pwstr(name_raw);
                        let value = take_pwstr(val_raw);
                        let domain = take_pwstr(dom_raw);
                        let path = take_pwstr(path_raw);

                        if !name.is_empty() && !value.is_empty() {
                            batch.push(SessionCookie {
                                name,
                                value: SensitiveString::new(value),
                                domain,
                                path,
                                is_secure: is_secure.as_bool(),
                            });
                        }
                    }

                    if !batch.is_empty() {
                        vault.upsert_batch(batch);
                        let _ = event_tx.send(BridgeEvent::CookiesSynced {
                            count: vault.count(),
                        });
                        egui_ctx.request_repaint();
                    }
                    Ok(())
                }));

                unsafe {
                    let _ = cookie_mgr.GetCookies(PCWSTR(wide_uri.as_ptr()), &handler);
                }
            }
        }

        fn handle_command(&mut self, cmd: BridgeCommand) -> bool {
            if matches!(cmd, BridgeCommand::Shutdown) {
                self.kill_suspend_timers();
                self.post_resume_commands.clear();
                if let Some(ctrl) = self.controller.take() {
                    unsafe {
                        let _ = ctrl.Close();
                    }
                }
                self.webview = None;
                unsafe {
                    let _ = DestroyWindow(self.hwnd);
                }
                return true;
            }

            if self.webview.is_none() {
                match cmd {
                    BridgeCommand::SetAuthWindowVisible(v) => self.set_window_visible(v),
                    BridgeCommand::FetchMedia { request_id, .. } => {
                        self.emit(BridgeEvent::MediaFetchFailed {
                            request_id,
                            reason: "WebView2 başlatılıyor; yerel HTTP yedeğine geçiliyor"
                                .to_owned(),
                        });
                    }
                    other => self.pending_commands.push(other),
                }
                return false;
            }

            let Some(cmd) = self.ensure_awake_or_queue(cmd) else {
                return false;
            };
            let now = std::time::Instant::now();

            match cmd {
                BridgeCommand::SendPrompt {
                    turn_id,
                    is_new_chat,
                    expected_remote_id,
                    prompt,
                    attachments,
                } => {
                    self.active_load_target = None;
                    self.active_stream_turn_id = Some(turn_id);
                    self.suspend_sm.set_active_load(false, now);
                    self.suspend_sm.set_active_stream(true, now);
                    self.auth_guard.on_navigation_or_load_activity(now);
                    #[derive(Serialize)]
                    struct JsPromptPayload<'a> {
                        turn_id: u64,
                        is_new_chat: bool,
                        expected_remote_id: Option<&'a str>,
                        prompt: &'a str,
                        attachments: &'a [UploadAttachmentPayload],
                    }
                    let payload = JsPromptPayload {
                        turn_id,
                        is_new_chat,
                        expected_remote_id: expected_remote_id.as_deref(),
                        prompt: &prompt,
                        attachments: &attachments,
                    };
                    if let Ok(json) = serde_json::to_string(&payload) {
                        self.execute_js(&format!(
                            "window.__geminiDesktop && window.__geminiDesktop.sendPrompt({json});"
                        ));
                    }
                }
                BridgeCommand::StopGeneration => {
                    self.active_stream_turn_id = None;
                    self.suspend_sm.set_active_stream(false, now);
                    self.execute_js(
                        "window.__geminiDesktop && window.__geminiDesktop.stopGeneration();",
                    );
                }
                BridgeCommand::NewChat => {
                    self.active_load_target = None;
                    self.active_stream_turn_id = None;
                    self.suspend_sm.set_active_load(false, now);
                    self.suspend_sm.set_active_stream(false, now);
                    self.latest_load_request_id = self.latest_load_request_id.wrapping_add(1);
                    self.auth_guard.on_navigation_or_load_activity(now);
                    self.execute_js("window.__geminiDesktop && window.__geminiDesktop.newChat();");
                }
                BridgeCommand::SelectConversation {
                    request_id,
                    remote_id,
                    force_navigate,
                } => {
                    self.latest_load_request_id = request_id;
                    self.active_load_target = Some((request_id, remote_id.clone()));
                    self.suspend_sm.set_active_load(true, now);
                    self.auth_guard.on_navigation_or_load_activity(now);
                    if let Ok(json_id) = serde_json::to_string(&remote_id) {
                        self.execute_js(&format!(
                            "window.__geminiDesktop && window.__geminiDesktop.selectConversation({request_id}, {json_id}, {force_navigate});"
                        ));
                    }
                }
                BridgeCommand::LoadMoreConversations { request_id } => {
                    self.suspend_sm.begin_sidebar_op(now);
                    // Sayfalama sırasında Chromium IntersectionObserver'ının kesinlikle canlı kalması
                    // için görünürlük bayrağını (ekran dışı TOOLWINDOW üzerinde) pekiştir
                    if let Some(ctrl) = &self.controller {
                        unsafe {
                            let _ = ctrl.SetIsVisible(true);
                        }
                    }
                    self.execute_js(&format!(
                        "window.__geminiDesktop && window.__geminiDesktop.loadMoreConversations({request_id});"
                    ));
                }
                BridgeCommand::DeleteConversation { remote_id } => {
                    self.suspend_sm.begin_sidebar_op(now);
                    if self
                        .active_load_target
                        .as_ref()
                        .map(|(_, rid)| rid == &remote_id)
                        .unwrap_or(false)
                    {
                        self.active_load_target = None;
                        self.suspend_sm.set_active_load(false, now);
                    }
                    if let Some(ctrl) = &self.controller {
                        unsafe {
                            let _ = ctrl.SetIsVisible(true);
                        }
                    }
                    if let Ok(json_id) = serde_json::to_string(&remote_id) {
                        self.execute_js(&format!(
                            "window.__geminiDesktop && window.__geminiDesktop.deleteConversation({json_id});"
                        ));
                    }
                }
                BridgeCommand::RefreshModels => {
                    let cur_uri = self.current_source_uri();
                    if is_auth_or_consent_uri(&cur_uri) {
                        self.pending_model_refresh_after_nav = false;
                        self.auth_guard.on_hard_auth_redirect();
                        self.emit(BridgeEvent::AuthRedirectRequired);
                        self.emit(BridgeEvent::ModelsSyncFailed {
                            reason: format!(
                                "stage=auth_required url={}",
                                safe_host_and_path(&cur_uri)
                            ),
                            active_model: None,
                        });
                    } else if !is_gemini_app_route(&cur_uri) {
                        // about:blank veya gemini.google.com/ kökündeysek doğrudan /app'e git ve
                        // yükleme tamamlanır tamamlanmaz canlı model taramasını tetikle
                        self.pending_model_refresh_after_nav = true;
                        self.suspend_sm.begin_model_op(now);
                        self.navigate_to_gemini_app();
                    } else {
                        self.suspend_sm.begin_model_op(now);
                        self.sync_cookies();
                        self.execute_js(
                            "window.__geminiDesktop && window.__geminiDesktop.refreshModels();",
                        );
                    }
                }
                BridgeCommand::SelectModel {
                    request_id,
                    model_name,
                } => {
                    self.suspend_sm.begin_model_op(now);
                    if let Ok(json_name) = serde_json::to_string(&model_name) {
                        self.execute_js(&format!(
                            "window.__geminiDesktop && window.__geminiDesktop.selectModel({request_id}, {json_name});"
                        ));
                    }
                }
                BridgeCommand::SelectThinkingLevel { request_id, level } => {
                    self.suspend_sm.begin_model_op(now);
                    let key = level.as_key();
                    if let Ok(json_lvl) = serde_json::to_string(key) {
                        self.execute_js(&format!(
                            "window.__geminiDesktop && window.__geminiDesktop.selectThinkingLevel({request_id}, {json_lvl});"
                        ));
                    }
                }
                BridgeCommand::SyncAll => {
                    self.suspend_sm.begin_sidebar_op(now);
                    self.sync_cookies();
                    self.execute_js("window.__geminiDesktop && window.__geminiDesktop.syncAll();");
                }
                BridgeCommand::FetchMedia { request_id, url } => {
                    if let Ok(json_url) = serde_json::to_string(&url) {
                        self.suspend_sm.begin_media_fetch(now);
                        self.execute_js(&format!(
                            "window.__geminiDesktop && window.__geminiDesktop.fetchMedia({request_id}, {json_url});"
                        ));
                    } else {
                        self.emit(BridgeEvent::MediaFetchFailed {
                            request_id,
                            reason: "Geçersiz görsel URL'i".to_owned(),
                        });
                    }
                }
                BridgeCommand::SetAuthWindowVisible(visible) => {
                    self.set_window_visible(visible);
                    if !visible {
                        let cur_uri = self.current_source_uri();
                        if !is_gemini_app_route(&cur_uri) && !is_auth_or_consent_uri(&cur_uri) {
                            self.navigate_to_gemini_app();
                        }
                    }
                }
                BridgeCommand::ReloadSession => {
                    self.suspend_sm.set_navigation_in_flight(true, now);
                    if let Some(wv) = &self.webview {
                        let wide: Vec<u16> = GEMINI_HOME_URL
                            .encode_utf16()
                            .chain(std::iter::once(0))
                            .collect();
                        unsafe {
                            let _ = wv.Navigate(PCWSTR(wide.as_ptr()));
                        }
                    }
                }
                BridgeCommand::SignOut => {
                    self.cookie_vault.clear();
                    self.active_load_target = None;
                    self.active_stream_turn_id = None;
                    self.suspend_sm.set_active_load(false, now);
                    self.suspend_sm.set_active_stream(false, now);
                    self.auth_guard.on_explicit_sign_out();
                    if let Some(wv) = &self.webview {
                        if let Ok(wv2) = wv.cast::<ICoreWebView2_2>() {
                            if let Ok(cookie_mgr) = unsafe { wv2.CookieManager() } {
                                unsafe {
                                    let _ = cookie_mgr.DeleteAllCookies();
                                }
                            }
                        }
                        let wide: Vec<u16> = GEMINI_HOME_URL
                            .encode_utf16()
                            .chain(std::iter::once(0))
                            .collect();
                        unsafe {
                            let _ = wv.Navigate(PCWSTR(wide.as_ptr()));
                        }
                    }
                    self.emit(BridgeEvent::SignedOut);
                    self.emit(BridgeEvent::StatusChanged(BridgeStatus::AuthRequired));
                }
                BridgeCommand::Shutdown => unreachable!(),
            }
            self.schedule_idle_suspend_timer();
            false
        }

        fn process_all_queued_commands(&mut self) -> bool {
            let mut batch = Vec::new();
            while let Ok(cmd) = self.cmd_rx.try_recv() {
                batch.push(cmd);
            }
            // Hızlı art arda sohbet tıklamalarında yalnızca en son SelectConversation hedefini çalıştır;
            // aradaki eskimiş (stale) navigasyonları WebView2'ye hiç göndermeden iptal et.
            let latest_select_idx = batch
                .iter()
                .rposition(|c| matches!(c, BridgeCommand::SelectConversation { .. }));

            for (idx, cmd) in batch.into_iter().enumerate() {
                if matches!(cmd, BridgeCommand::SelectConversation { .. })
                    && Some(idx) != latest_select_idx
                {
                    continue;
                }
                if self.handle_command(cmd) {
                    return true;
                }
            }
            false
        }

        fn flush_pending_after_ready(&mut self) {
            let queued = std::mem::take(&mut self.pending_commands);
            for cmd in queued {
                let _ = self.handle_command(cmd);
            }
        }
    }

    fn create_kill_on_close_job() -> Option<HANDLE> {
        unsafe {
            let job = CreateJobObjectW(None, PCWSTR::null()).ok()?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let res = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const core::ffi::c_void,
                core::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if res.is_ok() {
                Some(job)
            } else {
                let _ = CloseHandle(job);
                None
            }
        }
    }

    fn assign_pid_to_job(job: HANDLE, pid: u32) {
        if pid == 0 {
            return;
        }
        unsafe {
            if let Ok(proc_handle) = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid)
            {
                let _ = AssignProcessToJobObject(job, proc_handle);
                let _ = CloseHandle(proc_handle);
            }
        }
    }

    /// STA iş parçacığında `RefCell` yeniden-giriş güvenliği korunarak `ICoreWebView2_3::TrySuspend`
    /// başlatır. WebView2 gereği `TrySuspend` öncesi `SetIsVisible(false)` uygulanır; başarısızlık
    /// veya araya giren komut durumunda görünürlük ve `Resume()` kesintisiz geri alınır.
    fn try_begin_idle_suspend(state: &Rc<RefCell<StaContext>>) {
        let setup = {
            let Ok(mut ctx) = state.try_borrow_mut() else {
                return;
            };
            let now = std::time::Instant::now();
            if !ctx.suspend_sm.can_begin_suspend(now) {
                ctx.schedule_idle_suspend_timer();
                return;
            }
            let (Some(wv), Some(ctrl)) = (ctx.webview.clone(), ctx.controller.clone()) else {
                return;
            };
            let Ok(wv3) = wv.cast::<ICoreWebView2_3>() else {
                ctx.suspend_sm.mark_unsupported();
                tracing::debug!("ICoreWebView2_3 desteklenmiyor; idle TrySuspend devre dışı");
                return;
            };

            // Microsoft WebView2 kuralı: TrySuspend yalnızca IsVisible == FALSE iken başarılı olur
            unsafe {
                let _ = ctrl.SetIsVisible(false);
            }
            let gen = ctx.suspend_sm.begin_suspend(now);
            let hwnd = ctx.hwnd;
            unsafe {
                let _ = KillTimer(Some(hwnd), IDLE_SUSPEND_TIMER_ID);
                let _ = SetTimer(Some(hwnd), SUSPEND_FAILSAFE_TIMER_ID, 5_000, None);
            }
            (wv3, gen)
        };

        let (wv3, generation) = setup;
        let state_cb = Rc::clone(state);
        let handler = TrySuspendCompletedHandler::create(Box::new(move |res, is_successful| {
            let succeeded = res.is_ok() && is_successful;
            finish_try_suspend(&state_cb, generation, succeeded);
            Ok(())
        }));

        if let Err(err) = unsafe { wv3.TrySuspend(&handler) } {
            tracing::debug!(
                "ICoreWebView2_3::TrySuspend çağrısı başarısız: {}",
                scrub(&err.to_string())
            );
            finish_try_suspend(state, generation, false);
        }
    }

    fn finish_try_suspend(state: &Rc<RefCell<StaContext>>, generation: u64, succeeded: bool) {
        let queued_to_run = {
            let Ok(mut ctx) = state.try_borrow_mut() else {
                return;
            };
            unsafe {
                let _ = KillTimer(Some(ctx.hwnd), SUSPEND_FAILSAFE_TIMER_ID);
            }
            let now = std::time::Instant::now();
            match ctx.suspend_sm.on_suspend_completed(generation, succeeded, now) {
                SuspendCompletionAction::StaySuspended => {
                    tracing::debug!("WebView2 boşta askıya alındı (ICoreWebView2_3::TrySuspend)");
                    Vec::new()
                }
                SuspendCompletionAction::ResumeAndDrainQueued => {
                    ctx.resume_webview_immediately();
                    let queued = std::mem::take(&mut ctx.post_resume_commands);
                    if queued.is_empty() {
                        ctx.schedule_idle_suspend_timer();
                    }
                    queued
                }
                SuspendCompletionAction::RestoreVisibleAndStayActive => {
                    if let Some(ctrl) = &ctx.controller {
                        unsafe {
                            let _ = ctrl.SetIsVisible(true);
                        }
                    }
                    ctx.resize_controller_to_client();
                    let queued = std::mem::take(&mut ctx.post_resume_commands);
                    ctx.schedule_idle_suspend_timer();
                    queued
                }
            }
        };

        if !queued_to_run.is_empty() {
            if let Ok(mut ctx) = state.try_borrow_mut() {
                for cmd in queued_to_run {
                    if ctx.handle_command(cmd) {
                        break;
                    }
                }
            }
        }
    }

    unsafe extern "system" fn bridge_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<StaContext>;
        if !ptr.is_null() {
            let ctx_cell = &*ptr;
            match msg {
                WM_APP_BRIDGE_CMD => {
                    if let Ok(mut guard) = ctx_cell.try_borrow_mut() {
                        guard.process_all_queued_commands();
                    }
                    return LRESULT(0);
                }
                WM_TIMER => {
                    let timer_id = wparam.0;
                    if timer_id == IDLE_SUSPEND_TIMER_ID {
                        let _ = KillTimer(Some(hwnd), IDLE_SUSPEND_TIMER_ID);
                        let state_rc = ctx_cell
                            .try_borrow()
                            .ok()
                            .and_then(|g| g.self_weak.upgrade());
                        if let Some(rc) = state_rc {
                            try_begin_idle_suspend(&rc);
                        }
                        return LRESULT(0);
                    }
                    if timer_id == SUSPEND_FAILSAFE_TIMER_ID {
                        let _ = KillTimer(Some(hwnd), SUSPEND_FAILSAFE_TIMER_ID);
                        if let Ok(mut guard) = ctx_cell.try_borrow_mut() {
                            let now = std::time::Instant::now();
                            if guard.suspend_sm.is_suspending_stalled(now) {
                                guard.suspend_sm.force_recover_from_stall(now);
                                guard.resume_webview_immediately();
                                let queued = std::mem::take(&mut guard.post_resume_commands);
                                for cmd in queued {
                                    if guard.handle_command(cmd) {
                                        break;
                                    }
                                }
                                guard.schedule_idle_suspend_timer();
                            }
                        }
                        return LRESULT(0);
                    }
                }
                WM_SIZE => {
                    if let Ok(guard) = ctx_cell.try_borrow() {
                        guard.resize_controller_to_client();
                    }
                    return LRESULT(0);
                }
                WM_CLOSE => {
                    if let Ok(mut guard) = ctx_cell.try_borrow_mut() {
                        guard.set_window_visible(false);
                        guard.sync_cookies();
                        let cur_uri = guard.current_source_uri();
                        if !is_gemini_app_route(&cur_uri) && !is_auth_or_consent_uri(&cur_uri) {
                            guard.pending_model_refresh_after_nav = true;
                            guard.navigate_to_gemini_app();
                        } else {
                            guard.execute_js(
                                "window.__geminiDesktop && window.__geminiDesktop.syncAll();",
                            );
                        }
                        guard.schedule_idle_suspend_timer();
                    }
                    return LRESULT(0);
                }
                WM_DESTROY => {
                    let _ = KillTimer(Some(hwnd), IDLE_SUSPEND_TIMER_ID);
                    let _ = KillTimer(Some(hwnd), SUSPEND_FAILSAFE_TIMER_ID);
                    PostQuitMessage(0);
                    return LRESULT(0);
                }
                _ => {}
            }
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    pub fn run_sta_bridge(
        user_data_dir: PathBuf,
        cookie_vault: CookieVault,
        cmd_rx: Receiver<BridgeCommand>,
        event_tx: Sender<BridgeEvent>,
        egui_ctx: egui::Context,
        host_hwnd_out: Arc<AtomicIsize>,
    ) {
        let _ = event_tx.send(BridgeEvent::StatusChanged(BridgeStatus::Starting));
        egui_ctx.request_repaint();

        unsafe {
            if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
                let _ = event_tx.send(BridgeEvent::StatusChanged(BridgeStatus::Unavailable(
                    "COM STA başlatılamadı".to_owned(),
                )));
                egui_ctx.request_repaint();
                return;
            }
        }

        let job_handle = create_kill_on_close_job();
        let class_name = w!("GeminiDesktopWebView2HostV1");
        let hinstance = unsafe { GetModuleHandleW(None).unwrap_or_default() };

        let wc = WNDCLASSW {
            lpfnWndProc: Some(bridge_wnd_proc),
            hInstance: hinstance.into(),
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as *mut core::ffi::c_void),
            lpszClassName: class_name,
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&wc);
        }

        // Geniş masaüstü boyutu (1366×940) ve ekran dışı TOOLWINDOW | NOACTIVATE yerleşimi:
        // görev çubuğunda veya Alt+Tab'da görünmeden, odak çalmadan Chromium portal/DOM motorunu
        // uyanık tutar ve Gemini'nin masaüstü düzenini (composer model düğmesi + sol menü) korur.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class_name,
                w!("Google Gemini Oturum Aç — İzole Profil"),
                WS_OVERLAPPEDWINDOW,
                HIDDEN_HOST_X,
                HIDDEN_HOST_Y,
                HIDDEN_HOST_W,
                HIDDEN_HOST_H,
                None,
                None,
                Some(hinstance.into()),
                None,
            )
        };

        let Ok(hwnd) = hwnd else {
            let _ = event_tx.send(BridgeEvent::StatusChanged(BridgeStatus::Unavailable(
                "Gizli WebView2 penceresi oluşturulamadı".to_owned(),
            )));
            egui_ctx.request_repaint();
            unsafe { CoUninitialize() };
            return;
        };

        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        host_hwnd_out.store(hwnd.0 as isize, Ordering::Release);

        let state = Rc::new(RefCell::new(StaContext {
            hwnd,
            self_weak: Weak::new(),
            controller: None,
            webview: None,
            job_handle,
            cmd_rx,
            event_tx: event_tx.clone(),
            cookie_vault,
            egui_ctx: egui_ctx.clone(),
            auth_visible: false,
            pending_commands: Vec::new(),
            post_resume_commands: Vec::new(),
            suspend_sm: WebViewSuspendStateMachine::new(std::time::Instant::now()),
            latest_load_request_id: 0,
            active_load_target: None,
            active_stream_turn_id: None,
            pending_model_refresh_after_nav: false,
            auth_guard: AuthLossGuard::default(),
        }));
        state.borrow_mut().self_weak = Rc::downgrade(&state);

        let state_raw_ptr = Rc::as_ptr(&state) as isize;
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_raw_ptr);
        }

        let user_data_wide: Vec<u16> = user_data_dir
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        let options = CoreWebView2EnvironmentOptions::default();
        unsafe {
            // Yalın, çökme-güvenli Chromium bayrakları (`WEBVIEW_DISABLE_GPU` tek satırda değiştirilebilir)
            options.set_additional_browser_arguments(build_webview_browser_arguments(
                WEBVIEW_DISABLE_GPU,
            ));
        }
        let options_iface: ICoreWebView2EnvironmentOptions = options.into();

        let state_env = Rc::clone(&state);
        let env_handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
            move |env_res, env: Option<ICoreWebView2Environment>| {
                if let Err(err) = env_res {
                    state_env.borrow().emit(BridgeEvent::StatusChanged(
                        BridgeStatus::Unavailable(format!(
                            "WebView2 çalışma zamanı bulunamadı ({})",
                            scrub(&err.to_string())
                        )),
                    ));
                    return Ok(());
                }
                let Some(env) = env else {
                    return Ok(());
                };

                let state_ctrl = Rc::clone(&state_env);
                let ctrl_handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
                    move |ctrl_res, ctrl: Option<ICoreWebView2Controller>| {
                        if let Err(err) = ctrl_res {
                            state_ctrl.borrow().emit(BridgeEvent::StatusChanged(
                                BridgeStatus::Unavailable(format!(
                                    "WebView2 denetleyici hatası ({})",
                                    scrub(&err.to_string())
                                )),
                            ));
                            return Ok(());
                        }
                        let Some(ctrl) = ctrl else {
                            return Ok(());
                        };

                        unsafe {
                            // Ekran dışı TOOLWINDOW üzerinde aktif kal ki Chromium portal/rAF durmasın
                            let _ = ctrl.SetIsVisible(true);
                        }

                        let Ok(webview) = (unsafe { ctrl.CoreWebView2() }) else {
                            return Ok(());
                        };

                        let mut browser_pid = 0u32;
                        unsafe {
                            if webview.BrowserProcessId(&mut browser_pid).is_ok() {
                                if let Some(job) = state_ctrl.borrow().job_handle {
                                    assign_pid_to_job(job, browser_pid);
                                }
                            }
                        }

                        if let Ok(settings) = unsafe { webview.Settings() } {
                            unsafe {
                                let _ = settings.SetIsScriptEnabled(true);
                                let _ = settings.SetIsWebMessageEnabled(true);
                                let _ = settings.SetAreDefaultScriptDialogsEnabled(false);
                                let _ = settings.SetIsStatusBarEnabled(false);
                                let _ = settings.SetAreDevToolsEnabled(cfg!(debug_assertions));
                                let _ =
                                    settings.SetAreDefaultContextMenusEnabled(cfg!(debug_assertions));
                            }
                            if let Ok(settings3) = settings.cast::<ICoreWebView2Settings3>() {
                                unsafe {
                                    let _ = settings3.SetAreBrowserAcceleratorKeysEnabled(
                                        cfg!(debug_assertions),
                                    );
                                }
                            }
                            if let Ok(settings4) = settings.cast::<ICoreWebView2Settings4>() {
                                unsafe {
                                    let _ = settings4.SetIsPasswordAutosaveEnabled(false);
                                    let _ = settings4.SetIsGeneralAutofillEnabled(false);
                                }
                            }
                        }

                        // Düşük Bellek Hedef Düzeyi (`ICoreWebView2_19`): eski WebView2 sürümlerinde
                        // mevcut değilse sessizce atlanır, asla panik yapmaz.
                        if let Ok(wv19) = webview.cast::<ICoreWebView2_19>() {
                            unsafe {
                                if let Err(err) = wv19.SetMemoryUsageTargetLevel(
                                    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
                                ) {
                                    tracing::debug!(
                                        "ICoreWebView2_19 SetMemoryUsageTargetLevel(LOW) atlandı: {}",
                                        scrub(&err.to_string())
                                    );
                                } else {
                                    tracing::info!(
                                        "WebView2 bellek kullanım hedefi LOW olarak ayarlandı (ICoreWebView2_19)"
                                    );
                                }
                            }
                        }

                        // İzin Kilidi: konum, kamera, mikrofon, bildirim, pano okuma vb. tüm hassas
                        // tarayıcı izinlerini varsayılan olarak kesin reddet.
                        let mut perm_token = 0i64;
                        let perm_handler = PermissionRequestedEventHandler::create(Box::new(
                            move |_, args| {
                                if let Some(args) = args {
                                    unsafe {
                                        let _ = args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY);
                                    }
                                }
                                Ok(())
                            },
                        ));
                        unsafe {
                            let _ = webview.add_PermissionRequested(&perm_handler, &mut perm_token);
                        }

                        // Navigasyon Sınırlandırması: yalnızca Gemini ve Google kimlik doğrulama
                        // alan adlarına geçişe izin ver; harici veya tehlikeli adresleri iptal et.
                        let state_nav_start = Rc::clone(&state_ctrl);
                        let mut nav_start_token = 0i64;
                        let nav_start_handler = NavigationStartingEventHandler::create(Box::new(
                            move |_, args| {
                                if let Some(args) = args {
                                    let mut uri_raw = PWSTR::null();
                                    if unsafe { args.Uri(&mut uri_raw) }.is_ok() {
                                        let uri = take_pwstr(uri_raw);
                                        if !is_allowed_webview_navigation_url(&uri) {
                                            tracing::debug!(
                                                "WebView2 izin dışı gezinti engellendi: {}",
                                                scrub_url(&uri)
                                            );
                                            unsafe {
                                                let _ = args.SetCancel(true);
                                            }
                                            return Ok(());
                                        }
                                    }
                                    if let Ok(mut ctx) = state_nav_start.try_borrow_mut() {
                                        ctx.suspend_sm
                                            .set_navigation_in_flight(true, std::time::Instant::now());
                                        ctx.schedule_idle_suspend_timer();
                                    }
                                }
                                Ok(())
                            },
                        ));
                        unsafe {
                            let _ = webview
                                .add_NavigationStarting(&nav_start_handler, &mut nav_start_token);
                        }

                        let script_wide: Vec<u16> = GEMINI_BRIDGE_JS
                            .encode_utf16()
                            .chain(std::iter::once(0))
                            .collect();
                        let script_handler =
                            AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(Box::new(
                                |_, _| Ok(()),
                            ));
                        unsafe {
                            let _ = webview.AddScriptToExecuteOnDocumentCreated(
                                PCWSTR(script_wide.as_ptr()),
                                &script_handler,
                            );
                        }

                        // IPC Köprü Origin Doğrulaması: yalnızca https://gemini.google.com
                        // kökeninden gelen mesajları kabul et; diğer origin/iframe'leri reddet.
                        let state_msg = Rc::clone(&state_ctrl);
                        let mut msg_token = 0i64;
                        let msg_handler = WebMessageReceivedEventHandler::create(Box::new(
                            move |_, args| {
                                let Some(args) = args else {
                                    return Ok(());
                                };
                                let mut source_pwstr = PWSTR::null();
                                if unsafe { args.Source(&mut source_pwstr) }.is_err() {
                                    return Ok(());
                                }
                                let source_uri = take_pwstr(source_pwstr);
                                if !is_allowed_bridge_origin(&source_uri) {
                                    tracing::debug!(
                                        "Geçersiz IPC kökeni reddedildi: {}",
                                        scrub_url(&source_uri)
                                    );
                                    return Ok(());
                                }
                                let mut raw_pwstr = PWSTR::null();
                                if unsafe { args.TryGetWebMessageAsString(&mut raw_pwstr) }.is_err()
                                {
                                    return Ok(());
                                }
                                let json_str = take_pwstr(raw_pwstr);
                                handle_incoming_js_message(&state_msg, &json_str);
                                Ok(())
                            },
                        ));
                        unsafe {
                            let _ = webview.add_WebMessageReceived(&msg_handler, &mut msg_token);
                        }

                        let state_nav = Rc::clone(&state_ctrl);
                        let mut nav_token = 0i64;
                        let nav_handler = NavigationCompletedEventHandler::create(Box::new(
                            move |wv_opt, _| {
                                if let Some(wv) = wv_opt {
                                    inspect_current_url(&state_nav, &wv, true);
                                }
                                Ok(())
                            },
                        ));
                        unsafe {
                            let _ = webview.add_NavigationCompleted(&nav_handler, &mut nav_token);
                        }

                        let state_src = Rc::clone(&state_ctrl);
                        let mut src_token = 0i64;
                        let src_handler = SourceChangedEventHandler::create(Box::new(
                            move |wv_opt, _| {
                                if let Some(wv) = wv_opt {
                                    inspect_current_url(&state_src, &wv, false);
                                }
                                Ok(())
                            },
                        ));
                        unsafe {
                            let _ = webview.add_SourceChanged(&src_handler, &mut src_token);
                        }

                        {
                            let mut ctx = state_ctrl.borrow_mut();
                            ctx.controller = Some(ctrl);
                            ctx.webview = Some(webview.clone());
                            ctx.resize_controller_to_client();
                            ctx.suspend_sm
                                .set_navigation_in_flight(true, std::time::Instant::now());
                            ctx.emit(BridgeEvent::StatusChanged(BridgeStatus::Connecting));
                            ctx.flush_pending_after_ready();
                            ctx.schedule_idle_suspend_timer();
                        }

                        let home_wide: Vec<u16> = GEMINI_HOME_URL
                            .encode_utf16()
                            .chain(std::iter::once(0))
                            .collect();
                        unsafe {
                            let _ = webview.Navigate(PCWSTR(home_wide.as_ptr()));
                        }

                        Ok(())
                    },
                ));

                unsafe {
                    let _ = env.CreateCoreWebView2Controller(hwnd, &ctrl_handler);
                }
                Ok(())
            },
        ));

        let create_res = unsafe {
            CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                PCWSTR(user_data_wide.as_ptr()),
                &options_iface,
                &env_handler,
            )
        };

        if let Err(err) = create_res {
            state
                .borrow()
                .emit(BridgeEvent::StatusChanged(BridgeStatus::Unavailable(
                    format!(
                        "Edge WebView2 çalışma zamanı algılanamadı ({})",
                        scrub(&err.to_string())
                    ),
                )));
        }

        let mut msg = MSG::default();
        unsafe {
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        }

        host_hwnd_out.store(0, Ordering::Release);

        {
            let mut guard = state.borrow_mut();
            guard.kill_suspend_timers();
            guard.cookie_vault.clear();
            if let Some(ctrl) = guard.controller.take() {
                unsafe {
                    let _ = ctrl.Close();
                }
            }
            guard.webview = None;
            if let Some(job) = guard.job_handle.take() {
                unsafe {
                    let _ = CloseHandle(job);
                }
            }
        }

        unsafe {
            CoUninitialize();
        }
    }

    fn extract_remote_id_from_uri(uri: &str) -> Option<String> {
        let idx = uri.find("/app/")?;
        let rest = &uri[idx + 5..];
        let id: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        if id.len() >= 4 {
            Some(id)
        } else {
            None
        }
    }

    fn inspect_current_url(
        state: &Rc<RefCell<StaContext>>,
        wv: &ICoreWebView2,
        is_completed: bool,
    ) {
        let mut uri_raw = PWSTR::null();
        if unsafe { wv.Source(&mut uri_raw) }.is_err() {
            return;
        }
        let uri = take_pwstr(uri_raw);
        let lower = uri.to_ascii_lowercase();
        tracing::debug!("WebView2 gezindi: {}", scrub_url(&uri));

        if is_auth_or_consent_uri(&uri) {
            let mut ctx = state.borrow_mut();
            let now = std::time::Instant::now();
            if is_completed {
                ctx.suspend_sm.set_navigation_in_flight(false, now);
            } else {
                ctx.suspend_sm.note_activity(now);
            }
            ctx.active_load_target = None;
            ctx.suspend_sm.set_active_load(false, now);
            ctx.auth_guard.on_hard_auth_redirect();
            ctx.emit(BridgeEvent::AuthRedirectRequired);
            if is_completed && ctx.pending_model_refresh_after_nav {
                ctx.pending_model_refresh_after_nav = false;
                ctx.suspend_sm.finish_model_op(now);
                ctx.emit(BridgeEvent::ModelsSyncFailed {
                    reason: format!("stage=auth_required url={}", safe_host_and_path(&uri)),
                    active_model: None,
                });
            }
            ctx.schedule_idle_suspend_timer();
        } else if lower.starts_with("https://gemini.google.com") {
            let mut ctx = state.borrow_mut();
            let now = std::time::Instant::now();
            if is_completed {
                ctx.suspend_sm.set_navigation_in_flight(false, now);
            } else {
                ctx.suspend_sm.note_activity(now);
            }
            ctx.auth_guard.on_navigation_or_load_activity(now);
            ctx.resize_controller_to_client();
            ctx.sync_cookies();
            ctx.execute_js("window.__geminiDesktop && window.__geminiDesktop.syncAll();");

            if is_completed && ctx.pending_model_refresh_after_nav {
                if is_gemini_app_route(&uri) {
                    ctx.pending_model_refresh_after_nav = false;
                    ctx.execute_js(
                        "window.__geminiDesktop && window.__geminiDesktop.refreshModels();",
                    );
                } else {
                    // /app yönlendirmesi yine de /app dışına düştüyse sonsuz döngüye girmeden teşhis bildir
                    ctx.pending_model_refresh_after_nav = false;
                    ctx.suspend_sm.finish_model_op(now);
                    ctx.emit(BridgeEvent::ModelsSyncFailed {
                        reason: format!("stage=not_app_route url={}", safe_host_and_path(&uri)),
                        active_model: None,
                    });
                }
            }

            if let Some(remote_id) = extract_remote_id_from_uri(&uri) {
                // Aktif yeni sohbet akışı sırasında URL /app/<id> olduysa hemen yerel sohbetle birleştir
                if let Some(turn_id) = ctx.active_stream_turn_id {
                    ctx.emit(BridgeEvent::ConversationBound {
                        turn_id,
                        remote_id: remote_id.clone(),
                        title: None,
                    });
                }

                // Yalnızca tam sayfa gezintisi/yenilemesi tamamlandığında (`is_completed`) gözlemciyi
                // yeniden bağla; SPA `SourceChanged` sırasında çalışan gözlemciyi sıfırlama!
                if is_completed {
                    if let Some((req_id, ref target_rid)) = ctx.active_load_target {
                        if target_rid == &remote_id {
                            if let Ok(json_id) = serde_json::to_string(&remote_id) {
                                ctx.execute_js(&format!(
                                    "window.__geminiDesktop && window.__geminiDesktop.observeLoadedConversation({req_id}, {json_id});"
                                ));
                            }
                        }
                    }
                }
            } else if is_completed {
                if let Some((req_id, ref target_rid)) = ctx.active_load_target {
                    // İlk açılışta WebView2 /app'e yeni indiyse bekleyen ilk sohbet tıklamasını hemen başlat
                    if let Ok(json_id) = serde_json::to_string(target_rid) {
                        ctx.execute_js(&format!(
                            "window.__geminiDesktop && window.__geminiDesktop.selectConversation({req_id}, {json_id}, false);"
                        ));
                    }
                }
            }
            ctx.schedule_idle_suspend_timer();
        } else if is_completed {
            let mut ctx = state.borrow_mut();
            ctx.suspend_sm
                .set_navigation_in_flight(false, std::time::Instant::now());
            ctx.schedule_idle_suspend_timer();
        }
    }

    fn handle_incoming_js_message(state: &Rc<RefCell<StaContext>>, raw_json: &str) {
        let Ok(parsed) = serde_json::from_str::<IncomingWebMessage>(raw_json) else {
            return;
        };
        let now = std::time::Instant::now();

        match parsed {
            IncomingWebMessage::StreamStarted { turn_id } => {
                let mut ctx = state.borrow_mut();
                ctx.suspend_sm.set_active_stream(true, now);
                ctx.schedule_idle_suspend_timer();
                ctx.emit(BridgeEvent::StreamStarted { turn_id });
            }
            IncomingWebMessage::StreamSnapshot {
                turn_id,
                markdown,
                images,
                remote_id,
                remote_title,
            } => {
                let image_urls = images.into_iter().map(|i| (i.alt, i.url)).collect();
                let mut ctx = state.borrow_mut();
                ctx.suspend_sm.set_active_stream(true, now);
                ctx.emit(BridgeEvent::StreamSnapshot {
                    turn_id,
                    markdown,
                    image_urls,
                    remote_id,
                    remote_title,
                });
            }
            IncomingWebMessage::StreamComplete {
                turn_id,
                markdown,
                images,
                remote_id,
                remote_title,
            } => {
                let image_urls = images.into_iter().map(|i| (i.alt, i.url)).collect();
                let mut ctx = state.borrow_mut();
                if ctx.active_stream_turn_id == Some(turn_id) {
                    ctx.active_stream_turn_id = None;
                }
                let still_streaming = ctx.active_stream_turn_id.is_some();
                ctx.suspend_sm.set_active_stream(still_streaming, now);
                ctx.schedule_idle_suspend_timer();
                ctx.emit(BridgeEvent::StreamCompleted {
                    turn_id,
                    final_markdown: markdown,
                    image_urls,
                    remote_id,
                    remote_title,
                });
            }
            IncomingWebMessage::StreamError { turn_id, reason } => {
                let mut ctx = state.borrow_mut();
                if ctx.active_stream_turn_id == Some(turn_id) {
                    ctx.active_stream_turn_id = None;
                }
                let still_streaming = ctx.active_stream_turn_id.is_some();
                ctx.suspend_sm.set_active_stream(still_streaming, now);
                ctx.schedule_idle_suspend_timer();
                ctx.emit(BridgeEvent::StreamError {
                    turn_id,
                    reason: scrub(&reason),
                });
            }
            IncomingWebMessage::ConversationBound {
                turn_id,
                remote_id,
                title,
            } => {
                let mut ctx = state.borrow_mut();
                ctx.suspend_sm.note_activity(now);
                ctx.schedule_idle_suspend_timer();
                ctx.emit(BridgeEvent::ConversationBound {
                    turn_id,
                    remote_id,
                    title,
                });
            }
            IncomingWebMessage::Conversations { items, has_more } => {
                let mapped = items
                    .into_iter()
                    .map(|c| RemoteConversationItem {
                        remote_id: c.id,
                        title: c.title,
                        pinned: c.pinned,
                    })
                    .collect();
                let mut ctx = state.borrow_mut();
                ctx.suspend_sm.finish_sidebar_op(now);
                ctx.schedule_idle_suspend_timer();
                ctx.emit(BridgeEvent::ConversationsSynced {
                    items: mapped,
                    has_more,
                });
            }
            IncomingWebMessage::ConversationsPage {
                request_id,
                items,
                added_count,
                has_more,
                diagnostic,
            } => {
                if added_count == 0 {
                    if let Some(diag) = diagnostic {
                        let safe_diag = scrub(&diag);
                        tracing::warn!("Sol menü sayfalama 0 yeni sohbet döndü: {safe_diag}");
                        #[cfg(debug_assertions)]
                        eprintln!("[gemini-desktop] Sidebar sayfalama teşhis: {safe_diag}");
                    }
                }
                let mapped = items
                    .into_iter()
                    .map(|c| RemoteConversationItem {
                        remote_id: c.id,
                        title: c.title,
                        pinned: c.pinned,
                    })
                    .collect();
                let mut ctx = state.borrow_mut();
                ctx.suspend_sm.finish_sidebar_op(now);
                ctx.schedule_idle_suspend_timer();
                ctx.emit(BridgeEvent::ConversationsPageLoaded {
                    request_id,
                    items: mapped,
                    added_count,
                    has_more,
                });
            }
            IncomingWebMessage::ConversationLoaded {
                request_id,
                remote_id,
                title,
                turns,
            } => {
                // KURAL: 0 mesajlı erken ConversationLoaded olayını köprü seviyesinde de reddet
                if turns.is_empty() {
                    return;
                }
                let mut ctx = state.borrow_mut();
                if request_id != 0 && request_id != ctx.latest_load_request_id {
                    return;
                }
                if ctx
                    .active_load_target
                    .as_ref()
                    .map(|(rid, _)| *rid == request_id)
                    .unwrap_or(false)
                {
                    ctx.active_load_target = None;
                }
                let still_loading = ctx.active_load_target.is_some();
                ctx.suspend_sm.set_active_load(still_loading, now);
                ctx.schedule_idle_suspend_timer();
                ctx.auth_guard.on_authenticated();
                let mapped_turns = turns
                    .into_iter()
                    .map(|t| RemoteConversationTurn {
                        is_user: t.is_user,
                        markdown: t.markdown,
                        image_urls: t.images.into_iter().map(|i| (i.alt, i.url)).collect(),
                    })
                    .collect();
                ctx.emit(BridgeEvent::ConversationLoaded {
                    request_id,
                    remote_id,
                    title,
                    turns: mapped_turns,
                });
            }
            IncomingWebMessage::ConversationLoadFailed {
                request_id,
                remote_id,
                reason,
            } => {
                let mut ctx = state.borrow_mut();
                if request_id != 0 && request_id != ctx.latest_load_request_id {
                    return;
                }
                if ctx
                    .active_load_target
                    .as_ref()
                    .map(|(rid, _)| *rid == request_id)
                    .unwrap_or(false)
                {
                    ctx.active_load_target = None;
                }
                let still_loading = ctx.active_load_target.is_some();
                ctx.suspend_sm.set_active_load(still_loading, now);
                ctx.schedule_idle_suspend_timer();
                ctx.emit(BridgeEvent::ConversationLoadFailed {
                    request_id,
                    remote_id,
                    reason: scrub(&reason),
                });
            }
            IncomingWebMessage::ConversationDeleteResult {
                remote_id,
                succeeded,
                reason,
            } => {
                let safe_reason = reason.map(|r| scrub(&r));
                if !succeeded {
                    tracing::warn!(
                        "WebView2 sohbet silme başarısız oldu: {}",
                        safe_reason.as_deref().unwrap_or("unknown")
                    );
                }
                let mut ctx = state.borrow_mut();
                ctx.suspend_sm.finish_sidebar_op(now);
                ctx.schedule_idle_suspend_timer();
                ctx.emit(BridgeEvent::ConversationDeleteResult {
                    remote_id,
                    succeeded,
                    reason: safe_reason,
                });
            }
            IncomingWebMessage::Profile {
                name,
                avatar_url,
                plan,
            } => {
                let profile = UserProfile {
                    display_name: name,
                    avatar_url,
                    plan: SubscriptionTier::from_detected_text(&plan),
                };
                let mut ctx = state.borrow_mut();
                ctx.suspend_sm.note_activity(now);
                ctx.schedule_idle_suspend_timer();
                ctx.emit(BridgeEvent::ProfileSynced(profile));
            }
            IncomingWebMessage::Models {
                active_model,
                items,
                thinking_level,
                thinking_available,
            } => {
                let raw_count = items.len();
                let raw_models: Vec<LiveModelOption> = items
                    .into_iter()
                    .map(|m| LiveModelOption {
                        id: m.id,
                        short_name: m.short_name,
                        title: m.title,
                        subtitle: m.subtitle,
                        selected: m.selected,
                        locked: m.locked,
                    })
                    .collect();
                let models = sanitize_live_models(raw_models);
                // Kirli bir bağlam menüsü geldiyse (Paylaş/Sabitle/Sil vb.) listeyi ezme;
                // ancak sessizce yutup zaman aşımına düşmek yerine aşama teşhisi bildir.
                if models.is_empty() {
                    let diag = format!(
                        "stage=rust_sanitize raw={raw_count} active={}",
                        scrub(&active_model)
                    );
                    tracing::warn!("Model listesi Rust filtresi tarafından reddedildi: {diag}");
                    let mut ctx = state.borrow_mut();
                    ctx.suspend_sm.finish_model_op(now);
                    ctx.schedule_idle_suspend_timer();
                    ctx.emit(BridgeEvent::ModelsSyncFailed {
                        reason: diag,
                        active_model: is_valid_model_label(&active_model).then_some(active_model),
                    });
                    return;
                }
                let clean_active = if is_valid_model_label(&active_model) {
                    active_model
                } else {
                    models
                        .iter()
                        .find(|m| m.selected)
                        .or_else(|| models.first())
                        .map(|m| m.short_name.clone())
                        .unwrap_or_default()
                };
                let parsed_thinking = thinking_level
                    .as_deref()
                    .and_then(ThinkingLevel::from_detected_text);
                let mut ctx = state.borrow_mut();
                ctx.suspend_sm.finish_model_op(now);
                ctx.schedule_idle_suspend_timer();
                ctx.emit(BridgeEvent::ModelsSynced {
                    active_model: clean_active,
                    models,
                    thinking_level: parsed_thinking,
                    thinking_available,
                });
            }
            IncomingWebMessage::ModelsSyncFailed {
                reason,
                diagnostic,
                active_model,
            } => {
                if let Some(diag) = diagnostic {
                    let safe_diag = scrub(&diag);
                    tracing::warn!("Model seçici DOM teşhis özeti: {safe_diag}");
                    #[cfg(debug_assertions)]
                    eprintln!("[gemini-desktop] Model seçici DOM teşhis: {safe_diag}");
                }
                let mut ctx = state.borrow_mut();
                ctx.suspend_sm.finish_model_op(now);
                ctx.schedule_idle_suspend_timer();
                ctx.emit(BridgeEvent::ModelsSyncFailed {
                    reason: scrub(&reason),
                    active_model: active_model.filter(|s| is_valid_model_label(s)),
                });
            }
            IncomingWebMessage::ModelSelectionResult {
                request_id,
                requested_model,
                actual_model,
                succeeded,
                items,
                thinking_level,
                thinking_available,
                reason,
            } => {
                let raw_models: Vec<LiveModelOption> = items
                    .into_iter()
                    .map(|m| LiveModelOption {
                        id: m.id,
                        short_name: m.short_name,
                        title: m.title,
                        subtitle: m.subtitle,
                        selected: m.selected,
                        locked: m.locked,
                    })
                    .collect();
                let models = sanitize_live_models(raw_models);
                let clean_actual = if is_valid_model_label(&actual_model) {
                    actual_model
                } else {
                    models
                        .iter()
                        .find(|m| m.selected)
                        .map(|m| m.short_name.clone())
                        .unwrap_or_default()
                };
                let verified_ok = succeeded
                    && super::does_verified_model_match(&requested_model, &clean_actual, &models);
                let parsed_thinking = thinking_level
                    .as_deref()
                    .and_then(ThinkingLevel::from_detected_text);
                let mut ctx = state.borrow_mut();
                ctx.suspend_sm.finish_model_op(now);
                ctx.schedule_idle_suspend_timer();
                ctx.emit(BridgeEvent::ModelSelectionVerified {
                    request_id,
                    requested_model,
                    actual_model: clean_actual,
                    succeeded: verified_ok,
                    models,
                    thinking_level: parsed_thinking,
                    thinking_available,
                    reason: reason.map(|r| scrub(&r)),
                });
            }
            IncomingWebMessage::ThinkingLevelResult {
                request_id,
                requested_level,
                actual_level,
                succeeded,
                reason,
            } => {
                let req_lvl = ThinkingLevel::from_detected_text(&requested_level)
                    .unwrap_or(ThinkingLevel::Medium);
                let act_lvl = actual_level
                    .as_deref()
                    .and_then(ThinkingLevel::from_detected_text);
                let verified_ok = succeeded && act_lvl == Some(req_lvl);
                let mut ctx = state.borrow_mut();
                ctx.suspend_sm.finish_model_op(now);
                ctx.schedule_idle_suspend_timer();
                ctx.emit(BridgeEvent::ThinkingLevelVerified {
                    request_id,
                    requested_level: req_lvl,
                    actual_level: act_lvl,
                    succeeded: verified_ok,
                    reason: reason.map(|r| scrub(&r)),
                });
            }
            IncomingWebMessage::MediaOk {
                request_id,
                mime,
                data,
            } => {
                let mut ctx = state.borrow_mut();
                ctx.suspend_sm.finish_media_fetch(now);
                ctx.schedule_idle_suspend_timer();
                match base64::engine::general_purpose::STANDARD.decode(data.as_bytes()) {
                    Ok(bytes) if !bytes.is_empty() => {
                        ctx.emit(BridgeEvent::MediaFetchSuccess {
                            request_id,
                            bytes,
                            mime_type: mime,
                        });
                    }
                    _ => {
                        ctx.emit(BridgeEvent::MediaFetchFailed {
                            request_id,
                            reason: "WebView2 boş veya geçersiz medya verisi döndürdü".to_owned(),
                        });
                    }
                }
            }
            IncomingWebMessage::MediaErr { request_id, reason } => {
                let mut ctx = state.borrow_mut();
                ctx.suspend_sm.finish_media_fetch(now);
                ctx.schedule_idle_suspend_timer();
                ctx.emit(BridgeEvent::MediaFetchFailed {
                    request_id,
                    reason: scrub(&reason),
                });
            }
            IncomingWebMessage::AuthState {
                authenticated,
                hard_redirect,
                confirmed_unauth,
            } => {
                let mut ctx = state.borrow_mut();
                ctx.suspend_sm.note_activity(now);
                if authenticated {
                    ctx.auth_guard.on_authenticated();
                    ctx.emit(BridgeEvent::StatusChanged(BridgeStatus::Authenticated));
                    if ctx.auth_visible {
                        ctx.set_window_visible(false);
                    }
                    ctx.sync_cookies();
                } else {
                    let cur_uri = ctx.current_source_uri();
                    let is_accounts_redirect = is_auth_or_consent_uri(&cur_uri);
                    let is_loading = ctx.active_load_target.is_some();
                    if ctx.auth_guard.should_emit_auth_required(
                        now,
                        is_accounts_redirect,
                        is_loading,
                        confirmed_unauth,
                    ) {
                        if is_accounts_redirect || hard_redirect {
                            ctx.emit(BridgeEvent::AuthRedirectRequired);
                        } else {
                            ctx.emit(BridgeEvent::StatusChanged(BridgeStatus::AuthRequired));
                        }
                    }
                }
                ctx.schedule_idle_suspend_timer();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bridge_origin_allows_only_exact_gemini_https_origin() {
        assert!(is_allowed_bridge_origin("https://gemini.google.com/app"));
        assert!(is_allowed_bridge_origin(
            "https://gemini.google.com/app/abcdef123456"
        ));
        assert!(is_allowed_bridge_origin("https://gemini.google.com/u/1/app"));

        assert!(!is_allowed_bridge_origin("http://gemini.google.com/app"));
        assert!(!is_allowed_bridge_origin(
            "https://gemini.google.com:8443/app"
        ));
        assert!(!is_allowed_bridge_origin(
            "https://gemini.google.com.evil.com/app"
        ));
        assert!(!is_allowed_bridge_origin("https://accounts.google.com/"));
        assert!(!is_allowed_bridge_origin("https://evil.example.com/iframe"));
        assert!(!is_allowed_bridge_origin("about:blank"));
        assert!(!is_allowed_bridge_origin("file:///C:/Windows/win.ini"));
    }

    #[test]
    fn navigation_allowlist_restricts_webview_to_gemini_and_google_auth() {
        assert!(is_allowed_webview_navigation_url("about:blank"));
        assert!(is_allowed_webview_navigation_url(
            "https://gemini.google.com/app"
        ));
        assert!(is_allowed_webview_navigation_url(
            "https://accounts.google.com/v3/signin/identifier"
        ));
        assert!(is_allowed_webview_navigation_url(
            "https://accounts.google.com.tr/accounts/SetSID"
        ));
        assert!(is_allowed_webview_navigation_url(
            "https://accounts.youtube.com/accounts/CheckConnection"
        ));
        assert!(is_allowed_webview_navigation_url(
            "https://myaccount.google.com/"
        ));

        assert!(!is_allowed_webview_navigation_url(
            "http://gemini.google.com/app"
        ));
        assert!(!is_allowed_webview_navigation_url(
            "https://accounts.google.evil.com/phish"
        ));
        assert!(!is_allowed_webview_navigation_url(
            "https://example.com/tracker"
        ));
        assert!(!is_allowed_webview_navigation_url("file:///C:/Users/test"));
        assert!(!is_allowed_webview_navigation_url("javascript:alert(1)"));
        assert!(!is_allowed_webview_navigation_url(
            "data:text/html,<script>alert(1)</script>"
        ));
    }

    #[test]
    fn verified_model_match_rejects_mismatched_readback_and_accepts_confirmed() {
        let models = vec![
            LiveModelOption {
                id: "helium".into(),
                short_name: "Helium".into(),
                title: "Günlük işlerde yardım".into(),
                subtitle: "Helium".into(),
                selected: false,
                locked: false,
            },
            LiveModelOption {
                id: "neon".into(),
                short_name: "Neon".into(),
                title: "Daha ayrıntılı analiz".into(),
                subtitle: "Neon".into(),
                selected: true,
                locked: false,
            },
        ];

        assert!(does_verified_model_match("Neon", "Neon", &models));
        assert!(does_verified_model_match("Daha ayrıntılı analiz", "Neon", &models));
        assert!(
            !does_verified_model_match("Helium", "Neon", &models),
            "DOM hâlâ Neon bildiriyorsa Helium seçimi doğrulanmış sayılmamalı"
        );
        assert!(
            !does_verified_model_match("Carbon", "", &models),
            "Boş readback asla başarılı sayılmamalı"
        );
        assert_eq!(
            ThinkingLevel::from_detected_text("Yüksek"),
            Some(ThinkingLevel::High)
        );
        assert_eq!(
            ThinkingLevel::from_detected_text("Средний"),
            Some(ThinkingLevel::Medium)
        );
        assert_eq!(
            ThinkingLevel::from_detected_text("Low"),
            Some(ThinkingLevel::Low)
        );
    }

    #[test]
    fn bridge_script_includes_base_ui_model_selectors_shadow_dom_and_diagnostics() {
        assert!(GEMINI_BRIDGE_JS.contains("bard-mode-menu-button"));
        assert!(GEMINI_BRIDGE_JS.contains("Control+Shift+M"));
        assert!(GEMINI_BRIDGE_JS.contains("aria-controls"));
        assert!(GEMINI_BRIDGE_JS.contains("queryAllDeep"));
        assert!(GEMINI_BRIDGE_JS.contains("contentDocument"));
        assert!(GEMINI_BRIDGE_JS.contains("isInsideSidebarNav"));
        assert!(GEMINI_BRIDGE_JS.contains("collectPageDiagTokens"));
        assert!(GEMINI_BRIDGE_JS.contains("url="));
        assert!(GEMINI_BRIDGE_JS.contains("btns="));
        assert!(GEMINI_BRIDGE_JS.contains("inputs="));
        assert!(GEMINI_BRIDGE_JS.contains("iframes="));
        assert!(GEMINI_BRIDGE_JS.contains("collectComposerDiagnosticSummary"));
        assert!(GEMINI_BRIDGE_JS.contains("findSidebarScrollContainers"));
        assert!(GEMINI_BRIDGE_JS.contains("INITIAL_HISTORY_TARGET = 50"));
        assert!(GEMINI_BRIDGE_JS.contains("driveSidebarToTrueBottom"));
        assert!(GEMINI_BRIDGE_JS.contains("verifyElementActuallyScrolls"));
        assert!(GEMINI_BRIDGE_JS.contains("ensureSidebarOpenForScroll"));
        assert!(GEMINI_BRIDGE_JS.contains("buildSidebarPaginationDiagnostic"));
        assert!(GEMINI_BRIDGE_JS.contains("dispatchRealScrollEvents"));
        assert!(GEMINI_BRIDGE_JS.contains("new Event('scroll', { bubbles: true })"));
        assert!(GEMINI_BRIDGE_JS.contains("performance.getEntriesByType"));
        assert!(GEMINI_BRIDGE_JS.contains("visibilityState="));
        assert!(GEMINI_BRIDGE_JS.contains("network_fired="));
        assert!(GEMINI_BRIDGE_JS.contains("raw_a_app="));
        assert!(GEMINI_BRIDGE_JS.contains("isInsideChatTurnOrComposer"));
        assert!(GEMINI_BRIDGE_JS.contains("isElementInLeftSidebarBand"));
        assert!(GEMINI_BRIDGE_JS.contains("ensureAllChatsSectionExpanded"));
        assert!(GEMINI_BRIDGE_JS.contains("wrapsMainChatContent"));
        assert!(
            !GEMINI_BRIDGE_JS.contains("function isInsideMainChatArea("),
            "bard-sidenav-content/chat-window/main lr26 sol menüsünü sarabildiği için isInsideMainChatArea kaldırılmış olmalı"
        );
        assert!(GEMINI_BRIDGE_JS.contains("nudgeSidebarBottom"));
        assert!(GEMINI_BRIDGE_JS.contains("hasSidebarLoadingSpinner"));
        assert!(GEMINI_BRIDGE_JS.contains("discoveredConversations"));
        assert!(GEMINI_BRIDGE_JS.contains("deletedConversationIds"));
        assert!(GEMINI_BRIDGE_JS.contains("async function deleteConversation("));
        assert!(GEMINI_BRIDGE_JS.contains("findConfirmDeleteButtonInDialogs"));
        assert!(GEMINI_BRIDGE_JS.contains("conversation_delete_result"));
        assert!(GEMINI_BRIDGE_JS.contains("sortSidebarElementsTopToBottom"));
        assert!(GEMINI_BRIDGE_JS.contains("promoteDiscoveredConversationToTop"));
        assert!(GEMINI_BRIDGE_JS.contains("findSingleConversationRow"));
        assert!(GEMINI_BRIDGE_JS.contains("parseConversationIdFromHref"));
        assert!(GEMINI_BRIDGE_JS.contains("openModelMenuSafely"));
        assert!(GEMINI_BRIDGE_JS.contains("clickSingleElement"));
        assert!(
            !GEMINI_BRIDGE_JS.contains("closestAcrossShadow(el, 'side-navigation-v2, bard-sidenav"),
            "bard-sidenav/side-navigation-v2 tüm sohbeti sarabildiği için ana öğeleri asla dışlamamalı"
        );
        assert!(
            !GEMINI_BRIDGE_JS.contains("requestAnimationFrame"),
            "Gizli/ekran dışı WebView2'de donmaması için JS köprüsü requestAnimationFrame kullanmamalı"
        );
        assert!(
            !GEMINI_BRIDGE_JS.contains("dispatchPointerClick"),
            "Base UI çifte tıklama (aç-kapa) tuzağına yol açan dispatchPointerClick kaldırılmış olmalı"
        );
    }

    #[test]
    fn gemini_app_route_and_safe_host_path_strip_sensitive_parts() {
        assert!(is_gemini_app_route("https://gemini.google.com/app"));
        assert!(is_gemini_app_route(
            "https://gemini.google.com/app/abcdef123456?hl=tr#top"
        ));
        assert!(is_gemini_app_route("https://gemini.google.com/u/0/app"));
        assert!(is_gemini_app_route(
            "https://gemini.google.com/u/2/app/xyz987654"
        ));

        assert!(!is_gemini_app_route("https://gemini.google.com/"));
        assert!(!is_gemini_app_route("https://gemini.google.com/faq"));
        assert!(!is_gemini_app_route("about:blank"));
        assert!(!is_gemini_app_route("https://accounts.google.com/ServiceLogin"));

        assert!(is_auth_or_consent_uri(
            "https://accounts.google.com/v3/signin/identifier"
        ));
        assert!(is_auth_or_consent_uri(
            "https://consent.google.com.tr/m?continue=https://gemini.google.com/app"
        ));
        assert!(is_allowed_webview_navigation_url(
            "https://consent.google.com.tr/save"
        ));
        assert!(is_allowed_webview_navigation_url(
            "https://www.google.com.tr/accounts/SetOSID"
        ));

        assert_eq!(
            safe_host_and_path("https://gemini.google.com/app?token=SECRET123#frag"),
            "gemini.google.com/app"
        );
        assert_eq!(safe_host_and_path("about:blank"), "about:blank");
        assert_eq!(safe_host_and_path(""), "none");
    }

    #[test]
    fn auth_loss_guard_suppresses_transient_chat_switch_blips_and_allows_real_redirects() {
        let mut guard = AuthLossGuard::default();
        let t0 = std::time::Instant::now();

        // 1. Oturum açıldıktan sonra sohbet değiştirilirken anlık DOM boşluğu asla AuthRequired üretmemeli
        guard.on_authenticated();
        guard.on_navigation_or_load_activity(t0);
        assert!(
            !guard.should_emit_auth_required(t0 + std::time::Duration::from_millis(300), false, true, false),
            "Aktif sohbet yüklenirken anlık oturumsuzluk bastırılmalı"
        );
        assert!(
            !guard.should_emit_auth_required(t0 + std::time::Duration::from_millis(900), false, false, true),
            "Sohbet geçişinden 2.8 sn geçmeden yumuşak oturumsuzluk uyarısı verilmemeli"
        );

        // 2. Gerçek accounts.google.com yönlendirmesi anında onaylanmalı
        assert!(
            guard.should_emit_auth_required(t0 + std::time::Duration::from_millis(950), true, true, false),
            "Gerçek accounts.google.com yönlendirmesi beklemeden AuthRequired vermeli"
        );

        // 3. Yeniden oturum açılıp 2.8 sn boyunca kesintisiz oturumsuz kalınırsa (yüklenme yokken) onaylanmalı
        guard.on_authenticated();
        guard.on_navigation_or_load_activity(t0);
        assert!(!guard.should_emit_auth_required(t0 + std::time::Duration::from_secs(3), false, false, false));
        assert!(!guard.should_emit_auth_required(t0 + std::time::Duration::from_secs(5), false, false, false));
        assert!(
            guard.should_emit_auth_required(
                t0 + std::time::Duration::from_secs(6),
                false,
                false,
                false
            ),
            "Yüklenme yokken >= 2.8 sn kesintisiz oturumsuz kalınması doğrulanmalı"
        );

        // 4. Geçici boşluk sonrası oturum geri gelirse sayaç sıfırlanmalı
        guard.on_authenticated();
        let t_check = t0 + std::time::Duration::from_secs(10);
        assert!(!guard.should_emit_auth_required(t_check, false, false, false));
        guard.on_authenticated();
        assert!(!guard.should_emit_auth_required(
            t_check + std::time::Duration::from_secs(3),
            false,
            false,
            false
        ));

        // 5. İlk temiz açılışta köprü 2.8 sn doğrulamasıyla AuthRequired bildirebilmeli
        let mut clean_guard = AuthLossGuard::default();
        assert!(clean_guard.should_emit_auth_required(t0, false, false, true));

        // 6. JS köprüsünün 2.8 sn sürekli oturumsuz doğrulama mekanizması mevcut ve geçici diag dosyası kapalı
        assert!(GEMINI_BRIDGE_JS.contains("AUTH_LOSS_CONFIRM_MS = 2800"));
        assert!(GEMINI_BRIDGE_JS.contains("reportAuthState"));
        assert!(GEMINI_BRIDGE_JS.contains("clearUnauthConfirmTimer"));
    }

    #[test]
    fn webview_browser_arguments_are_lean_safe_and_honor_gpu_toggle() {
        let with_disable_gpu = build_webview_browser_arguments(true);
        for required in [
            "--disable-extensions",
            "--disable-background-networking",
            "--disable-component-update",
            "--disable-sync",
            "--mute-audio",
            "--disable-default-apps",
            "--disable-features=msWebOOUI,msPdfOOUI,Translate,OptimizationHints,MediaRouter",
            "--renderer-process-limit=1",
            "--disable-gpu",
        ] {
            assert!(
                with_disable_gpu.contains(required),
                "Eksik WebView2 bayrağı: {required}"
            );
        }
        assert_eq!(
            with_disable_gpu.matches("--disable-features=").count(),
            1,
            "Chromium yalnızca son --disable-features bayrağını okuduğu için tek birleşik bayrak olmalı"
        );
        assert!(
            !with_disable_gpu.contains("--single-process"),
            "--single-process kesinlikle yasak"
        );
        assert!(
            !with_disable_gpu.contains("max-old-space-size"),
            "Agresif V8 heap sınırı kesinlikle yasak"
        );

        let without_disable_gpu = build_webview_browser_arguments(false);
        assert!(!without_disable_gpu.contains("--disable-gpu"));
    }

    #[test]
    fn idle_suspend_state_machine_blocks_active_work_and_is_race_free() {
        let t0 = std::time::Instant::now();
        let mut sm = WebViewSuspendStateMachine::new(t0);

        // 44. saniyede henüz askıya alınmamalı, 45. saniyede hazır olmalı
        assert!(!sm.can_begin_suspend(t0 + std::time::Duration::from_secs(44)));
        assert!(sm.can_begin_suspend(t0 + std::time::Duration::from_secs(45)));

        // Giriş penceresi açıkken, yanıt akarken, sohbet yüklenirken, sayfalama/model/medya
        // veya gezinti aktifken kesinlikle askıya alınmamalı
        let t_idle = t0 + std::time::Duration::from_secs(60);
        sm.set_auth_visible(true, t0);
        assert!(!sm.can_begin_suspend(t_idle));
        sm.set_auth_visible(false, t0);

        sm.set_active_stream(true, t0);
        assert!(!sm.can_begin_suspend(t_idle));
        sm.set_active_stream(false, t0);

        sm.set_active_load(true, t0);
        assert!(!sm.can_begin_suspend(t_idle));
        sm.set_active_load(false, t0);

        sm.set_navigation_in_flight(true, t0);
        assert!(!sm.can_begin_suspend(t_idle));
        sm.set_navigation_in_flight(false, t0);

        sm.begin_sidebar_op(t0 + std::time::Duration::from_secs(55));
        assert!(!sm.can_begin_suspend(t_idle));
        sm.finish_sidebar_op(t0);

        sm.begin_model_op(t0 + std::time::Duration::from_secs(55));
        assert!(!sm.can_begin_suspend(t_idle));
        sm.finish_model_op(t0);

        sm.begin_media_fetch(t0 + std::time::Duration::from_secs(55));
        assert!(!sm.can_begin_suspend(t_idle));
        sm.finish_media_fetch(t0);

        // Tüm işler bittikten 45 sn sonra TrySuspend başlayabilir
        let t_ready = t0 + std::time::Duration::from_secs(46);
        assert!(sm.can_begin_suspend(t_ready));
        let gen1 = sm.begin_suspend(t_ready);
        assert_eq!(
            sm.on_suspend_completed(gen1, true, t_ready + std::time::Duration::from_millis(20)),
            SuspendCompletionAction::StaySuspended
        );
        assert_eq!(sm.lifecycle(), SuspendLifecycle::Suspended);
        assert!(sm.remaining_cooldown_ms(t_ready + std::time::Duration::from_secs(10)).is_none());

        // Askıdayken yeni komut gelince Resume gerektirir ve Active'e döner
        let t_wake = t_ready + std::time::Duration::from_secs(5);
        assert_eq!(sm.request_wake(t_wake), WakeDecision::NeedResumeNow);
        assert_eq!(sm.lifecycle(), SuspendLifecycle::Active);

        // Yarış durumu (race condition) testi: TrySuspend havadayken yeni komut gelirse
        // kuyruğa alınmalı ve TrySuspend başarıyla dönerse hemen ResumeAndDrainQueued üretmeli
        let t_s2 = t_wake + std::time::Duration::from_secs(50);
        let gen2 = sm.begin_suspend(t_s2);
        assert_eq!(
            sm.request_wake(t_s2 + std::time::Duration::from_millis(5)),
            WakeDecision::WaitForSuspendCompletion
        );
        assert_eq!(
            sm.on_suspend_completed(gen2, true, t_s2 + std::time::Duration::from_millis(25)),
            SuspendCompletionAction::ResumeAndDrainQueued
        );
        assert_eq!(sm.lifecycle(), SuspendLifecycle::Active);
    }
}
