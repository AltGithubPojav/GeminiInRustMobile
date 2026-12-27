//! Konuşma, mesaj, geçmiş yükleme ve akıcı (smooth) kelime/cümle belirme durum makinesi.

use crate::backend::session::{
    atomic_write_bytes, is_disallowed_conversation_title, is_valid_remote_conversation_id,
};
use crate::backend::stream_parser::{MarkdownBlock, StreamParser, StreamUpdate};
use crate::backend::webview_bridge::{RemoteConversationItem, RemoteConversationTurn};
use crate::state::attachment::AttachmentId;
use crate::utils::perf::SpringValue;
use crate::utils::privacy::{dpapi_decrypt_user_scope, dpapi_encrypt_user_scope};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Instant;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MessageRole {
    User,
    Assistant,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageStatus {
    Complete,
    Thinking,
    Streaming,
    Stopped,
    Error(String),
}

impl MessageStatus {
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Thinking | Self::Streaming)
    }
}

/// Akıcı yanıt yazım animasyonunda ön uç yumuşak belirme penceresi (karakter cinsinden).
pub const STREAM_REVEAL_FADE_CHARS: f32 = 32.0;

pub struct ChatMessage {
    pub id: String,
    pub role: MessageRole,
    pub parser: StreamParser,
    pub attachments: Vec<AttachmentId>,
    pub status: MessageStatus,
    pub created_at: DateTime<Utc>,
    pub thinking_ms: Option<u64>,
    pub tokens_per_sec: Option<f32>,
    pub entrance: SpringValue,
    /// Uyarlanabilir tamponlu akıcı yazım başlığı (görünür karakter konumu).
    /// `None` olduğunda tüm metin %100 opak ve animasyon tamamen durmuştur (0 FPS idle).
    pub reveal_head: Option<f32>,
    /// Damped/yumuşatılmış akıcı yazım hızı (karakter/sn); "tak tak" sıçramaları yok eder.
    pub reveal_velocity: f32,
}

impl ChatMessage {
    pub fn user(content: &str, attachments: Vec<AttachmentId>) -> Self {
        let mut entrance = SpringValue::md3_emphasized(0.0);
        entrance.set_target(1.0);
        Self {
            id: Uuid::new_v4().to_string(),
            role: MessageRole::User,
            parser: StreamParser::from_complete(content),
            attachments,
            status: MessageStatus::Complete,
            created_at: Utc::now(),
            thinking_ms: None,
            tokens_per_sec: None,
            entrance,
            reveal_head: None,
            reveal_velocity: 0.0,
        }
    }

    pub fn assistant_thinking() -> Self {
        let mut entrance = SpringValue::md3_emphasized(0.0);
        entrance.set_target(1.0);
        Self {
            id: Uuid::new_v4().to_string(),
            role: MessageRole::Assistant,
            parser: StreamParser::new(),
            attachments: Vec::new(),
            status: MessageStatus::Thinking,
            created_at: Utc::now(),
            thinking_ms: None,
            tokens_per_sec: None,
            entrance,
            reveal_head: Some(0.0),
            reveal_velocity: 0.0,
        }
    }

    pub fn loaded_from_history(role: MessageRole, content: &str) -> Self {
        let mut entrance = SpringValue::md3_emphasized(1.0);
        entrance.snap(1.0);
        Self {
            id: Uuid::new_v4().to_string(),
            role,
            parser: StreamParser::from_complete(content),
            attachments: Vec::new(),
            status: MessageStatus::Complete,
            created_at: Utc::now(),
            thinking_ms: None,
            tokens_per_sec: None,
            entrance,
            reveal_head: None,
            reveal_velocity: 0.0,
        }
    }

    pub fn raw_content(&self) -> &str {
        self.parser.raw_text()
    }

    pub fn blocks(&self) -> &[MarkdownBlock] {
        self.parser.blocks()
    }

    pub fn reconcile_snapshot(&mut self, markdown: &str) -> StreamUpdate {
        self.parser.reconcile_snapshot(markdown)
    }

    pub fn attach_image(&mut self, id: AttachmentId) {
        if !self.attachments.contains(&id) {
            self.attachments.push(id);
        }
    }

    /// Uyarlanabilir tamponlu ipeksi yazım motoru (adaptive smoothed reveal cursor):
    /// DOM'dan parçalar büyük bloklar halinde gelse bile hızı üstel sönümleme ile
    /// yumuşatarak 60/144Hz'de akıcı biçimde açar; tampon tamamen ekrana dökülünce
    /// `None` durumuna geçip 0 FPS idle-sleep modunu korur.
    pub fn step_reveal(&mut self, dt: f32, speed_multiplier: f32, reduce_motion: bool) -> bool {
        let Some(head) = self.reveal_head else {
            self.reveal_velocity = 0.0;
            return false;
        };

        let total_chars = self.raw_content().chars().count() as f32;
        if reduce_motion {
            self.reveal_velocity = 0.0;
            if !self.status.is_active() {
                self.reveal_head = None;
            } else {
                self.reveal_head = Some(total_chars + STREAM_REVEAL_FADE_CHARS);
            }
            return false;
        }

        let target = total_chars + STREAM_REVEAL_FADE_CHARS;
        let backlog = (target - head).max(0.0);
        if backlog <= 0.25 {
            self.reveal_velocity = 0.0;
            if !self.status.is_active() {
                self.reveal_head = None;
                return false;
            }
            self.reveal_head = Some(target);
            return false;
        }

        let mult = speed_multiplier.clamp(0.5, 2.0);
        let dt_clamped = dt.clamp(0.0005, 0.05);

        // Tampon büyüdükçe akıcı hızlanan, tampon azaldıkça yumuşakça yavaşlayan hedef hız eğrisi
        let desired_vel = if self.status.is_active() {
            ((34.0 + backlog.powf(0.84) * 3.1) * mult).clamp(28.0 * mult, 340.0 * mult)
        } else {
            ((48.0 + backlog.powf(0.88) * 3.8) * mult).clamp(42.0 * mult, 420.0 * mult)
        };

        // Ani hız sıçramasını ve duraksamayı ("tak tak") önleyen damped hız ivmesi
        let damping_rate = if desired_vel > self.reveal_velocity {
            7.5
        } else {
            5.2
        };
        let blend = 1.0 - (-damping_rate * dt_clamped).exp();
        self.reveal_velocity += (desired_vel - self.reveal_velocity) * blend;

        let next = (head + self.reveal_velocity * dt_clamped).min(target);
        self.reveal_head = Some(next);

        if next >= target - 0.25 && !self.status.is_active() {
            self.reveal_head = None;
            self.reveal_velocity = 0.0;
            false
        } else {
            true
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationSummary {
    pub id: String,
    pub remote_id: Option<String>,
    pub title: String,
    pub updated_at: DateTime<Utc>,
    pub pinned: bool,
    pub preview: String,
}

pub struct Conversation {
    pub summary: ConversationSummary,
    pub messages: Vec<ChatMessage>,
    /// Geçmiş sohbet tıklandığında WebView2'den mesajlar yükleniyorsa `true`.
    pub loading_history: bool,
    /// Otomatik denemeler tükendiyse siyah ekranda kalmak yerine kurtarma kartı gösterir.
    pub load_error: Option<String>,
    /// Sol menüden silinirken ~240 ms süren yumuşak kapanma animasyonu ilerlemesi (`0.0..=1.0`).
    pub deleting_progress: Option<f32>,
}

impl Conversation {
    pub fn new_empty(title: impl Into<String>) -> Self {
        Self {
            summary: ConversationSummary {
                id: Uuid::new_v4().to_string(),
                remote_id: None,
                title: title.into(),
                updated_at: Utc::now(),
                pinned: false,
                preview: String::new(),
            },
            messages: Vec::new(),
            loading_history: false,
            load_error: None,
            deleting_progress: None,
        }
    }

    pub fn from_remote(remote_id: String, title: String, pinned: bool) -> Self {
        Self {
            summary: ConversationSummary {
                id: format!("remote:{remote_id}"),
                remote_id: Some(remote_id),
                title,
                updated_at: Utc::now(),
                pinned,
                preview: String::new(),
            },
            messages: Vec::new(),
            loading_history: false,
            load_error: None,
            deleting_progress: None,
        }
    }

    /// Siyah Ekran Yasağı değişmezi: uzak kimliği olan bir sohbetin mesajları henüz boşsa
    /// (ve hata durumu yoksa) istisnasız olarak Apple tarzı "Geçmiş yükleniyor..." görünür.
    pub fn should_show_history_loading(&self) -> bool {
        self.messages.is_empty()
            && self.load_error.is_none()
            && (self.loading_history || self.summary.remote_id.is_some())
    }
}

/// Hızlı sohbet değiştirme yarışlarını (race condition) önleyen aktif yükleme takipçisi.
#[derive(Debug, Clone)]
pub struct ActiveLoadRequest {
    pub request_id: u64,
    pub conversation_id: String,
    pub remote_id: String,
    pub started_at: Instant,
    pub retry_count: u8,
}

#[derive(Debug, Clone)]
pub struct ActiveStream {
    pub turn_id: u64,
    pub conversation_id: String,
    pub message_id: String,
    pub started_at: Instant,
    pub first_token_at: Option<Instant>,
    pub total_chars: usize,
}

impl ActiveStream {
    pub fn elapsed_secs(&self) -> f32 {
        self.started_at.elapsed().as_secs_f32()
    }
}

pub type PendingMessageImages = (String, Vec<(String, String)>);

pub struct LoadedConversationOutcome {
    pub had_loading_screen: bool,
    pub pending_images: Vec<PendingMessageImages>,
}

/// Yeni bir kullanıcı turu başlatıldığında WebView2 köprüsüne iletilecek tutarlı bağlam.
#[derive(Debug, Clone)]
pub struct StartedTurn {
    pub turn_id: u64,
    pub is_new_chat: bool,
    pub expected_remote_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedConversation {
    summary: ConversationSummary,
    messages: Vec<PersistedMessage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedMessage {
    id: String,
    role: MessageRole,
    content: String,
    created_at: DateTime<Utc>,
}

pub struct ChatState {
    pub conversations: Vec<Conversation>,
    pub active_conversation_id: String,
    pub search_query: String,
    pub composer_text: String,
    pub composer_attachments: Vec<AttachmentId>,
    pub active_stream: Option<ActiveStream>,
    pub stick_to_bottom: bool,
    pub scroll_to_bottom_requested: bool,
    /// Monotonik artan sohbet yükleme istek kimliği (stale yanıtları sıfır toleransla eler).
    pub next_load_request_id: u64,
    /// Yalnızca geçerli hedef sohbete ait bekleyen yükleme isteği.
    pub active_load: Option<ActiveLoadRequest>,
    /// Monotonik artan prompt/akış tur kimliği.
    pub next_turn_id: u64,
    /// Yanıt hızlıca bitse bile geç gelen başlık (ör. "Samimi Karşılama") eşlemesi için son tur kaydı.
    pub recent_turn_conv: Option<(u64, String)>,
    /// Sol menüde sonsuz kaydırma (lazy loading) ile daha eski sohbetlerin çekilme durumu.
    pub loading_more_conversations: bool,
    /// WebView2 kenar çubuğunda daha eski sohbet kalıp kalmadığı (`false` olunca ek istek atılmaz).
    pub has_more_conversations: bool,
    /// Monotonik artan sayfalama istek kimliği.
    pub load_more_request_id: u64,
    /// Aktif sayfalama isteğinin başlama anı (zaman aşımı koruması).
    pub load_more_started_at: Option<Instant>,
    /// İstek sıklığını sınırlayan son tamamlama anı.
    pub last_load_more_finished_at: Option<Instant>,
}

impl Default for ChatState {
    fn default() -> Self {
        Self::new()
    }
}

impl ChatState {
    pub fn new() -> Self {
        let initial = Conversation::new_empty("Yeni sohbet");
        let active_id = initial.summary.id.clone();
        Self {
            conversations: vec![initial],
            active_conversation_id: active_id,
            search_query: String::new(),
            composer_text: String::new(),
            composer_attachments: Vec::new(),
            active_stream: None,
            stick_to_bottom: true,
            scroll_to_bottom_requested: false,
            next_load_request_id: 0,
            active_load: None,
            next_turn_id: 0,
            recent_turn_conv: None,
            loading_more_conversations: false,
            has_more_conversations: true,
            load_more_request_id: 0,
            load_more_started_at: None,
            last_load_more_finished_at: None,
        }
    }

    pub fn active_conversation(&self) -> &Conversation {
        self.conversations
            .iter()
            .find(|c| c.summary.id == self.active_conversation_id)
            .unwrap_or(&self.conversations[0])
    }

    pub fn active_conversation_mut(&mut self) -> &mut Conversation {
        let idx = self
            .conversations
            .iter()
            .position(|c| c.summary.id == self.active_conversation_id)
            .unwrap_or(0);
        &mut self.conversations[idx]
    }

    fn clear_all_loading_flags(&mut self) {
        for c in &mut self.conversations {
            c.loading_history = false;
        }
    }

    /// Yeni bir sohbet seçildiğinde önceki tüm bekleyen yükleme isteklerini anında geçersiz kılar,
    /// artan `load_request_id` üretir ve önbellekte mesaj yoksa 0 gecikmeyle yükleme durumunu açar.
    /// Dönüş: WebView2'ye gönderilecek `Some((request_id, remote_id))`.
    pub fn begin_select_conversation(&mut self, id: &str) -> Option<(u64, String)> {
        if !self.conversations.iter().any(|c| c.summary.id == id) {
            return None;
        }

        // Önceki bekleyen tüm sohbet yüklemelerini kesin olarak iptal et
        self.next_load_request_id = self.next_load_request_id.wrapping_add(1);
        let req_id = self.next_load_request_id;
        self.active_load = None;
        self.clear_all_loading_flags();

        self.active_conversation_id = id.to_owned();
        self.stick_to_bottom = true;

        let conv = self
            .conversations
            .iter_mut()
            .find(|c| c.summary.id == id)?;
        conv.load_error = None;

        if let Some(remote_id) = conv.summary.remote_id.clone() {
            if conv.messages.is_empty() {
                conv.loading_history = true;
                self.scroll_to_bottom_requested = false;
            } else {
                self.scroll_to_bottom_requested = true;
            }
            self.active_load = Some(ActiveLoadRequest {
                request_id: req_id,
                conversation_id: id.to_owned(),
                remote_id: remote_id.clone(),
                started_at: Instant::now(),
                retry_count: 0,
            });
            Some((req_id, remote_id))
        } else {
            self.scroll_to_bottom_requested = !conv.messages.is_empty();
            None
        }
    }

    /// Yükleme zaman aşımına uğradıysa otomatik olarak en fazla 2 kez yeniden dener;
    /// denemeler tükendiyse siyah ekranda kalmak yerine güvenli kurtarma kartına geçer.
    /// Dönüş: Yeniden gönderilecek `Some((new_request_id, remote_id, force_navigate))`.
    pub fn check_load_timeout(
        &mut self,
        timeout_secs: f32,
        timeout_error_msg: &str,
    ) -> Option<(u64, String, bool)> {
        let timed_out = self
            .active_load
            .as_ref()
            .map(|r| r.started_at.elapsed().as_secs_f32() >= timeout_secs)
            .unwrap_or(false);
        if !timed_out {
            return None;
        }
        self.retry_or_fail_active_load(timeout_error_msg)
    }

    /// WebView2'den `ConversationLoadFailed` geldiğinde yalnızca güncel `request_id` ile
    /// eşleşiyorsa işler; en fazla 2 otomatik yeniden deneme yapar, ardından güvenli hata gösterir.
    pub fn handle_load_failed(
        &mut self,
        request_id: u64,
        remote_id: &str,
        reason: &str,
    ) -> Option<(u64, String, bool)> {
        let matches = self
            .active_load
            .as_ref()
            .map(|r| r.request_id == request_id && r.remote_id == remote_id)
            .unwrap_or(false);
        if !matches {
            return None;
        }
        self.retry_or_fail_active_load(reason)
    }

    fn retry_or_fail_active_load(&mut self, reason: &str) -> Option<(u64, String, bool)> {
        let current = self.active_load.take()?;
        if current.retry_count < 2 {
            self.next_load_request_id = self.next_load_request_id.wrapping_add(1);
            let new_req_id = self.next_load_request_id;
            let next_retry = current.retry_count + 1;
            let force_navigate = next_retry >= 1;
            self.active_load = Some(ActiveLoadRequest {
                request_id: new_req_id,
                conversation_id: current.conversation_id.clone(),
                remote_id: current.remote_id.clone(),
                started_at: Instant::now(),
                retry_count: next_retry,
            });
            if let Some(conv) = self
                .conversations
                .iter_mut()
                .find(|c| c.summary.id == current.conversation_id)
            {
                if conv.messages.is_empty() {
                    conv.loading_history = true;
                }
                conv.load_error = None;
            }
            Some((new_req_id, current.remote_id, force_navigate))
        } else {
            if let Some(conv) = self
                .conversations
                .iter_mut()
                .find(|c| c.summary.id == current.conversation_id)
            {
                conv.loading_history = false;
                if conv.messages.is_empty() {
                    conv.load_error = Some(reason.to_owned());
                }
            }
            None
        }
    }

    /// Kullanıcının "Tekrar Dene" butonuna tıklamasıyla mevcut sohbeti zorla yeniden yükler.
    pub fn manual_retry_active_conversation(&mut self) -> Option<(u64, String)> {
        let id = self.active_conversation_id.clone();
        self.begin_select_conversation(&id)
    }

    pub fn create_new_conversation(&mut self) -> String {
        self.next_load_request_id = self.next_load_request_id.wrapping_add(1);
        self.active_load = None;
        self.clear_all_loading_flags();

        if self.active_conversation().messages.is_empty()
            && self.active_conversation().summary.remote_id.is_none()
        {
            self.active_conversation_mut().load_error = None;
            return self.active_conversation_id.clone();
        }
        let conv = Conversation::new_empty("Yeni sohbet");
        let id = conv.summary.id.clone();
        self.conversations.insert(0, conv);
        self.active_conversation_id = id.clone();
        self.stick_to_bottom = true;
        self.scroll_to_bottom_requested = false;
        id
    }

    /// Sohbet silme işlemini ~240 ms süren yumuşak kaybolma/daralma animasyonuyla başlatır.
    pub fn begin_delete_conversation(&mut self, id: &str) {
        if self
            .active_load
            .as_ref()
            .map(|r| r.conversation_id == id)
            .unwrap_or(false)
        {
            self.active_load = None;
        }

        let alive_count = self
            .conversations
            .iter()
            .filter(|c| c.deleting_progress.is_none())
            .count();

        if alive_count <= 1 {
            if let Some(conv) = self.conversations.iter_mut().find(|c| c.summary.id == id) {
                conv.messages.clear();
                conv.summary.title = "Yeni sohbet".to_owned();
                conv.summary.preview.clear();
                conv.summary.remote_id = None;
                conv.loading_history = false;
                conv.load_error = None;
                conv.deleting_progress = None;
            }
            return;
        }

        if let Some(conv) = self.conversations.iter_mut().find(|c| c.summary.id == id) {
            if conv.deleting_progress.is_none() {
                conv.deleting_progress = Some(0.0);
            }
        }

        if self.active_conversation_id == id {
            if let Some(next_id) = self
                .conversations
                .iter()
                .find(|c| c.summary.id != id && c.deleting_progress.is_none())
                .map(|c| c.summary.id.clone())
            {
                self.active_conversation_id = next_id;
            }
        }
    }

    /// Silinen sohbet satırlarının kapanma animasyonlarını (~240 ms) ilerletir ve bitenleri listeden kaldırır.
    /// Dönüş: `(still_animating, any_removed)`.
    pub fn step_deleting_animations(&mut self, dt: f32, reduce_motion: bool) -> (bool, bool) {
        const DELETE_DURATION_SECS: f32 = 0.24;
        let step = if reduce_motion {
            1.0
        } else {
            dt.clamp(0.0005, 0.05) / DELETE_DURATION_SECS
        };

        let mut any_finished = false;
        let mut still_animating = false;

        for conv in &mut self.conversations {
            if let Some(p) = &mut conv.deleting_progress {
                *p = (*p + step).min(1.0);
                if *p >= 1.0 {
                    any_finished = true;
                } else {
                    still_animating = true;
                }
            }
        }

        let mut any_removed = false;
        if any_finished {
            let before = self.conversations.len();
            self.conversations
                .retain(|c| c.deleting_progress.map(|p| p < 1.0).unwrap_or(true));
            any_removed = self.conversations.len() < before;

            if self.conversations.is_empty() {
                let fresh = Conversation::new_empty("Yeni sohbet");
                self.active_conversation_id = fresh.summary.id.clone();
                self.conversations.push(fresh);
            } else if !self
                .conversations
                .iter()
                .any(|c| c.summary.id == self.active_conversation_id)
            {
                self.active_conversation_id = self.conversations[0].summary.id.clone();
            }
        }

        (still_animating, any_removed)
    }

    pub fn has_deleting_conversations(&self) -> bool {
        self.conversations
            .iter()
            .any(|c| c.deleting_progress.is_some())
    }

    pub fn toggle_pin(&mut self, id: &str) {
        if let Some(conv) = self.conversations.iter_mut().find(|c| c.summary.id == id) {
            conv.summary.pinned = !conv.summary.pinned;
        }
        self.sort_conversations();
    }

    pub fn sort_conversations(&mut self) {
        self.conversations.sort_by(|a, b| {
            b.summary
                .pinned
                .cmp(&a.summary.pinned)
                .then_with(|| b.summary.updated_at.cmp(&a.summary.updated_at))
        });
    }

    /// Yeni sohbetten mesaj gönderildiğinde WebView2'nin `/app` -> `/app/<remote_id>` geçişini
    /// aktif yerel geçici sohbetle birebir birleştirir; sol menüde çift sohbet oluşmasını kesin olarak önler.
    pub fn reconcile_turn_remote(
        &mut self,
        turn_id: u64,
        remote_id: &str,
        title: Option<&str>,
    ) -> bool {
        let clean_remote = remote_id.trim();
        if clean_remote.is_empty() {
            return false;
        }

        // Bu turn_id'ye sahip yerel sohbet kimliğini bul (aktif akış veya yeni bitmiş tur)
        let target_conv_id = if let Some(stream) = &self.active_stream {
            if stream.turn_id == turn_id {
                Some(stream.conversation_id.clone())
            } else {
                None
            }
        } else {
            None
        }
        .or_else(|| {
            self.recent_turn_conv
                .as_ref()
                .filter(|(tid, _)| *tid == turn_id)
                .map(|(_, cid)| cid.clone())
        });

        let Some(local_conv_id) = target_conv_id else {
            return false;
        };

        // Eğer erken gelen bir ConversationsSynced olayı aynı remote_id için boş bir kopya eklediyse,
        // gerçek başlığını ve pin durumunu al ve o kopyayı sil!
        let mut absorbed_title: Option<String> = None;
        let mut absorbed_pinned = false;
        if let Some(dup_idx) = self.conversations.iter().position(|c| {
            c.summary.id != local_conv_id
                && c.summary.remote_id.as_deref() == Some(clean_remote)
        }) {
            let dup = self.conversations.remove(dup_idx);
            if is_meaningful_remote_title(&dup.summary.title) {
                absorbed_title = Some(dup.summary.title);
            }
            absorbed_pinned = dup.summary.pinned;
        }

        let Some(local) = self
            .conversations
            .iter_mut()
            .find(|c| c.summary.id == local_conv_id)
        else {
            return false;
        };

        local.summary.remote_id = Some(clean_remote.to_owned());
        if absorbed_pinned {
            local.summary.pinned = true;
        }

        let best_title = title
            .map(str::trim)
            .filter(|t| is_meaningful_remote_title(t))
            .map(ToOwned::to_owned)
            .or(absorbed_title);

        if let Some(real_title) = best_title {
            local.summary.title = real_title;
        }

        true
    }

    /// Sol menü en aşağıya yaklaştığında eski sohbetler için tekil bir sayfalama isteği başlatır.
    /// Daha eski sohbet kalmadıysa (`has_more_conversations == false`), halihazırda yükleniyorsa
    /// veya 600 ms bekleme süresi dolmadıysa `None` döndürerek gereksiz istekleri engeller.
    pub fn begin_load_more_conversations(&mut self) -> Option<u64> {
        if self.loading_more_conversations || !self.has_more_conversations {
            return None;
        }
        if let Some(last_done) = self.last_load_more_finished_at {
            if last_done.elapsed().as_millis() < 600 {
                return None;
            }
        }
        self.load_more_request_id = self.load_more_request_id.wrapping_add(1);
        self.loading_more_conversations = true;
        self.load_more_started_at = Some(Instant::now());
        Some(self.load_more_request_id)
    }

    /// Sonsuz kaydırma (lazy load) sayfası döndüğünde sohbetleri tekilleştirerek ekler
    /// ve daha eski sohbet kalıp kalmadığını günceller.
    pub fn accept_more_conversations_page(
        &mut self,
        request_id: u64,
        items: Vec<RemoteConversationItem>,
        added_hint: usize,
        has_more: bool,
    ) -> bool {
        if request_id != 0 && request_id != self.load_more_request_id {
            return false;
        }
        self.loading_more_conversations = false;
        self.load_more_started_at = None;
        self.last_load_more_finished_at = Some(Instant::now());

        let newly_merged = self.merge_remote_conversations(items);
        self.has_more_conversations = has_more && (newly_merged > 0 || added_hint > 0);
        newly_merged > 0
    }

    /// Sayfalama isteği zaman aşımına uğrarsa alttaki yükleniyor göstergesini temizce kapatır.
    pub fn check_load_more_timeout(&mut self, timeout_secs: f32) {
        if let Some(started) = self.load_more_started_at {
            if started.elapsed().as_secs_f32() >= timeout_secs {
                self.loading_more_conversations = false;
                self.load_more_started_at = None;
                self.last_load_more_finished_at = Some(Instant::now());
            }
        }
    }

    /// Oturum yenilendiğinde veya çıkış yapıldığında sayfalama durumunu sıfırlar.
    pub fn reset_pagination_state(&mut self) {
        self.loading_more_conversations = false;
        self.has_more_conversations = true;
        self.load_more_started_at = None;
        self.last_load_more_finished_at = None;
    }

    /// Gerçek Google Gemini sohbet listesini (başlık, ID ve sabitlenme durumuyla) sol menüye birleştirir.
    /// Hesap/profil/sistem öğelerini ("Google Hesabı: ...", `@`, geçersiz `remote_id`) kesin olarak reddeder.
    /// Dönüş: Mevcut listeye yeni eklenen benzersiz sohbet sayısı.
    pub fn merge_remote_conversations(&mut self, remote_list: Vec<RemoteConversationItem>) -> usize {
        // Daha önceden bellekte birikmiş olası bozuk sistem/hesap kayıtlarını da temizle
        self.conversations.retain(|c| {
            let valid_id = c
                .summary
                .remote_id
                .as_deref()
                .map(is_valid_remote_conversation_id)
                .unwrap_or(true);
            let bad_title =
                c.summary.remote_id.is_some() && is_disallowed_conversation_title(&c.summary.title);
            valid_id && !bad_title
        });

        let mut added_count = 0usize;
        let base_time = Utc::now();
        for (idx, item) in remote_list.into_iter().take(500).enumerate() {
            if !is_valid_remote_conversation_id(&item.remote_id) {
                continue;
            }
            let title_trimmed = item.title.trim();
            if is_disallowed_conversation_title(title_trimmed) {
                continue;
            }
            let ordered_ts = base_time - chrono::Duration::seconds(idx as i64 * 2);

            if let Some(existing) = self
                .conversations
                .iter_mut()
                .find(|c| c.summary.remote_id.as_deref() == Some(item.remote_id.as_str()))
            {
                if is_meaningful_remote_title(title_trimmed) {
                    existing.summary.title = title_trimmed.to_owned();
                }
                existing.summary.pinned = item.pinned;
                // Sıralamayı Gemini'deki gerçek sırayla tutarlı koru (eski yüklenen sohbetler öne atlamasın)
                existing.summary.updated_at = ordered_ts;
            } else {
                let clean_title = if title_trimmed.is_empty() {
                    "Gemini sohbeti".to_owned()
                } else {
                    title_trimmed.to_owned()
                };
                let mut conv = Conversation::from_remote(item.remote_id, clean_title, item.pinned);
                conv.summary.updated_at = ordered_ts;
                self.conversations.push(conv);
                added_count += 1;
            }
        }
        if self.conversations.is_empty() {
            let fresh = Conversation::new_empty("Yeni sohbet");
            self.active_conversation_id = fresh.summary.id.clone();
            self.conversations.push(fresh);
        } else if !self
            .conversations
            .iter()
            .any(|c| c.summary.id == self.active_conversation_id)
        {
            self.active_conversation_id = self.conversations[0].summary.id.clone();
        }
        self.sort_conversations();
        added_count
    }

    /// Geçmiş bir sohbet yüklendiğinde `request_id` ve `remote_id` değerlerinin şu anki
    /// aktif hedefle birebir eşleştiğini doğrular; eskimiş (stale) veya 0 mesajlı erken
    /// yanıtları kesinlikle reddeder.
    pub fn accept_loaded_conversation(
        &mut self,
        request_id: u64,
        remote_id: &str,
        title: Option<String>,
        turns: Vec<RemoteConversationTurn>,
    ) -> Option<LoadedConversationOutcome> {
        // KURAL: Uzak bir sohbet için 0 mesajlı erken ConversationLoaded olayını ASLA kabul etme!
        if turns.is_empty() {
            return None;
        }

        let req = self.active_load.as_ref()?;
        if req.request_id != request_id || req.remote_id != remote_id {
            return None;
        }
        if self.active_conversation_id != req.conversation_id {
            return None;
        }
        let target_conv_id = req.conversation_id.clone();
        self.active_load = None;

        let idx = self
            .conversations
            .iter()
            .position(|c| c.summary.id == target_conv_id)?;

        let conv = &mut self.conversations[idx];
        let was_loading_screen = conv.should_show_history_loading();
        conv.loading_history = false;
        conv.load_error = None;

        if let Some(t) = title {
            if is_meaningful_remote_title(t.trim())
                && (conv.summary.title == "Gemini sohbeti" || conv.summary.title == "Yeni sohbet")
            {
                conv.summary.title = t.trim().to_owned();
            }
        }

        let mut pending_images = Vec::new();
        conv.messages.clear();
        for turn in turns {
            let role = if turn.is_user {
                MessageRole::User
            } else {
                MessageRole::Assistant
            };
            let msg = ChatMessage::loaded_from_history(role, &turn.markdown);
            if !turn.image_urls.is_empty() {
                pending_images.push((msg.id.clone(), turn.image_urls));
            }
            conv.messages.push(msg);
        }
        self.stick_to_bottom = true;
        self.scroll_to_bottom_requested = true;

        Some(LoadedConversationOutcome {
            had_loading_screen: was_loading_screen,
            pending_images,
        })
    }

    pub fn begin_user_turn(
        &mut self,
        prompt: String,
        attachments: Vec<AttachmentId>,
    ) -> StartedTurn {
        // Aktif geçmiş yükleme varsa iptal et
        self.next_load_request_id = self.next_load_request_id.wrapping_add(1);
        self.active_load = None;
        self.clear_all_loading_flags();

        self.next_turn_id = self.next_turn_id.wrapping_add(1);
        let turn_id = self.next_turn_id;

        let now = Utc::now();
        let conv = self.active_conversation_mut();
        let is_new_chat = conv.summary.remote_id.is_none() && conv.messages.is_empty();
        let expected_remote_id = conv.summary.remote_id.clone();

        if conv.messages.is_empty()
            && (conv.summary.title == "Yeni sohbet" || conv.summary.title == "New chat")
        {
            conv.summary.title = derive_conversation_title(&prompt, attachments.len());
        }
        conv.summary.updated_at = now;
        conv.summary.preview = derive_preview(&prompt, attachments.len());
        conv.loading_history = false;
        conv.load_error = None;

        let user_msg = ChatMessage::user(&prompt, attachments);
        let assistant_msg = ChatMessage::assistant_thinking();
        let assistant_id = assistant_msg.id.clone();
        let conv_id = conv.summary.id.clone();

        conv.messages.push(user_msg);
        conv.messages.push(assistant_msg);

        self.active_stream = Some(ActiveStream {
            turn_id,
            conversation_id: conv_id.clone(),
            message_id: assistant_id,
            started_at: Instant::now(),
            first_token_at: None,
            total_chars: 0,
        });
        self.recent_turn_conv = Some((turn_id, conv_id));
        self.stick_to_bottom = true;
        self.scroll_to_bottom_requested = true;

        StartedTurn {
            turn_id,
            is_new_chat,
            expected_remote_id,
        }
    }

    pub fn apply_stream_snapshot(
        &mut self,
        turn_id: u64,
        snapshot: &str,
    ) -> Option<(String, StreamUpdate)> {
        let (conv_id, msg_id, thinking_ms) = {
            let stream = self.active_stream.as_mut()?;
            if turn_id != 0 && stream.turn_id != turn_id {
                return None;
            }
            let now = Instant::now();
            let thinking_ms = if stream.first_token_at.is_none() && !snapshot.trim().is_empty() {
                stream.first_token_at = Some(now);
                Some(now.duration_since(stream.started_at).as_millis() as u64)
            } else {
                None
            };
            (
                stream.conversation_id.clone(),
                stream.message_id.clone(),
                thinking_ms,
            )
        };

        let update = {
            let msg = self.find_message_mut(&conv_id, &msg_id)?;
            let update = msg.reconcile_snapshot(snapshot);
            if !snapshot.trim().is_empty() {
                msg.status = MessageStatus::Streaming;
            }
            if let Some(ms) = thinking_ms {
                msg.thinking_ms = Some(ms);
            }
            update
        };

        let tps = self.active_stream.as_mut().and_then(|s| {
            s.total_chars += update.added_chars;
            s.first_token_at.map(|ft| {
                let elapsed = ft.elapsed().as_secs_f32().max(0.05);
                (s.total_chars as f32 / 4.0) / elapsed
            })
        });
        if let (Some(tps), Some(msg)) = (tps, self.find_message_mut(&conv_id, &msg_id)) {
            msg.tokens_per_sec = Some(tps);
        }
        Some((msg_id, update))
    }

    pub fn complete_active_stream(
        &mut self,
        turn_id: u64,
        final_markdown: Option<&str>,
    ) -> Option<(String, StreamUpdate)> {
        if let Some(s) = &self.active_stream {
            if turn_id != 0 && s.turn_id != turn_id {
                return None;
            }
        }
        let stream = self.active_stream.take()?;
        let msg = self.find_message_mut(&stream.conversation_id, &stream.message_id)?;
        let update = if let Some(md) = final_markdown {
            msg.reconcile_snapshot(md)
        } else {
            StreamUpdate::default()
        };
        msg.status = MessageStatus::Complete;
        if let Some(conv) = self
            .conversations
            .iter_mut()
            .find(|c| c.summary.id == stream.conversation_id)
        {
            conv.summary.updated_at = Utc::now();
        }
        Some((stream.message_id, update))
    }

    pub fn stop_active_stream(&mut self) {
        if let Some(stream) = self.active_stream.take() {
            if let Some(msg) = self.find_message_mut(&stream.conversation_id, &stream.message_id) {
                msg.status = MessageStatus::Stopped;
                msg.reveal_head = None;
                msg.reveal_velocity = 0.0;
            }
        }
    }

    pub fn fail_active_stream(&mut self, turn_id: u64, reason: String) {
        if let Some(s) = &self.active_stream {
            if turn_id != 0 && s.turn_id != turn_id {
                return;
            }
        }
        if let Some(stream) = self.active_stream.take() {
            if let Some(msg) = self.find_message_mut(&stream.conversation_id, &stream.message_id) {
                msg.status = MessageStatus::Error(reason);
                msg.reveal_head = None;
                msg.reveal_velocity = 0.0;
            }
        }
    }

    pub fn attach_image_to_message(&mut self, message_id: &str, attachment_id: AttachmentId) {
        for conv in &mut self.conversations {
            if let Some(msg) = conv.messages.iter_mut().find(|m| m.id == message_id) {
                msg.attach_image(attachment_id);
                return;
            }
        }
    }

    pub fn find_message_mut(
        &mut self,
        conversation_id: &str,
        message_id: &str,
    ) -> Option<&mut ChatMessage> {
        self.conversations
            .iter_mut()
            .find(|c| c.summary.id == conversation_id)?
            .messages
            .iter_mut()
            .find(|m| m.id == message_id)
    }

    pub fn is_generating(&self) -> bool {
        self.active_stream.is_some()
    }

    pub fn is_thinking(&self) -> bool {
        let Some(stream) = &self.active_stream else {
            return false;
        };
        self.conversations
            .iter()
            .find(|c| c.summary.id == stream.conversation_id)
            .and_then(|c| c.messages.iter().find(|m| m.id == stream.message_id))
            .map(|m| matches!(m.status, MessageStatus::Thinking))
            .unwrap_or(false)
    }

    pub fn is_streaming(&self) -> bool {
        let Some(stream) = &self.active_stream else {
            return false;
        };
        self.conversations
            .iter()
            .find(|c| c.summary.id == stream.conversation_id)
            .and_then(|c| c.messages.iter().find(|m| m.id == stream.message_id))
            .map(|m| matches!(m.status, MessageStatus::Streaming))
            .unwrap_or(false)
    }

    pub fn any_reveal_animating(&self) -> bool {
        self.active_conversation()
            .messages
            .iter()
            .any(|m| m.reveal_head.is_some())
    }

    /// Hem mesaj giriş yaylarını hem de akıcı yanıt belirme (fade-in) animasyonlarını ilerletir.
    pub fn step_message_animations(
        &mut self,
        dt: f32,
        speed_multiplier: f32,
        reduce_motion: bool,
    ) -> bool {
        let mut moving = false;
        let conv = self.active_conversation_mut();
        for msg in &mut conv.messages {
            if msg.entrance.step(dt, reduce_motion) {
                moving = true;
            }
            if msg.step_reveal(dt, speed_multiplier, reduce_motion) {
                moving = true;
            }
        }
        moving
    }

    /// Çıkış yapıldığında veya tüm yerel veriler kalıcı silindiğinde bellek içi tüm sohbetleri sıfırlar.
    pub fn clear_all_conversations(&mut self) {
        self.next_load_request_id = self.next_load_request_id.wrapping_add(1);
        self.active_load = None;
        self.active_stream = None;
        self.recent_turn_conv = None;
        self.search_query.clear();
        self.composer_text.clear();
        self.composer_attachments.clear();

        let fresh = Conversation::new_empty("Yeni sohbet");
        let fresh_id = fresh.summary.id.clone();
        self.conversations = vec![fresh];
        self.active_conversation_id = fresh_id;
        self.stick_to_bottom = true;
        self.scroll_to_bottom_requested = false;
    }

    /// Yerel sohbet önbelleğini Win32 DPAPI (`CryptProtectData`, kullanıcı kapsamlı) ile şifreli
    /// olarak diske kaydeder. Sıfır Disk İzi Modu (`persist_enabled == false`) aktifse mevcut
    /// dosyaları siler ve diske hiçbir şey yazmaz.
    pub fn save_local_history(
        &self,
        encrypted_path: &Path,
        legacy_plaintext_path: &Path,
        persist_enabled: bool,
    ) {
        // Eski düz metin geçmiş dosyasının diskte kalmasına asla izin verme
        let _ = std::fs::remove_file(legacy_plaintext_path);

        if !persist_enabled {
            let _ = std::fs::remove_file(encrypted_path);
            return;
        }

        let persisted: Vec<PersistedConversation> = self
            .conversations
            .iter()
            .filter(|c| {
                let has_data = !c.messages.is_empty() || c.summary.remote_id.is_some();
                let valid_remote = c
                    .summary
                    .remote_id
                    .as_deref()
                    .map(is_valid_remote_conversation_id)
                    .unwrap_or(true);
                let clean_title = !is_disallowed_conversation_title(&c.summary.title)
                    || (c.summary.remote_id.is_none() && !c.messages.is_empty());
                has_data && valid_remote && clean_title
            })
            .take(100)
            .map(|c| PersistedConversation {
                summary: c.summary.clone(),
                messages: c
                    .messages
                    .iter()
                    .map(|m| PersistedMessage {
                        id: m.id.clone(),
                        role: m.role,
                        content: m.raw_content().to_owned(),
                        created_at: m.created_at,
                    })
                    .collect(),
            })
            .collect();

        if let Ok(json) = serde_json::to_string(&persisted) {
            if let Ok(encrypted) = dpapi_encrypt_user_scope(json.as_bytes()) {
                let _ = atomic_write_bytes(encrypted_path, &encrypted);
            }
        }
    }

    /// Şifreli DPAPI geçmiş dosyasını (`conversations.bin`) açıp yükler.
    /// Eski düz metin `conversations.json` varsa sessizce şifreli formata geçirir ve düz metin
    /// dosyayı kalıcı olarak siler. Sıfır Disk İzi Modu aktifse her iki dosyayı da temizler.
    pub fn load_local_history(
        &mut self,
        encrypted_path: &Path,
        legacy_plaintext_path: &Path,
        persist_enabled: bool,
    ) {
        if !persist_enabled {
            let _ = std::fs::remove_file(encrypted_path);
            let _ = std::fs::remove_file(legacy_plaintext_path);
            return;
        }

        let (persisted, migrated_from_legacy) = if encrypted_path.is_file() {
            // Şifreli dosya varsa eski düz metin kalıntısını hemen sil
            let _ = std::fs::remove_file(legacy_plaintext_path);
            let Ok(raw_bytes) = std::fs::read(encrypted_path) else {
                return;
            };
            let Ok(plain_bytes) = dpapi_decrypt_user_scope(&raw_bytes) else {
                return;
            };
            let Ok(items) = serde_json::from_slice::<Vec<PersistedConversation>>(&plain_bytes)
            else {
                return;
            };
            (items, false)
        } else if legacy_plaintext_path.is_file() {
            let Ok(raw_str) = std::fs::read_to_string(legacy_plaintext_path) else {
                return;
            };
            let Ok(items) = serde_json::from_str::<Vec<PersistedConversation>>(&raw_str) else {
                let _ = std::fs::remove_file(legacy_plaintext_path);
                return;
            };
            (items, true)
        } else {
            return;
        };

        if persisted.is_empty() {
            if migrated_from_legacy {
                let _ = std::fs::remove_file(legacy_plaintext_path);
            }
            return;
        }

        let original_count = persisted.len();
        let mut loaded = Vec::with_capacity(persisted.len());
        let mut purged_any = false;

        for item in persisted {
            let invalid_remote = item
                .summary
                .remote_id
                .as_deref()
                .map(|rid| !is_valid_remote_conversation_id(rid))
                .unwrap_or(false);
            let bad_title = is_disallowed_conversation_title(&item.summary.title);
            if invalid_remote || bad_title {
                purged_any = true;
                continue;
            }

            let messages = item
                .messages
                .into_iter()
                .map(|m| {
                    let mut entrance = SpringValue::md3_emphasized(1.0);
                    entrance.snap(1.0);
                    ChatMessage {
                        id: m.id,
                        role: m.role,
                        parser: StreamParser::from_complete(&m.content),
                        attachments: Vec::new(),
                        status: MessageStatus::Complete,
                        created_at: m.created_at,
                        thinking_ms: None,
                        tokens_per_sec: None,
                        entrance,
                        reveal_head: None,
                        reveal_velocity: 0.0,
                    }
                })
                .collect();
            loaded.push(Conversation {
                summary: item.summary,
                messages,
                loading_history: false,
                load_error: None,
                deleting_progress: None,
            });
        }

        self.conversations = loaded;
        self.sort_conversations();
        let fresh = Conversation::new_empty("Yeni sohbet");
        let fresh_id = fresh.summary.id.clone();
        self.conversations.insert(0, fresh);
        self.active_conversation_id = fresh_id;

        if migrated_from_legacy
            || purged_any
            || self.conversations.len().saturating_sub(1) < original_count
        {
            self.save_local_history(encrypted_path, legacy_plaintext_path, true);
        }
    }
}

fn is_meaningful_remote_title(title: &str) -> bool {
    let t = title.trim();
    if t.is_empty() || is_disallowed_conversation_title(t) {
        return false;
    }
    !matches!(
        t.to_ascii_lowercase().as_str(),
        "gemini" | "google gemini" | "yeni sohbet" | "new chat" | "gemini sohbeti"
    )
}

fn derive_conversation_title(prompt: &str, attachment_count: usize) -> String {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return if attachment_count == 1 {
            "Görsel analizi".to_owned()
        } else {
            format!("{attachment_count} görsel analizi")
        };
    }
    let first_line = trimmed.lines().next().unwrap_or(trimmed).trim();
    let mut chars = first_line.chars();
    let truncated: String = chars.by_ref().take(42).collect();
    if chars.next().is_some() {
        format!("{truncated}…")
    } else {
        truncated
    }
}

fn derive_preview(prompt: &str, attachment_count: usize) -> String {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return format!("{attachment_count} ek");
    }
    let compact: String = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = compact.chars();
    let truncated: String = chars.by_ref().take(64).collect();
    if chars.next().is_some() {
        format!("{truncated}…")
    } else {
        truncated
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smooth_reveal_advances_and_settles_cleanly() {
        let mut msg = ChatMessage::assistant_thinking();
        msg.reconcile_snapshot("Merhaba dünya, akıcı yanıt testi çalışıyor.");
        msg.status = MessageStatus::Complete;

        let mut settled = false;
        for _ in 0..300 {
            if !msg.step_reveal(1.0 / 60.0, 1.0, false) {
                settled = true;
                break;
            }
        }
        assert!(settled);
        assert!(msg.reveal_head.is_none());
    }

    #[test]
    fn rapid_conversation_switching_ignores_stale_loads_and_recovers() {
        let mut chat = ChatState::new();
        chat.merge_remote_conversations(vec![
            RemoteConversationItem {
                remote_id: "conv_alpha_01".into(),
                title: "Sohbet A".into(),
                pinned: false,
            },
            RemoteConversationItem {
                remote_id: "conv_bravo_02".into(),
                title: "Sohbet B".into(),
                pinned: false,
            },
            RemoteConversationItem {
                remote_id: "conv_charlie3".into(),
                title: "Sohbet C".into(),
                pinned: false,
            },
        ]);

        // Kullanıcı A -> B -> C arasında hızlıca geçiş yapıyor
        let (req_a, _) = chat.begin_select_conversation("remote:conv_alpha_01").unwrap();
        let (req_b, _) = chat.begin_select_conversation("remote:conv_bravo_02").unwrap();
        let (req_c, _) = chat.begin_select_conversation("remote:conv_charlie3").unwrap();
        assert!(req_a < req_b && req_b < req_c);

        // Sadece en son seçilen C yükleniyor durumunda olmalı, A ve B temizlenmiş olmalı
        assert!(chat.active_conversation().loading_history);
        assert_eq!(chat.active_conversation().summary.id, "remote:conv_charlie3");
        assert!(
            !chat
                .conversations
                .iter()
                .find(|c| c.summary.id == "remote:conv_alpha_01")
                .unwrap()
                .loading_history
        );

        // Eskimiş A ve B yanıtları geç gelirse kesinlikle yoksayılmalı
        let stale_a = chat.accept_loaded_conversation(
            req_a,
            "conv_alpha_01",
            Some("Sohbet A".into()),
            vec![RemoteConversationTurn {
                is_user: true,
                markdown: "A mesajı".into(),
                image_urls: vec![],
            }],
        );
        assert!(stale_a.is_none());
        let stale_b = chat.accept_loaded_conversation(
            req_b,
            "conv_bravo_02",
            Some("Sohbet B".into()),
            vec![RemoteConversationTurn {
                is_user: true,
                markdown: "B mesajı".into(),
                image_urls: vec![],
            }],
        );
        assert!(stale_b.is_none());
        assert!(chat.active_conversation().loading_history);
        assert!(chat.active_conversation().messages.is_empty());

        // Güncel C yanıtı geldiğinde anında kabul edilip yükleme ekranı kapanmalı
        let loaded_c = chat.accept_loaded_conversation(
            req_c,
            "conv_charlie3",
            Some("Sohbet C".into()),
            vec![
                RemoteConversationTurn {
                    is_user: true,
                    markdown: "C sorusu".into(),
                    image_urls: vec![],
                },
                RemoteConversationTurn {
                    is_user: false,
                    markdown: "C yanıtı".into(),
                    image_urls: vec![],
                },
            ],
        );
        assert!(loaded_c.is_some());
        assert!(loaded_c.unwrap().had_loading_screen); // Yükleme ekranından gerçek mesaja geçiş
        assert!(!chat.active_conversation().loading_history);
        assert_eq!(chat.active_conversation().messages.len(), 2);

        // Zaman aşımı / hata kurtarma: 2 otomatik yeniden deneme sonrası güvenli hata kartı
        let (req_retry_0, _) = chat.begin_select_conversation("remote:conv_alpha_01").unwrap();
        let (req_retry_1, rid1, force1) = chat
            .handle_load_failed(req_retry_0, "conv_alpha_01", "Zaman aşımı")
            .expect("İlk deneme otomatik yenilenmeli");
        assert_eq!(rid1, "conv_alpha_01");
        assert!(force1);
        let (req_retry_2, _, _) = chat
            .handle_load_failed(req_retry_1, "conv_alpha_01", "Zaman aşımı")
            .expect("İkinci deneme otomatik yenilenmeli");
        let final_fail = chat.handle_load_failed(req_retry_2, "conv_alpha_01", "Yüklenemedi");
        assert!(final_fail.is_none());
        assert!(!chat.active_conversation().loading_history);
        assert!(chat.active_conversation().load_error.is_some());
    }

    #[test]
    fn new_chat_reconciles_local_and_remote_id_without_duplicates() {
        let mut chat = ChatState::new();
        let started = chat.begin_user_turn("selam".into(), vec![]);
        assert!(started.is_new_chat);
        assert!(started.expected_remote_id.is_none());
        assert_eq!(chat.active_conversation().messages.len(), 2);
        assert_eq!(chat.active_conversation().summary.title, "selam");

        // Yarış senaryosu: Gemini kenar çubuğu senkronu URL birleştirmesinden önce gelir
        chat.merge_remote_conversations(vec![RemoteConversationItem {
            remote_id: "real_987654".into(),
            title: "Samimi Karşılama".into(),
            pinned: false,
        }]);

        // Şimdi WebView2 /app/real_987654 adresine bağlandığını bildirir
        let bound = chat.reconcile_turn_remote(started.turn_id, "real_987654", None);
        assert!(bound);

        // Sol menüde aynı remote_id için çift kopya OLMAMALI, gerçek başlık aktif sohbete taşınmalı
        let count_with_remote = chat
            .conversations
            .iter()
            .filter(|c| c.summary.remote_id.as_deref() == Some("real_987654"))
            .count();
        assert_eq!(count_with_remote, 1);
        assert_eq!(chat.active_conversation().summary.remote_id.as_deref(), Some("real_987654"));
        assert_eq!(chat.active_conversation().summary.title, "Samimi Karşılama");
        assert_eq!(chat.active_conversation().messages.len(), 2);

        // Akış yanıtı eksiksiz aktif sohbete düşmeli
        let snap = chat.apply_stream_snapshot(started.turn_id, "Merhaba! Sana nasıl yardımcı olabilirim?");
        assert!(snap.is_some());
        let done = chat.complete_active_stream(started.turn_id, Some("Merhaba! Sana nasıl yardımcı olabilirim?"));
        assert!(done.is_some());
        assert_eq!(
            chat.active_conversation().messages[1].raw_content(),
            "Merhaba! Sana nasıl yardımcı olabilirim?"
        );
        assert_eq!(chat.active_conversation().messages[1].status, MessageStatus::Complete);
    }

    #[test]
    fn rejects_empty_early_conversation_loaded_and_keeps_loading_screen() {
        let mut chat = ChatState::new();
        chat.merge_remote_conversations(vec![RemoteConversationItem {
            remote_id: "first_conv_01".into(),
            title: "İlk Sohbet".into(),
            pinned: false,
        }]);

        let (req_id, remote_id) = chat
            .begin_select_conversation("remote:first_conv_01")
            .expect("ilk tıklama yükleme isteği başlatmalı");
        assert_eq!(remote_id, "first_conv_01");
        assert!(chat.active_conversation().should_show_history_loading());

        // Boş DOM sırasında erken gelen 0 mesajlı ConversationLoaded kesinlikle reddedilmeli
        let empty_early =
            chat.accept_loaded_conversation(req_id, "first_conv_01", Some("İlk Sohbet".into()), vec![]);
        assert!(empty_early.is_none());
        assert!(chat.active_load.is_some());
        assert!(chat.active_conversation().should_show_history_loading());
        assert!(chat.active_conversation().load_error.is_none());

        // Gerçek mesajlar geldiğinde aynı request_id ile sorunsuz kabul edilmeli
        let real_load = chat.accept_loaded_conversation(
            req_id,
            "first_conv_01",
            Some("İlk Sohbet".into()),
            vec![
                RemoteConversationTurn {
                    is_user: true,
                    markdown: "Merhaba".into(),
                    image_urls: vec![],
                },
                RemoteConversationTurn {
                    is_user: false,
                    markdown: "Selam! Nasıl yardımcı olabilirim?".into(),
                    image_urls: vec![],
                },
            ],
        );
        assert!(real_load.is_some());
        assert!(!chat.active_conversation().should_show_history_loading());
        assert_eq!(chat.active_conversation().messages.len(), 2);
    }

    #[test]
    fn delete_conversation_animates_smoothly_and_removes_on_completion() {
        let mut chat = ChatState::new();
        chat.merge_remote_conversations(vec![
            RemoteConversationItem {
                remote_id: "delete_conv_01".into(),
                title: "Silinecek Sohbet".into(),
                pinned: false,
            },
            RemoteConversationItem {
                remote_id: "keep_conv_0002".into(),
                title: "Kalacak Sohbet".into(),
                pinned: false,
            },
        ]);

        chat.begin_delete_conversation("remote:delete_conv_01");
        assert!(chat.has_deleting_conversations());
        assert!(chat
            .conversations
            .iter()
            .any(|c| c.summary.id == "remote:delete_conv_01"));

        let (anim_mid, removed_mid) = chat.step_deleting_animations(0.10, false);
        assert!(anim_mid);
        assert!(!removed_mid);

        let mut removed = false;
        for _ in 0..30 {
            let (still, did_remove) = chat.step_deleting_animations(1.0 / 60.0, false);
            if did_remove {
                removed = true;
            }
            if !still {
                break;
            }
        }
        assert!(removed);
        assert!(!chat.has_deleting_conversations());
        assert!(!chat
            .conversations
            .iter()
            .any(|c| c.summary.id == "remote:delete_conv_01"));
    }

    #[test]
    fn blocks_google_account_and_system_entries_and_purges_disk_cache() {
        let mut chat = ChatState::new();
        chat.merge_remote_conversations(vec![
            RemoteConversationItem {
                remote_id: "a1b2c3d4e5f6".into(),
                title: "Google Hesabı: Ornek Kullanici (user@example.invalid)".into(),
                pinned: false,
            },
            RemoteConversationItem {
                remote_id: "bad_short".into(),
                title: "Etkinlik".into(),
                pinned: false,
            },
            RemoteConversationItem {
                remote_id: "settings".into(),
                title: "Ayarlar".into(),
                pinned: false,
            },
            RemoteConversationItem {
                remote_id: "short".into(),
                title: "Kısa ID".into(),
                pinned: false,
            },
            RemoteConversationItem {
                remote_id: "c9f8e7d6a5b401".into(),
                title: "Rust ile Masaüstü İstemci".into(),
                pinned: true,
            },
        ]);

        // Yalnızca gerçek geçerli sohbet eklenmeli
        let remote_titles: Vec<&str> = chat
            .conversations
            .iter()
            .filter(|c| c.summary.remote_id.is_some())
            .map(|c| c.summary.title.as_str())
            .collect();
        assert_eq!(remote_titles, vec!["Rust ile Masaüstü İstemci"]);

        // Eski düz metin önbellekte birikmiş bozuk "Google Hesabı: ..." kaydı açılışta temizlenmeli,
        // geçerli kayıt DPAPI şifreli .bin dosyasına göçürülüp eski düz metin .json kalıcı silinmeli
        let run_id = Uuid::new_v4();
        let enc_path = std::env::temp_dir().join(format!("gemini_desktop_enc_{run_id}.bin"));
        let legacy_path = std::env::temp_dir().join(format!("gemini_desktop_legacy_{run_id}.json"));
        let corrupt_cache = vec![
            PersistedConversation {
                summary: ConversationSummary {
                    id: "remote:corrupt_acc_01".into(),
                    remote_id: Some("corrupt_acc_01".into()),
                    title: "Google Hesabı: Test Kullanici (test@example.invalid)".into(),
                    updated_at: Utc::now(),
                    pinned: false,
                    preview: String::new(),
                },
                messages: vec![],
            },
            PersistedConversation {
                summary: ConversationSummary {
                    id: "remote:short".into(),
                    remote_id: Some("short".into()),
                    title: "Geçersiz Kısa ID".into(),
                    updated_at: Utc::now(),
                    pinned: false,
                    preview: String::new(),
                },
                messages: vec![],
            },
            PersistedConversation {
                summary: ConversationSummary {
                    id: "remote:valid_chat_9988".into(),
                    remote_id: Some("valid_chat_9988".into()),
                    title: "Geçerli Sohbet".into(),
                    updated_at: Utc::now(),
                    pinned: false,
                    preview: String::new(),
                },
                messages: vec![],
            },
        ];
        std::fs::write(
            &legacy_path,
            serde_json::to_string_pretty(&corrupt_cache).unwrap(),
        )
        .unwrap();

        let mut loaded_chat = ChatState::new();
        loaded_chat.load_local_history(&enc_path, &legacy_path, true);
        let loaded_titles: Vec<&str> = loaded_chat
            .conversations
            .iter()
            .filter(|c| c.summary.remote_id.is_some())
            .map(|c| c.summary.title.as_str())
            .collect();
        assert_eq!(loaded_titles, vec!["Geçerli Sohbet"]);

        // Eski düz metin .json silinmiş ve şifreli .bin düz metin barındırmadan oluşmuş olmalı
        assert!(!legacy_path.exists(), "Eski düz metin geçmiş dosyası silinmeli");
        assert!(enc_path.is_file(), "DPAPI şifreli geçmiş dosyası oluşturulmalı");
        let raw_cipher = std::fs::read(&enc_path).unwrap();
        assert!(!raw_cipher.windows(b"Google".len()).any(|w| w == b"Google"));
        assert!(
            !raw_cipher
                .windows("Geçerli Sohbet".len())
                .any(|w| w == "Geçerli Sohbet".as_bytes()),
            "Şifreli dosya düz metin sohbet başlığı içermemeli"
        );

        // Şifreli dosyadan yeniden okunabilmeli
        let mut reloaded = ChatState::new();
        reloaded.load_local_history(&enc_path, &legacy_path, true);
        assert!(reloaded
            .conversations
            .iter()
            .any(|c| c.summary.title == "Geçerli Sohbet"));

        // Sıfır Disk İzi Modu (persist_enabled = false) dosyayı silmeli ve yeni dosya yazmamalı
        reloaded.save_local_history(&enc_path, &legacy_path, false);
        assert!(!enc_path.exists());
        assert!(!legacy_path.exists());
    }

    #[test]
    fn infinite_scroll_pagination_deduplicates_20_plus_chats_and_stops_when_exhausted() {
        let mut chat = ChatState::new();

        // İlk yüklemede 22 sohbet geldiğini simüle et
        let initial: Vec<RemoteConversationItem> = (1..=22)
            .map(|i| RemoteConversationItem {
                remote_id: format!("conv_id_{i:06}"),
                title: format!("Sohbet {i}"),
                pinned: i <= 2,
            })
            .collect();
        let added1 = chat.merge_remote_conversations(initial.clone());
        assert_eq!(added1, 22);

        // Sonsuz kaydırma ilk sayfa isteği
        let req1 = chat
            .begin_load_more_conversations()
            .expect("İlk sayfalama isteği başlamalı");
        assert!(chat.loading_more_conversations);
        // Yükleme sürerken ikinci istek atılmamalı
        assert!(chat.begin_load_more_conversations().is_none());

        // İlk 22 sohbet + 12 yeni eski sohbet geldi (toplam 34 benzersiz)
        let mut page2 = initial;
        for i in 23..=34 {
            page2.push(RemoteConversationItem {
                remote_id: format!("conv_id_{i:06}"),
                title: format!("Eski Sohbet {i}"),
                pinned: false,
            });
        }
        let changed = chat.accept_more_conversations_page(req1, page2.clone(), 12, true);
        assert!(changed);
        assert!(!chat.loading_more_conversations);
        assert!(chat.has_more_conversations);
        let remote_count = chat
            .conversations
            .iter()
            .filter(|c| c.summary.remote_id.is_some())
            .count();
        assert_eq!(remote_count, 34, "Tekilleştirme sonrası tam 34 sohbet olmalı");

        // Daha eski sohbet kalmadığında (has_more = false, added = 0) ek istek durmalı
        chat.last_load_more_finished_at = None;
        let req2 = chat.begin_load_more_conversations().unwrap();
        let changed2 = chat.accept_more_conversations_page(req2, page2, 0, false);
        assert!(!changed2);
        assert!(!chat.has_more_conversations);
        chat.last_load_more_finished_at = None;
        assert!(
            chat.begin_load_more_conversations().is_none(),
            "has_more = false iken tekrar tekrar istek atılmamalı"
        );
    }
}
