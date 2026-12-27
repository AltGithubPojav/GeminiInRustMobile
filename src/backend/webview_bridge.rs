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
    SelectModel {
        model_name: String,
    },
    SelectThinkingLevel {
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
    ConversationsSynced(Vec<RemoteConversationItem>),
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
    ProfileSynced(UserProfile),
    ModelsSynced {
        active_model: String,
        models: Vec<LiveModelOption>,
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
    Profile {
        name: String,
        avatar_url: Option<String>,
        plan: String,
    },
    Models {
        active_model: String,
        items: Vec<JsModelItem>,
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
    root.querySelectorAll('img').forEach((img) => {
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
      const m = (location.pathname || '').match(/\/app\/([a-zA-Z0-9_-]{4,})/);
      return m ? m[1] : null;
    } catch (_) {
      return null;
    }
  }

  function findSidebarTitleForRemoteId(remoteId) {
    if (!remoteId) return null;
    try {
      const listRoot = findConversationListContainer();
      const candidates = listRoot.querySelectorAll('a[href*="/app/"], [data-test-id="conversation"]');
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

  function findComposerInput() {
    return (
      document.querySelector('rich-textarea .ql-editor[contenteditable="true"]') ||
      document.querySelector('.ql-editor[contenteditable="true"]') ||
      document.querySelector('div[contenteditable="true"][role="textbox"]') ||
      document.querySelector('textarea')
    );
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
  function syncUserProfile() {
    try {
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
  // 3. Gerçek Sohbet Geçmişi (Hesap/Sistem Öğelerinden İzole Kesin Tarama)
  // -------------------------------------------------------------------------
  let lastConvHash = '';
  let triedExpandingNav = false;

  const RESERVED_APP_ROUTES = new Set([
    'settings', 'activity', 'myactivity', 'accounts', 'account', 'profile',
    'download', 'extensions', 'servicelogin', 'privacy', 'updates', 'gems', 'helpcenter'
  ]);

  function findConversationListContainer() {
    return (
      document.querySelector('conversations-list') ||
      document.querySelector('[data-test-id="all-conversations"]') ||
      document.querySelector('.conversations-container') ||
      document.querySelector('.conversation-items-container') ||
      document.querySelector('side-navigation-v2') ||
      document.querySelector('bard-sidenav') ||
      document
    );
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
    return /^(yeni sohbet|new chat|yeni not defteri|not defterleri|daha fazla|show more|tümü|all|etkinlik|activity|ayarlar|settings|yardım|help|gizlilik|privacy|geri bildirim gönder|send feedback|kullanım sınırları|oturum aç|sign in|giriş yap)$/i.test(low);
  }

  function isDisallowedConversationElement(el) {
    if (!el || el.nodeType !== Node.ELEMENT_NODE) return true;

    const href = (el.getAttribute('href') || '').trim();
    if (href) {
      const hlow = href.toLowerCase();
      if (
        hlow.includes('accounts.google.com') ||
        hlow.includes('myactivity.google.com') ||
        hlow.includes('policies.google.com') ||
        hlow.includes('support.google.com') ||
        hlow.includes('one.google.com') ||
        hlow.startsWith('mailto:')
      ) {
        return true;
      }
      // href varsa mutlaka geçerli /app/<en_az_8_karakter> biçiminde olmalı
      const pathOnly = href.replace(/^https?:\/\/[^/]+/i, '').split(/[?#]/)[0];
      if (!/^\/app\/[a-zA-Z0-9_-]{8,128}$/.test(pathOnly)) {
        return true;
      }
    }

    // Profil, hesap, footer, ayar veya etkinlik kapsayıcılarını kesin dışla
    if (
      el.closest(
        'footer, header, [data-test-id*="account" i], [data-test-id*="profile" i], [data-test-id*="settings" i], [data-test-id*="activity" i], [aria-label*="Google Hesabı" i], [aria-label*="Google Account" i]'
      )
    ) {
      return true;
    }

    // İçinde Google profil avatarı barındıran hiçbir düğüm sohbet değildir
    const avatarImg = el.querySelector('img[src*="googleusercontent.com/a/"], img[src*="googleusercontent.com/a-/"], img[src*="googleusercontent.com/ogw/"]');
    if (avatarImg) return true;

    const aria = el.getAttribute('aria-label') || '';
    if (aria && isDisallowedConversationTitle(aria)) return true;

    return false;
  }

  function ensureSideNavHydrated() {
    const existing = document.querySelectorAll('a[href*="/app/"], [data-test-id="conversation"]');
    if (existing.length > 0 || triedExpandingNav) return;
    const toggle = document.querySelector(
      'button[data-test-id="side-nav-menu-button"], button[aria-label*="Ana menü"], button[aria-label*="Main menu"], button[aria-label*="side_nav"]'
    );
    if (toggle) {
      triedExpandingNav = true;
      toggle.click();
      setTimeout(syncConversations, 700);
    }
  }

  function isElementPinned(el) {
    if (!el) return false;
    const row = el.closest('[data-test-id="conversation"], li, div[role="listitem"], .conversation-items-container > *') || el.parentElement;
    if (!row) return false;
    const pinIcon = row.querySelector(
      'mat-icon[fonticon*="keep"], mat-icon[fonticon*="pin"], [data-mat-icon-name*="pin"], [data-mat-icon-name*="keep"], [aria-label*="Sabitlen"], [aria-label*="Pinned"], [aria-label*="Pin"]'
    );
    if (pinIcon) return true;
    const html = row.innerHTML || '';
    if (/push_pin|keep_pin|pin_icon|sabitlendi/i.test(html)) return true;
    return false;
  }

  function extractConversationIdFromElement(el) {
    if (!el || isDisallowedConversationElement(el)) return null;

    const href = (el.getAttribute('href') || '').trim();
    if (href) {
      const pathOnly = href.replace(/^https?:\/\/[^/]+/i, '').split(/[?#]/)[0];
      const m = pathOnly.match(/^\/app\/([a-zA-Z0-9_-]{8,128})$/);
      if (m && !RESERVED_APP_ROUTES.has(m[1].toLowerCase())) {
        return m[1];
      }
      return null;
    }

    // Yalnızca gerçek [data-test-id="conversation"] öğesinin kendi özniteliklerinden ID oku
    if (el.getAttribute('data-test-id') === 'conversation') {
      const dataId = (el.getAttribute('data-conversation-id') || el.getAttribute('data-id') || '').trim();
      if (/^[a-zA-Z0-9_-]{8,128}$/.test(dataId) && !RESERVED_APP_ROUTES.has(dataId.toLowerCase())) {
        return dataId;
      }
      const jslog = el.getAttribute('jslog') || '';
      const jm = jslog.match(/"c_([a-zA-Z0-9_-]{8,128})"/);
      if (jm && !RESERVED_APP_ROUTES.has(jm[1].toLowerCase())) {
        return jm[1];
      }
    }

    return null;
  }

  function cleanConversationTitle(el) {
    if (!el) return '';
    // Başlığı YALNIZCA bu sohbet satırının kendi başlık düğümünden oku; asla aria-label'dan türetme!
    const titleNode = el.querySelector('.conversation-title, [data-test-id="conversation-title"], .gds-label-l');
    const cleanLines = titleNode ? extractCleanTextLines(titleNode) : extractCleanTextLines(el);
    for (const line of cleanLines) {
      if (/^(more_vert|keep|push_pin|daha fazla|sabitlendi|pinned)$/i.test(line)) continue;
      if (isDisallowedConversationTitle(line)) continue;
      return line;
    }
    return '';
  }

  function syncConversations() {
    try {
      const seen = new Set();
      const items = [];

      // Yalnızca gerçek sohbet listesi konteynerindeki gerçek sohbet bağlantı/öğelerini tara
      const listRoot = findConversationListContainer();
      const candidates = listRoot.querySelectorAll('a[href*="/app/"], [data-test-id="conversation"]');

      for (const el of candidates) {
        if (isDisallowedConversationElement(el)) continue;
        const id = extractConversationIdFromElement(el);
        if (!id || seen.has(id)) continue;
        const title = cleanConversationTitle(el);
        if (!title || isDisallowedConversationTitle(title)) continue;
        seen.add(id);
        items.push({ id, title, pinned: isElementPinned(el) });
        if (items.length >= 100) break;
      }

      if (items.length === 0) {
        ensureSideNavHydrated();
        return;
      }

      const hash = JSON.stringify(items);
      if (hash !== lastConvHash) {
        lastConvHash = hash;
        post({ type: 'conversations', items });
      }
    } catch (_) {}
  }

  // -------------------------------------------------------------------------
  // 4. Geçmiş Sohbet Mesajlarını Yükleme (Race-Condition + Boş DOM Korumalı)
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
    const nodes = Array.from(document.querySelectorAll(
      'user-query, model-response, [data-test-id="user-query"], [data-test-id="model-response"]'
    ));

    const filtered = nodes.filter(n => !nodes.some(other => other !== n && other.contains(n)));

    for (const node of filtered) {
      const tag = node.tagName.toLowerCase();
      const isUser = tag === 'user-query' || node.getAttribute('data-test-id') === 'user-query';
      const md = isUser
        ? htmlNodeToMarkdown(
            node.querySelector('.query-text, [data-test-id="query-text"], p') || node
          ).replace(/\n{3,}/g, '\n\n').trim()
        : extractResponseMarkdown(node);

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
    stopLoadWatchers();
    activeLoadRequestId = requestId;

    let ticks = 0;
    let lastFp = '';
    let stableTicks = 0;
    let directNavTried = false;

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
          location.href = 'https://gemini.google.com/app/' + encodeURIComponent(remoteId);
        }
        if (ticks >= 40) {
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

      const turns = extractAllTurnsFromCurrentDom();
      const fp = turnsFingerprint(turns);

      // Yalnızca gerçek user-query / model-response düğümleri oluşup stabilize olunca bildir
      if (turns.length > 0 && (!requireChange || fp !== prevFingerprint || ticks >= 8)) {
        if (fp === lastFp) {
          if (isTick) stableTicks++;
        } else {
          lastFp = fp;
          stableTicks = 0;
        }
        if (stableTicks >= 2 || ticks >= 24) {
          finishSuccess(turns);
          return;
        }
      }

      if (ticks >= 42) {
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
    }

    const prevFp = alreadyOnTarget ? '' : turnsFingerprint(extractAllTurnsFromCurrentDom());
    const link = !forceNavigate
      ? Array.from(document.querySelectorAll('a[href*="/app/"], [data-test-id="conversation"]'))
          .find(el => extractConversationIdFromElement(el) === remoteId)
      : null;

    if (link) {
      link.click();
      // İlk tıklama garantisi: 450 ms içinde SPA URL'yi değiştirmezse doğrudan hedef URL'ye git
      loadFallbackNavTimer = setTimeout(() => {
        if (requestId === activeLoadRequestId && currentRemoteIdFromUrl() !== remoteId) {
          location.href = 'https://gemini.google.com/app/' + encodeURIComponent(remoteId);
        }
      }, 450);
    } else {
      location.href = 'https://gemini.google.com/app/' + encodeURIComponent(remoteId);
    }

    observeLoadedConversation(requestId, remoteId, prevFp, !alreadyOnTarget);
  }

  // -------------------------------------------------------------------------
  // 5. Canlı Model İsimlerini Dinamik Olarak Çekme (İkon Ligatürleri Filtreli)
  // -------------------------------------------------------------------------
  let lastModelsHash = '';
  let probingModels = false;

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
        // Material Symbols snake_case ligatür koruması (ör. check_small, arrow_forward)
        if (/^[a-z0-9]+(_[a-z0-9]+)+$/.test(s)) return false;
        return true;
      });

    // Ardışık tekrarları kaldır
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

  const MODEL_ACTION_BLACKLIST_RE = /^(paylaş|sabitle|sabitlemeyi kaldır|yeniden adlandır|okunmadı olarak işaretle|okundu olarak işaretle|sil|sohbeti sil|kopyala|bağlantıyı kopyala|bildir|share|pin|unpin|rename|delete|delete chat|mark as unread|mark as read|copy link|report|etkinlik|activity|ayarlar|settings|yardım|help|gizlilik|privacy|oturumu kapat|çıkış yap|sign out|dosya yükle|dosya yükleyin|drive'dan ekle|görüntü oluştur|video oluştur|diğer yüklemeler|diğer araçlar|google'da ara)$/i;

  function isDisallowedModelActionLabel(text) {
    const low = (text || '').trim().toLocaleLowerCase('tr-TR');
    if (!low || low.includes('@')) return true;
    return MODEL_ACTION_BLACKLIST_RE.test(low);
  }

  function findModelSwitcherButton() {
    const direct =
      document.querySelector('bard-mode-switcher button') ||
      document.querySelector('[data-test-id="bard-mode-menu-button"]') ||
      document.querySelector('button[aria-label*="model" i]') ||
      document.querySelector('button[aria-label*="Mod seç" i]');
    if (direct && !direct.closest('side-navigation-v2, bard-sidenav, conversations-list')) {
      return direct;
    }

    const input = findComposerInput();
    const composerRoot = input ? (input.closest('input-area-v2, .input-area-container, form, fieldset') || input.parentElement?.parentElement?.parentElement) : null;
    if (composerRoot) {
      const btns = Array.from(composerRoot.querySelectorAll('button'));
      for (const b of btns) {
        if (b.closest('side-navigation-v2, bard-sidenav')) continue;
        const lines = extractCleanTextLines(b);
        const txt = lines[0] || '';
        if (!txt || txt.length > 28) continue;
        if (isDisallowedModelActionLabel(txt)) continue;
        if (/ekranı paylaş|share|gönder|send|durdur|stop|mikrofon|mic|dosya|upload|ekle|add/i.test(txt)) continue;
        if (b.getAttribute('aria-haspopup') || b.querySelector('mat-icon, svg, .google-symbols')) {
          return b;
        }
      }
    }
    return null;
  }

  function extractShortModelLabel(btn) {
    if (!btn) return '';
    const lines = extractCleanTextLines(btn);
    const label = lines[0] || '';
    if (!label || isDisallowedModelActionLabel(label)) return '';
    return label;
  }

  function collectOverlayMenuPanels() {
    return Array.from(document.querySelectorAll(
      '.cdk-overlay-pane .mat-mdc-menu-panel, .cdk-overlay-pane [role="menu"], .cdk-overlay-pane [role="listbox"], .mat-mdc-menu-panel'
    ));
  }

  function parseModelItemsFromPanel(panel) {
    if (!panel) return [];
    const menuEls = panel.querySelectorAll(
      '.mat-mdc-menu-content button, button[role="menuitem"], button[role="menuitemradio"], [role="menuitem"], [role="menuitemradio"], [role="option"]'
    );
    const items = [];
    const seen = new Set();

    for (const el of menuEls) {
      const cleanLines = extractCleanTextLines(el);
      if (cleanLines.length === 0) continue;
      const title = cleanLines[0];
      const subtitle = cleanLines.length > 1 ? cleanLines[1] : '';

      // Sohbet 3-nokta bağlam menüsü / sistem eylemi tespit edilirse TÜM menüyü kesin reddet!
      if (isDisallowedModelActionLabel(title) || (subtitle && isDisallowedModelActionLabel(subtitle))) {
        return [];
      }

      if (/düşünme düzeyi|thinking level|yükselt|upgrade/i.test(title)) {
        continue;
      }

      // Gerçek model seçeneklerinde başlık ile alt açıklama ayrı ve anlamlı olmalıdır
      // (Paylaş / Paylaş gibi tek satırlık bağlam menüsü öğelerini ele)
      if (!subtitle || title.toLocaleLowerCase('tr-TR') === subtitle.toLocaleLowerCase('tr-TR')) {
        continue;
      }

      // Kısa model adı: alt satır tek/iki kelimelik gerçek model adıysa (Neon, Helium, Carbon, 2.5 Pro, Flash vb.) onu kullan
      let shortName = title;
      if (subtitle.length <= 22 && subtitle.split(' ').length <= 2 && !/sağlar|yardım|analiz|görev/i.test(subtitle)) {
        shortName = subtitle;
      }
      if (isDisallowedModelActionLabel(shortName)) {
        return [];
      }

      const key = title + '|' + subtitle;
      if (seen.has(key)) continue;
      seen.add(key);

      const selected =
        el.getAttribute('aria-checked') === 'true' ||
        el.getAttribute('aria-selected') === 'true' ||
        el.classList.contains('mdc-list-item--selected') ||
        hasIconKeyword(el, /check/i);
      const locked =
        el.disabled === true ||
        el.getAttribute('aria-disabled') === 'true' ||
        hasIconKeyword(el, /lock/i);

      items.push({
        id: shortName.toLowerCase().replace(/\s+/g, '_'),
        short_name: shortName,
        title,
        subtitle,
        selected,
        locked
      });
    }
    return items;
  }

  function findOpenedModelPanel(btn, preExistingPanels) {
    const controlledId = btn && (btn.getAttribute('aria-controls') || btn.getAttribute('aria-owns'));
    if (controlledId) {
      const direct = document.getElementById(controlledId);
      if (direct) return direct;
    }
    const currentPanels = collectOverlayMenuPanels();
    for (let i = currentPanels.length - 1; i >= 0; i--) {
      if (!preExistingPanels.has(currentPanels[i])) {
        return currentPanels[i];
      }
    }
    return currentPanels.length > 0 ? currentPanels[currentPanels.length - 1] : null;
  }

  function syncLiveModels(allowMenuProbe) {
    try {
      const btn = findModelSwitcherButton();
      const activeLabel = extractShortModelLabel(btn);

      // Sayfadaki rastgele açık menüleri (3-nokta sohbet menüsü vb.) ASLA körlemesine okuma!
      // Yalnızca model seçici butonuna tıklandıktan hemen sonra açılan overlay menüyü oku.
      if (allowMenuProbe && btn && !probingModels && document.visibilityState !== 'visible') {
        probingModels = true;
        const preExistingPanels = new Set(collectOverlayMenuPanels());
        btn.click();
        setTimeout(() => {
          try {
            const panel = findOpenedModelPanel(btn, preExistingPanels);
            const probed = parseModelItemsFromPanel(panel);
            if (probed.length > 0) {
              const active = (probed.find(i => i.selected)?.short_name) || activeLabel || probed[0].short_name;
              const hash = active + '|' + JSON.stringify(probed);
              if (hash !== lastModelsHash) {
                lastModelsHash = hash;
                post({ type: 'models', active_model: active, items: probed });
              }
            } else if (activeLabel && !lastModelsHash) {
              const fallback = [{
                id: activeLabel.toLowerCase().replace(/\s+/g, '_'),
                short_name: activeLabel,
                title: activeLabel,
                subtitle: 'Aktif Gemini modeli',
                selected: true,
                locked: false
              }];
              const hash = activeLabel + '|' + JSON.stringify(fallback);
              lastModelsHash = hash;
              post({ type: 'models', active_model: activeLabel, items: fallback });
            }
          } finally {
            document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', code: 'Escape', bubbles: true }));
            setTimeout(() => { probingModels = false; }, 1200);
          }
        }, 320);
        return;
      }

      if (activeLabel && !lastModelsHash) {
        const fallback = [{
          id: activeLabel.toLowerCase().replace(/\s+/g, '_'),
          short_name: activeLabel,
          title: activeLabel,
          subtitle: 'Aktif Gemini modeli',
          selected: true,
          locked: false
        }];
        lastModelsHash = activeLabel + '|' + JSON.stringify(fallback);
        post({ type: 'models', active_model: activeLabel, items: fallback });
      }
    } catch (_) {}
  }

  function selectModelInWeb(targetName) {
    try {
      const btn = findModelSwitcherButton();
      if (!btn) return;
      const preExistingPanels = new Set(collectOverlayMenuPanels());
      btn.click();
      setTimeout(() => {
        const panel = findOpenedModelPanel(btn, preExistingPanels);
        const validItems = parseModelItemsFromPanel(panel);
        if (!panel || validItems.length === 0) {
          document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', code: 'Escape', bubbles: true }));
          return;
        }
        const menuEls = Array.from(panel.querySelectorAll(
          '.mat-mdc-menu-content button, button[role="menuitem"], button[role="menuitemradio"], [role="menuitem"], [role="menuitemradio"], [role="option"]'
        ));
        const norm = (targetName || '').trim().toLocaleLowerCase('tr-TR');
        const match = menuEls.find((el) => {
          const lines = extractCleanTextLines(el);
          if (lines.length === 0 || isDisallowedModelActionLabel(lines[0])) return false;
          return lines.some(l => l.toLocaleLowerCase('tr-TR').includes(norm));
        });
        if (match) {
          match.click();
          setTimeout(() => syncLiveModels(false), 300);
        } else {
          document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', code: 'Escape', bubbles: true }));
        }
      }, 260);
    } catch (_) {}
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
    const startMs = Date.now();

    const maybeEmitBinding = () => {
      const rid = currentRemoteIdFromUrl();
      if (!rid) return { remoteId: null, remoteTitle: null };
      const title = findSidebarTitleForRemoteId(rid);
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

      const binding = maybeEmitBinding();
      const target = findNewResponseContainer(baselineSet, baselineUrl, baselineLastMd);
      if (target) {
        activeStreamTarget = target;
      }
      const generating = isGeneratingNow();

      if (target) {
        const md = extractResponseMarkdown(target);
        const images = extractImagesFromElement(target);
        if (md.length > 0 || images.length > 0) {
          if (!sawContent) {
            sawContent = true;
            firstContentMs = Date.now();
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

      const quickDone = sawContent && !generating && (Date.now() - firstContentMs >= 550) && unchangedTicks >= 2;
      const steadyDone = sawContent && !generating && unchangedTicks >= 3;
      if (quickDone || steadyDone) {
        const finalMd = activeStreamTarget ? (extractResponseMarkdown(activeStreamTarget) || lastSnapshot) : lastSnapshot;
        const images = activeStreamTarget ? extractImagesFromElement(activeStreamTarget) : [];
        const finalBind = maybeEmitBinding();
        stopWatchingStream();
        post({
          type: 'stream_complete',
          turn_id: turnId,
          markdown: finalMd || null,
          images,
          remote_id: finalBind.remoteId,
          remote_title: finalBind.remoteTitle
        });
        // Gemini'nin yeni sohbete otomatik başlık atamasını yakalamak için art arda eşitle
        [450, 1500, 3200].forEach((delay) => {
          setTimeout(() => {
            syncConversations();
            const rid = currentRemoteIdFromUrl() || finalBind.remoteId;
            if (rid) {
              const title = findSidebarTitleForRemoteId(rid);
              if (title) {
                post({ type: 'conversation_bound', turn_id: turnId, remote_id: rid, title });
              }
            }
          }, delay);
        });
        return;
      }

      if (Date.now() - startMs > 180000) {
        stopWatchingStream();
        post({
          type: 'stream_error',
          turn_id: turnId,
          reason: 'Yanıt 180 saniye içinde tamamlanamadı.'
        });
      }
    };

    activeObserver = new MutationObserver(() => {
      if (settleTimer) clearTimeout(settleTimer);
      settleTimer = setTimeout(sample, 35);
    });
    activeObserver.observe(document.body, { childList: true, subtree: true, characterData: true });
    pollTimer = setInterval(sample, 140);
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

  let lastAuthSent = null;
  function syncAll(allowModelProbe) {
    const authed = isUserSignedIn();
    if (authed !== lastAuthSent) {
      lastAuthSent = authed;
      post({ type: 'auth_state', authenticated: authed });
    }
    if (authed) {
      syncUserProfile();
      syncConversations();
      syncLiveModels(!!allowModelProbe);
    }
  }

  // SPA hidrasyonunu yakalamak için kademeli eşitleme + DOM gözlemcisi
  let bgDebounce = null;
  const startBackgroundHydrationWatcher = () => {
    [1000, 2400, 4800, 8500].forEach((ms, idx) => {
      setTimeout(() => syncAll(idx === 1 || idx === 3), ms);
    });
    if (document.body) {
      const obs = new MutationObserver(() => {
        if (bgDebounce) clearTimeout(bgDebounce);
        bgDebounce = setTimeout(() => syncAll(false), 1200);
      });
      obs.observe(document.body, { childList: true, subtree: true });
    }
  };

  window.__geminiDesktop = {
    sendPrompt,
    stopGeneration,
    syncConversations,
    syncAll: () => syncAll(true),
    selectConversation,
    observeLoadedConversation: (reqId, rid) => observeLoadedConversation(reqId, rid, '', false),
    selectModel: selectModelInWeb,
    fetchMedia,
    newChat: () => {
      activeLoadRequestId = 0;
      stopLoadWatchers();
      clickNewChatButton();
    }
  };

  if (document.readyState === 'loading') {
    window.addEventListener('DOMContentLoaded', startBackgroundHydrationWatcher);
  } else {
    startBackgroundHydrationWatcher();
  }
})();"#;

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
    // Bölgesel Google oturum çerez eşitleme alanları (örn. accounts.google.com.tr, accounts.google.de)
    if let Some(suffix) = host_lower.strip_prefix("accounts.google.") {
        let parts: Vec<&str> = suffix.split('.').collect();
        if (parts.len() == 1 || parts.len() == 2)
            && parts
                .iter()
                .all(|p| (2..=3).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_lowercase()))
        {
            return true;
        }
    }
    false
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use base64::Engine;
    use super::{is_allowed_bridge_origin, is_allowed_webview_navigation_url};
    use std::cell::RefCell;
    use std::rc::Rc;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2, ICoreWebView2Controller,
        ICoreWebView2Environment, ICoreWebView2EnvironmentOptions, ICoreWebView2Settings3,
        ICoreWebView2Settings4, ICoreWebView2_2, COREWEBVIEW2_PERMISSION_STATE_DENY,
    };
    use webview2_com::{
        take_pwstr, AddScriptToExecuteOnDocumentCreatedCompletedHandler,
        CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
        CreateCoreWebView2EnvironmentCompletedHandler, ExecuteScriptCompletedHandler,
        GetCookiesCompletedHandler, NavigationCompletedEventHandler,
        NavigationStartingEventHandler, PermissionRequestedEventHandler, SourceChangedEventHandler,
        WebMessageReceivedEventHandler,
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
        GetMessageW, GetWindowLongPtrW, PostQuitMessage, RegisterClassW, SetForegroundWindow,
        SetWindowLongPtrW, ShowWindow, TranslateMessage, CW_USEDEFAULT, GWLP_USERDATA, MSG,
        SW_HIDE, SW_SHOW, WM_CLOSE, WM_DESTROY, WM_SIZE, WNDCLASSW, WS_EX_APPWINDOW,
        WS_OVERLAPPEDWINDOW,
    };

    struct StaContext {
        hwnd: HWND,
        controller: Option<ICoreWebView2Controller>,
        webview: Option<ICoreWebView2>,
        job_handle: Option<HANDLE>,
        cmd_rx: Receiver<BridgeCommand>,
        event_tx: Sender<BridgeEvent>,
        cookie_vault: CookieVault,
        egui_ctx: egui::Context,
        auth_visible: bool,
        pending_commands: Vec<BridgeCommand>,
        /// Hızlı sohbet değiştirme yarışlarını (race condition) elemek için en son yükleme isteği.
        latest_load_request_id: u64,
        /// Tam sayfa gezintisi olursa yükleme gözlemcisini kaldığı yerden sürdürecek hedef.
        active_load_target: Option<(u64, String)>,
        /// Aktif yanıt akışının tur kimliği (URL /app/<id> olduğunda yerel sohbetle birleştirilir).
        active_stream_turn_id: Option<u64>,
    }

    impl StaContext {
        fn emit(&self, event: BridgeEvent) {
            let _ = self.event_tx.send(event);
            self.egui_ctx.request_repaint();
        }

        fn set_window_visible(&mut self, visible: bool) {
            self.auth_visible = visible;
            unsafe {
                let _ = ShowWindow(self.hwnd, if visible { SW_SHOW } else { SW_HIDE });
                if visible {
                    let _ = SetForegroundWindow(self.hwnd);
                }
            }
            self.resize_controller_to_client();
            if let Some(ctrl) = &self.controller {
                unsafe {
                    let _ = ctrl.SetIsVisible(visible);
                }
            }
            self.emit(BridgeEvent::AuthWindowVisibilityChanged(visible));
        }

        fn resize_controller_to_client(&self) {
            if let Some(ctrl) = &self.controller {
                let mut rc = RECT::default();
                unsafe {
                    if GetClientRect(self.hwnd, &mut rc).is_ok() {
                        // Gizliyken bile geniş masaüstü düzenini (1280×860) koru ki
                        // Gemini sol kenar çubuğu daraltılmadan tüm sohbet listesini render etsin.
                        if rc.right - rc.left < 1100 || rc.bottom - rc.top < 720 {
                            rc.left = 0;
                            rc.top = 0;
                            rc.right = 1280;
                            rc.bottom = 860;
                        }
                        let _ = ctrl.SetBounds(rc);
                    }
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
                    self.execute_js(
                        "window.__geminiDesktop && window.__geminiDesktop.stopGeneration();",
                    );
                }
                BridgeCommand::NewChat => {
                    self.active_load_target = None;
                    self.active_stream_turn_id = None;
                    self.latest_load_request_id = self.latest_load_request_id.wrapping_add(1);
                    self.execute_js("window.__geminiDesktop && window.__geminiDesktop.newChat();");
                }
                BridgeCommand::SelectConversation {
                    request_id,
                    remote_id,
                    force_navigate,
                } => {
                    self.latest_load_request_id = request_id;
                    self.active_load_target = Some((request_id, remote_id.clone()));
                    if let Ok(json_id) = serde_json::to_string(&remote_id) {
                        self.execute_js(&format!(
                            "window.__geminiDesktop && window.__geminiDesktop.selectConversation({request_id}, {json_id}, {force_navigate});"
                        ));
                    }
                }
                BridgeCommand::SelectModel { model_name } => {
                    if let Ok(json_name) = serde_json::to_string(&model_name) {
                        self.execute_js(&format!(
                            "window.__geminiDesktop && window.__geminiDesktop.selectModel({json_name});"
                        ));
                    }
                }
                BridgeCommand::SelectThinkingLevel { level } => {
                    let label = level.title_tr();
                    if let Ok(json_lvl) = serde_json::to_string(label) {
                        self.execute_js(&format!(
                            "window.__geminiDesktop && window.__geminiDesktop.selectModel({json_lvl});"
                        ));
                    }
                }
                BridgeCommand::SyncAll => {
                    self.sync_cookies();
                    self.execute_js("window.__geminiDesktop && window.__geminiDesktop.syncAll();");
                }
                BridgeCommand::FetchMedia { request_id, url } => {
                    if let Ok(json_url) = serde_json::to_string(&url) {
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
                }
                BridgeCommand::ReloadSession => {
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
                        guard.execute_js("window.__geminiDesktop && window.__geminiDesktop.syncAll();");
                    }
                    return LRESULT(0);
                }
                WM_DESTROY => {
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

        // Geniş masaüstü boyutu (1280×860): gizli modda bile Gemini sol kenar çubuğu açık hidrate olur.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_APPWINDOW,
                class_name,
                w!("Google Gemini Oturum Aç — İzole Profil"),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                1280,
                860,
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
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        host_hwnd_out.store(hwnd.0 as isize, Ordering::Release);

        let state = Rc::new(RefCell::new(StaContext {
            hwnd,
            controller: None,
            webview: None,
            job_handle,
            cmd_rx,
            event_tx: event_tx.clone(),
            cookie_vault,
            egui_ctx: egui_ctx.clone(),
            auth_visible: false,
            pending_commands: Vec::new(),
            latest_load_request_id: 0,
            active_load_target: None,
            active_stream_turn_id: None,
        }));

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
            // Gizlilik & telemetri sertleştirmesi: kilitlenme raporları, arka plan ağ ping'leri,
            // bileşen güncellemeleri ve tarayıcı eşitleme tamamen devre dışı.
            options.set_additional_browser_arguments(
                "--disable-features=msWebOOUI,msPdfOOUI --autoplay-policy=no-user-gesture-required --disable-breakpad --disable-crash-reporter --no-pings --disable-background-networking --disable-component-update --disable-sync"
                    .to_owned(),
            );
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
                            let _ = ctrl.SetIsVisible(false);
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
                                        }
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
                                    inspect_current_url(&state_nav, &wv);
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
                                    inspect_current_url(&state_src, &wv);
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
                            ctx.emit(BridgeEvent::StatusChanged(BridgeStatus::Connecting));
                            ctx.flush_pending_after_ready();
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

    fn inspect_current_url(state: &Rc<RefCell<StaContext>>, wv: &ICoreWebView2) {
        let mut uri_raw = PWSTR::null();
        if unsafe { wv.Source(&mut uri_raw) }.is_err() {
            return;
        }
        let uri = take_pwstr(uri_raw);
        let lower = uri.to_ascii_lowercase();
        tracing::debug!("WebView2 gezindi: {}", scrub_url(&uri));

        if lower.contains("accounts.google.com") || lower.contains("servicelogin") {
            state
                .borrow()
                .emit(BridgeEvent::StatusChanged(BridgeStatus::AuthRequired));
        } else if lower.starts_with("https://gemini.google.com") {
            let ctx = state.borrow();
            ctx.sync_cookies();
            ctx.execute_js("window.__geminiDesktop && window.__geminiDesktop.syncAll();");

            if let Some(remote_id) = extract_remote_id_from_uri(&uri) {
                // Aktif yeni sohbet akışı sırasında URL /app/<id> olduysa hemen yerel sohbetle birleştir
                if let Some(turn_id) = ctx.active_stream_turn_id {
                    ctx.emit(BridgeEvent::ConversationBound {
                        turn_id,
                        remote_id: remote_id.clone(),
                        title: None,
                    });
                }

                // Tam sayfa gezintisiyle açılan bir sohbet hedefi varsa gözlemciyi yeniden bağla
                if let Some((req_id, ref target_rid)) = ctx.active_load_target {
                    if target_rid == &remote_id {
                        if let Ok(json_id) = serde_json::to_string(&remote_id) {
                            ctx.execute_js(&format!(
                                "window.__geminiDesktop && window.__geminiDesktop.observeLoadedConversation({req_id}, {json_id});"
                            ));
                        }
                    }
                }
            } else if let Some((req_id, ref target_rid)) = ctx.active_load_target {
                // İlk açılışta WebView2 /app'e yeni indiyse bekleyen ilk sohbet tıklamasını hemen başlat
                if let Ok(json_id) = serde_json::to_string(target_rid) {
                    ctx.execute_js(&format!(
                        "window.__geminiDesktop && window.__geminiDesktop.selectConversation({req_id}, {json_id}, false);"
                    ));
                }
            }
        }
    }

    fn handle_incoming_js_message(state: &Rc<RefCell<StaContext>>, raw_json: &str) {
        let Ok(parsed) = serde_json::from_str::<IncomingWebMessage>(raw_json) else {
            return;
        };

        match parsed {
            IncomingWebMessage::StreamStarted { turn_id } => {
                state.borrow().emit(BridgeEvent::StreamStarted { turn_id });
            }
            IncomingWebMessage::StreamSnapshot {
                turn_id,
                markdown,
                images,
                remote_id,
                remote_title,
            } => {
                let image_urls = images.into_iter().map(|i| (i.alt, i.url)).collect();
                state.borrow().emit(BridgeEvent::StreamSnapshot {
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
                state.borrow().emit(BridgeEvent::ConversationBound {
                    turn_id,
                    remote_id,
                    title,
                });
            }
            IncomingWebMessage::Conversations { items } => {
                let mapped = items
                    .into_iter()
                    .map(|c| RemoteConversationItem {
                        remote_id: c.id,
                        title: c.title,
                        pinned: c.pinned,
                    })
                    .collect();
                state
                    .borrow()
                    .emit(BridgeEvent::ConversationsSynced(mapped));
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
                ctx.emit(BridgeEvent::ConversationLoadFailed {
                    request_id,
                    remote_id,
                    reason: scrub(&reason),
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
                state.borrow().emit(BridgeEvent::ProfileSynced(profile));
            }
            IncomingWebMessage::Models {
                active_model,
                items,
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
                // Kirli bir bağlam menüsü geldiyse (Paylaş/Sabitle/Sil vb.) tamamen reddet
                if models.is_empty() {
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
                state.borrow().emit(BridgeEvent::ModelsSynced {
                    active_model: clean_active,
                    models,
                });
            }
            IncomingWebMessage::MediaOk {
                request_id,
                mime,
                data,
            } => match base64::engine::general_purpose::STANDARD.decode(data.as_bytes()) {
                Ok(bytes) if !bytes.is_empty() => {
                    state.borrow().emit(BridgeEvent::MediaFetchSuccess {
                        request_id,
                        bytes,
                        mime_type: mime,
                    });
                }
                _ => {
                    state.borrow().emit(BridgeEvent::MediaFetchFailed {
                        request_id,
                        reason: "WebView2 boş veya geçersiz medya verisi döndürdü".to_owned(),
                    });
                }
            },
            IncomingWebMessage::MediaErr { request_id, reason } => {
                state.borrow().emit(BridgeEvent::MediaFetchFailed {
                    request_id,
                    reason: scrub(&reason),
                });
            }
            IncomingWebMessage::AuthState { authenticated } => {
                let mut ctx = state.borrow_mut();
                if authenticated {
                    ctx.emit(BridgeEvent::StatusChanged(BridgeStatus::Authenticated));
                    if ctx.auth_visible {
                        ctx.set_window_visible(false);
                    }
                    ctx.sync_cookies();
                } else {
                    ctx.emit(BridgeEvent::StatusChanged(BridgeStatus::AuthRequired));
                }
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
}
