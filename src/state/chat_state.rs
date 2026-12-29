//! Konuşma, mesaj, geçmiş yükleme ve akıcı (smooth) kelime/cümle belirme durum makinesi.

use crate::backend::session::{
    atomic_write_bytes, is_disallowed_conversation_title, is_valid_remote_conversation_id,
};
use crate::backend::stream_parser::{MarkdownBlock, StreamParser, StreamUpdate};
use crate::backend::webview_bridge::{RemoteConversationItem, RemoteConversationTurn};
use crate::state::attachment::AttachmentId;
use crate::ui::markdown::{blocks_rendered_char_len, blocks_rendered_text};
use crate::utils::perf::{SpringValue, StreamFadeBuffer};
use crate::utils::privacy::{dpapi_decrypt_user_scope, dpapi_encrypt_user_scope};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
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

/// Yerel DPAPI önbelleğindeki sabitlenmemiş eski kayıtların otomatik temizlenme süresi (3 hafta).
pub const LOCAL_CACHE_MAX_AGE_DAYS: i64 = 21;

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
    /// Canlı stream sırasında yeni eklenen parçaların zaman damgalı (~220 ms ease-out) fade-in tamponu.
    /// Eski/tamamlanmış mesajlarda tamamen boştur (0 maliyet, 0 FPS IdleSleep).
    pub stream_fade: StreamFadeBuffer,
    /// Uzun sohbetlerde görünmeyen mesajların layout yükünü azaltmak için ölçülmüş `(sütun_genişliği, yükseklik)`.
    pub cached_layout_height: Option<(f32, f32)>,
}

impl ChatMessage {
    pub fn user(content: &str, attachments: Vec<AttachmentId>) -> Self {
        let mut entrance = SpringValue::md3_emphasized(0.0);
        entrance.set_target(1.0);
        let parser = StreamParser::from_complete(content);
        let mut stream_fade = StreamFadeBuffer::new();
        stream_fade.mark_all_settled(blocks_rendered_char_len(parser.blocks()));
        Self {
            id: Uuid::new_v4().to_string(),
            role: MessageRole::User,
            parser,
            attachments,
            status: MessageStatus::Complete,
            created_at: Utc::now(),
            thinking_ms: None,
            tokens_per_sec: None,
            entrance,
            stream_fade,
            cached_layout_height: None,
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
            stream_fade: StreamFadeBuffer::new(),
            cached_layout_height: None,
        }
    }

    pub fn loaded_from_history(role: MessageRole, content: &str) -> Self {
        let mut entrance = SpringValue::md3_emphasized(1.0);
        entrance.snap(1.0);
        let parser = StreamParser::from_complete(content);
        let mut stream_fade = StreamFadeBuffer::new();
        stream_fade.mark_all_settled(blocks_rendered_char_len(parser.blocks()));
        Self {
            id: Uuid::new_v4().to_string(),
            role,
            parser,
            attachments: Vec::new(),
            status: MessageStatus::Complete,
            created_at: Utc::now(),
            thinking_ms: None,
            tokens_per_sec: None,
            entrance,
            stream_fade,
            cached_layout_height: None,
        }
    }

    pub fn raw_content(&self) -> &str {
        self.parser.raw_text()
    }

    pub fn blocks(&self) -> &[MarkdownBlock] {
        self.parser.blocks()
    }

    #[cfg(test)]
    pub fn reconcile_snapshot(&mut self, markdown: &str) -> StreamUpdate {
        self.reconcile_snapshot_with_fade(markdown, 1.0, false)
    }

    pub fn reconcile_snapshot_with_fade(
        &mut self,
        markdown: &str,
        speed_multiplier: f32,
        reduce_motion: bool,
    ) -> StreamUpdate {
        let prev_len = self.parser.raw_text().len();
        let update = self.parser.reconcile_snapshot(markdown);
        let rendered = blocks_rendered_text(self.parser.blocks());
        self.stream_fade.ingest_rendered_text(
            &rendered,
            Instant::now(),
            speed_multiplier,
            reduce_motion,
        );
        if update.added_chars > 0
            || !update.new_images.is_empty()
            || self.parser.raw_text().len() != prev_len
        {
            self.cached_layout_height = None;
        }
        update
    }

    pub fn attach_image(&mut self, id: AttachmentId) {
        if !self.attachments.contains(&id) {
            self.attachments.push(id);
            self.cached_layout_height = None;
        }
    }

    /// Cümle cümle canlı stream fade-in tamponunu ilerletir (400 ms stall güvenlik boşaltması
    /// dahil). Son cümlenin ~400 ms fade-in'i bittiği an `false` dönerek 0 FPS `IdleSleep` sağlar.
    pub fn step_stream_fade(&mut self, now: Instant, reduce_motion: bool) -> bool {
        if reduce_motion {
            self.stream_fade.clear_and_settle();
            return false;
        }
        if !self.stream_fade.is_active() {
            return false;
        }
        let rendered = blocks_rendered_text(self.parser.blocks());
        self.stream_fade
            .tick(&rendered, now, self.status.is_active(), reduce_motion)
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
    /// Google Gemini kenar çubuğundaki birebir DOM sırası (0'dan başlar);
    /// farklı senkronizasyon turlarında veya yerel önbellekle birleşirken sıranın kaymasını önler.
    #[serde(default)]
    pub remote_order: Option<u32>,
    /// Bu sohbetin yerel DPAPI önbelleğine en son yazıldığı/doğrulandığı zaman damgası.
    #[serde(default)]
    pub cached_at: Option<DateTime<Utc>>,
    /// Kullanıcının bu sohbete en son eriştiği (açtığı veya mesaj gönderdiği) zaman damgası.
    #[serde(default)]
    pub last_accessed_at: Option<DateTime<Utc>>,
}

/// Sabitlenmemiş bir yerel önbellek kaydının 21 günü (3 haftayı) aşıp aşmadığını kontrol eder.
/// Sabitlenmiş sohbetler her zaman korunur; yalnızca yerel disk önbelleğini ilgilendirir.
pub fn is_local_cache_entry_expired(summary: &ConversationSummary, now: DateTime<Utc>) -> bool {
    if summary.pinned {
        return false;
    }
    let freshness = summary
        .last_accessed_at
        .or(summary.cached_at)
        .unwrap_or(summary.updated_at);
    now.signed_duration_since(freshness) > chrono::Duration::days(LOCAL_CACHE_MAX_AGE_DAYS)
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
        let now = Utc::now();
        Self {
            summary: ConversationSummary {
                id: Uuid::new_v4().to_string(),
                remote_id: None,
                title: title.into(),
                updated_at: now,
                pinned: false,
                preview: String::new(),
                remote_order: None,
                cached_at: Some(now),
                last_accessed_at: Some(now),
            },
            messages: Vec::new(),
            loading_history: false,
            load_error: None,
            deleting_progress: None,
        }
    }

    pub fn from_remote(remote_id: String, title: String, pinned: bool) -> Self {
        let now = Utc::now();
        Self {
            summary: ConversationSummary {
                id: format!("remote:{remote_id}"),
                remote_id: Some(remote_id),
                title,
                updated_at: now,
                pinned,
                preview: String::new(),
                remote_order: None,
                cached_at: Some(now),
                last_accessed_at: None,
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

    /// Sohbet ekranda görüntülenmeden hemen önce tembel (lazy) yüklenmiş mesajların
    /// `MarkdownBlock` ağaçlarını hazırlar.
    pub fn ensure_messages_parsed(&mut self) {
        for msg in &mut self.messages {
            msg.parser.ensure_parsed();
            if !msg.status.is_active() && !msg.stream_fade.is_active() {
                msg.stream_fade
                    .mark_all_settled(blocks_rendered_char_len(msg.parser.blocks()));
            }
        }
    }

    /// Etkin olmayan eski bir sohbetin yinelenen `MarkdownBlock` ağaçlarını ve önbellekli
    /// yüksekliklerini bellekten düşürür (ham mesaj metinleri DPAPI önbelleği için korunur).
    pub fn compact_inactive(&mut self) {
        for msg in &mut self.messages {
            if msg.status.is_active() {
                continue;
            }
            msg.parser.compact_inactive();
            msg.stream_fade.mark_all_settled(0);
            msg.cached_layout_height = None;
        }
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
    /// Stale-while-revalidate: arka plandan gelen içerik mevcut yerel önbellekten gerçekten farklıysa `true`.
    pub content_changed: bool,
    pub pending_images: Vec<PendingMessageImages>,
}

/// Yeni bir kullanıcı turu başlatıldığında WebView2 köprüsüne iletilecek tutarlı bağlam.
#[derive(Debug, Clone)]
pub struct StartedTurn {
    pub turn_id: u64,
    pub is_new_chat: bool,
    pub expected_remote_id: Option<String>,
    pub user_msg_id: String,
    pub assistant_msg_id: String,
    /// Yeni mesajın hemen üstündeki son en fazla 4 mesajın kimliği (alttan üste sırayla; yay zincir tepkisi için).
    pub preceding_msg_ids: Vec<String>,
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
    /// Ardışık boş sayfalama yanıtı sayacı (`has_more` erken kapanmasını önler).
    pub consecutive_empty_pages: u8,
    /// Yeni oluşturulan veya az önce mesaj gönderilen sohbetin uzak kimliği + zamanı.
    /// Erken/eskimiş DOM taramalarının yeni aktif sohbeti alt sıraya itmesini engeller.
    pub recently_active_remote: Option<(String, Instant)>,
    /// Silinmekte olan veya silinmesi onaylanan uzak sohbetlerin tombstone tablosu;
    /// arada gelen senkronizasyon veya "Yenile" komutunun silinen sohbeti hortlatmasını engeller.
    pub deleted_remote_tombstones: HashMap<String, Instant>,
    /// Canlı stream fade-in hızı ve hareket azaltma tercihleri (UI ayarlarından senkronlanır).
    pub stream_speed_multiplier: f32,
    pub reduce_motion_flag: bool,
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
            consecutive_empty_pages: 0,
            recently_active_remote: None,
            deleted_remote_tombstones: HashMap::new(),
            stream_speed_multiplier: 1.0,
            reduce_motion_flag: false,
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
        conv.summary.last_accessed_at = Some(Utc::now());
        conv.ensure_messages_parsed();

        let result = if let Some(remote_id) = conv.summary.remote_id.clone() {
            if conv.messages.is_empty() {
                conv.loading_history = true;
                self.scroll_to_bottom_requested = false;
            } else {
                // Stale-while-revalidate: yerel DPAPI önbelleğindeki mesajlar 0 gecikmeyle anında
                // görünür; arka planda WebView2 sessizce taze veriyi denetler.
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
        };
        self.compact_inactive_conversations(3);
        result
    }

    /// Aktif sohbet, akış süren sohbet ve en son erişilen `keep_recent` adet sohbet dışındaki
    /// eski sohbetlerin ayrıştırılmış `MarkdownBlock` ağaçlarını temizleyerek RAM büyümesini sınırlar.
    pub fn compact_inactive_conversations(&mut self, keep_recent: usize) {
        let active_id = self.active_conversation_id.as_str();
        let streaming_id = self
            .active_stream
            .as_ref()
            .map(|s| s.conversation_id.as_str());

        let mut inactive_candidates: Vec<(usize, DateTime<Utc>)> = self
            .conversations
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                c.summary.id != active_id
                    && streaming_id != Some(c.summary.id.as_str())
                    && !c.messages.is_empty()
            })
            .map(|(idx, c)| {
                let ts = c
                    .summary
                    .last_accessed_at
                    .or(c.summary.cached_at)
                    .unwrap_or(c.summary.updated_at);
                (idx, ts)
            })
            .collect();

        if inactive_candidates.len() <= keep_recent {
            return;
        }
        inactive_candidates.sort_by_key(|a| std::cmp::Reverse(a.1));
        for (idx, _) in inactive_candidates.into_iter().skip(keep_recent) {
            self.conversations[idx].compact_inactive();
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
        self.compact_inactive_conversations(3);
        id
    }

    /// Sohbet silme işlemini ~240 ms süren yumuşak kaybolma/daralma animasyonuyla başlatır,
    /// uzak sohbetse hemen tombstone ekleyerek arada gelen senkronizasyon/Yenile ile geri
    /// gelmesini engeller ve WebView2 köprüsüne iletilecek `remote_id`'yi döndürür.
    pub fn begin_delete_conversation(&mut self, id: &str) -> Option<String> {
        if self
            .active_load
            .as_ref()
            .map(|r| r.conversation_id == id)
            .unwrap_or(false)
        {
            self.active_load = None;
        }

        let remote_id_to_delete = self
            .conversations
            .iter()
            .find(|c| c.summary.id == id)
            .and_then(|c| c.summary.remote_id.clone());

        if let Some(ref rid) = remote_id_to_delete {
            self.deleted_remote_tombstones
                .insert(rid.clone(), Instant::now());
            if self
                .recently_active_remote
                .as_ref()
                .map(|(r, _)| r == rid)
                .unwrap_or(false)
            {
                self.recently_active_remote = None;
            }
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
                conv.summary.remote_order = None;
                conv.loading_history = false;
                conv.load_error = None;
                conv.deleting_progress = None;
            }
            return remote_id_to_delete;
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

        remote_id_to_delete
    }

    /// WebView2 DOM silmesi başarıyla doğrulandığında tombstone'u pekiştirir ve kalan kopyaları temizler.
    pub fn confirm_remote_deleted(&mut self, remote_id: &str) {
        self.deleted_remote_tombstones
            .insert(remote_id.to_owned(), Instant::now());
        self.conversations
            .retain(|c| c.summary.remote_id.as_deref() != Some(remote_id));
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

    /// WebView2 DOM silmesi gerçekten başarısız olursa tombstone'u kaldırır ki arayüz gerçek
    /// Gemini durumunu dürüstçe yansıtsın.
    pub fn revert_delete_tombstone(&mut self, remote_id: &str) {
        self.deleted_remote_tombstones.remove(remote_id);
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

    /// Yeni oluşturulan veya az önce mesaj gönderilen sohbeti sabitlenmişlerin hemen altına
    /// (normal sohbetlerin en üstüne) yerleştirir; mevcut üst sırayı kaydırmadan korur.
    pub fn promote_conversation_to_top(&mut self, conv_id: &str) {
        let now = Utc::now();
        let Some(idx) = self.conversations.iter().position(|c| c.summary.id == conv_id) else {
            return;
        };
        let is_pinned = self.conversations[idx].summary.pinned;
        let remote_id_opt = self.conversations[idx].summary.remote_id.clone();

        if !is_pinned {
            for conv in &mut self.conversations {
                if conv.summary.id != conv_id && !conv.summary.pinned {
                    if let Some(ord) = &mut conv.summary.remote_order {
                        *ord = ord.saturating_add(1);
                    }
                }
            }
            self.conversations[idx].summary.remote_order = Some(0);
        }
        self.conversations[idx].summary.updated_at = now;
        self.conversations[idx].summary.cached_at = Some(now);
        self.conversations[idx].summary.last_accessed_at = Some(now);

        if let Some(rid) = remote_id_opt {
            self.recently_active_remote = Some((rid, Instant::now()));
        }
        self.sort_conversations();
    }

    pub fn sort_conversations(&mut self) {
        self.conversations.sort_by(|a, b| {
            // 1. Önce sabitlenmiş sohbetler (Gemini'deki kendi sıralarıyla)
            b.summary
                .pinned
                .cmp(&a.summary.pinned)
                // 2. Gemini'den canlı çekilen kesin sıra numarası (yerel yeni sohbetler en üstte)
                .then_with(|| {
                    let rank = |c: &Conversation| -> u32 {
                        if c.summary.remote_id.is_none() {
                            0
                        } else {
                            c.summary
                                .remote_order
                                .map(|o| o.saturating_add(1))
                                .unwrap_or(u32::MAX)
                        }
                    };
                    rank(a).cmp(&rank(b))
                })
                // 3. Eşitlikte en güncel zaman damgası önde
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

        self.promote_conversation_to_top(&local_conv_id);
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
            if last_done.elapsed().as_millis() < 1100 {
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
        if newly_merged > 0 || added_hint > 0 {
            self.consecutive_empty_pages = 0;
            self.has_more_conversations = has_more;
        } else if !has_more {
            self.consecutive_empty_pages = 0;
            self.has_more_conversations = false;
        } else {
            // Geçici boş sayfa (ör. ağ gecikmesi / ilk hidrasyon kilidi) geldiyse hemen kapatma;
            // en az 2 ardışık boş sayfadan sonra dur.
            self.consecutive_empty_pages = self.consecutive_empty_pages.saturating_add(1);
            if self.consecutive_empty_pages >= 2 {
                self.has_more_conversations = false;
            }
        }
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

    /// Oturum yenilendiğinde, manuel "Yenile" basıldığında veya çıkış yapıldığında sayfalama
    /// ve geçici yerel üst-sıra koruma durumunu sıfırlar ki canlı Gemini DOM sırası birebir yansısın.
    pub fn reset_pagination_state(&mut self) {
        self.loading_more_conversations = false;
        self.has_more_conversations = true;
        self.load_more_started_at = None;
        self.last_load_more_finished_at = None;
        self.consecutive_empty_pages = 0;
        self.recently_active_remote = None;
    }

    /// Kullanıcı yukarı çıkıp tekrar aşağı kaydırdığında veya yeniden dene tıkladığında
    /// kalıcı kilitlenmeyi önlemek için sayfalama kilidini güvenli bekleme süresi sonrası açar.
    pub fn allow_retry_load_more(&mut self) {
        if self.loading_more_conversations {
            return;
        }
        let cooldown_ok = self
            .last_load_more_finished_at
            .map(|t| t.elapsed().as_secs_f32() >= 5.0)
            .unwrap_or(true);
        if cooldown_ok {
            self.has_more_conversations = true;
            self.consecutive_empty_pages = 0;
        }
    }

    /// Gerçek Google Gemini sohbet listesini (başlık, ID ve sabitlenme durumuyla) sol menüye birleştirir.
    /// Hesap/profil/sistem öğelerini ("Google Hesabı: ...", `@`, geçersiz `remote_id`) kesin olarak reddeder.
    /// Gemini DOM'undaki görsel/kronolojik sırayı birebir korur ve yeni oluşturulan/mesaj gönderilen
    /// aktif sohbetin erken DOM senkronizasyonuyla alt sıraya düşmesini engeller.
    /// Dönüş: Mevcut listeye yeni eklenen benzersiz sohbet sayısı.
    pub fn merge_remote_conversations(&mut self, remote_list: Vec<RemoteConversationItem>) -> usize {
        // Uzun süreli oturumlarda 15 dakikadan eski silme tombstone'larını sınırlı tut
        if self.deleted_remote_tombstones.len() > 64 {
            let now_inst = Instant::now();
            self.deleted_remote_tombstones
                .retain(|_, ts| now_inst.saturating_duration_since(*ts).as_secs() < 900);
        }

        // Daha önceden bellekte birikmiş olası bozuk sistem/hesap kayıtlarını ve silinmiş
        // (tombstone) sohbetleri temizle; silinen sohbet asla hortlamaz.
        self.conversations.retain(|c| {
            let valid_id = c
                .summary
                .remote_id
                .as_deref()
                .map(is_valid_remote_conversation_id)
                .unwrap_or(true);
            let bad_title =
                c.summary.remote_id.is_some() && is_disallowed_conversation_title(&c.summary.title);
            let is_tombstoned_and_gone = c.deleting_progress.is_none()
                && c.summary
                    .remote_id
                    .as_deref()
                    .map(|rid| self.deleted_remote_tombstones.contains_key(rid))
                    .unwrap_or(false);
            valid_id && !bad_title && !is_tombstoned_and_gone
        });

        // 1. Gelen canlı listeyi kesin geliş (Gemini DOM) sırasıyla tekilleştir (tombstone'ları ele)
        let mut live_ids = std::collections::HashSet::with_capacity(remote_list.len());
        let mut live_ordered: Vec<RemoteConversationItem> = Vec::with_capacity(remote_list.len());
        for item in remote_list.into_iter().take(1500) {
            if !is_valid_remote_conversation_id(&item.remote_id) {
                continue;
            }
            if self.deleted_remote_tombstones.contains_key(&item.remote_id) {
                continue;
            }
            if is_disallowed_conversation_title(item.title.trim()) {
                continue;
            }
            if live_ids.insert(item.remote_id.clone()) {
                live_ordered.push(item);
            }
        }

        // 2. Yeni oluşturulan veya az önce mesaj atılan aktif sohbeti koru:
        //    WebView2 sol menüsü henüz DOM'a eklemediyse veya 4 sn içindeki erken snapshot eski sırada
        //    geldiyse en üstte (sabitlenenlerin hemen altında) tut; Gemini DOM en üste alınca temizle.
        let active_stream_rid = self.active_stream.as_ref().and_then(|s| {
            self.conversations
                .iter()
                .find(|c| c.summary.id == s.conversation_id)
                .and_then(|c| c.summary.remote_id.clone())
        });
        let recent_rid_info = self
            .recently_active_remote
            .as_ref()
            .filter(|(_, ts)| ts.elapsed().as_secs_f32() < 25.0)
            .map(|(rid, ts)| (rid.clone(), ts.elapsed().as_secs_f32()));
        let protected_rid = active_stream_rid
            .clone()
            .or_else(|| recent_rid_info.as_ref().map(|(rid, _)| rid.clone()));

        let first_live_unpinned_rid = live_ordered
            .iter()
            .find(|item| !item.pinned)
            .map(|item| item.remote_id.as_str());

        if let Some((ref rid, _)) = recent_rid_info {
            if first_live_unpinned_rid == Some(rid.as_str()) {
                // Gemini DOM da yeni sohbeti zaten en üste taşıdı -> yerel koruma artık gereksiz
                self.recently_active_remote = None;
            }
        }

        let protected_is_pinned = protected_rid
            .as_ref()
            .map(|rid| {
                live_ordered
                    .iter()
                    .find(|item| item.remote_id == *rid)
                    .map(|item| item.pinned)
                    .unwrap_or_else(|| {
                        self.conversations
                            .iter()
                            .find(|c| c.summary.remote_id.as_deref() == Some(rid.as_str()))
                            .map(|c| c.summary.pinned)
                            .unwrap_or(false)
                    })
            })
            .unwrap_or(false);
        let protected_is_missing_from_live = !protected_is_pinned
            && protected_rid
                .as_ref()
                .map(|rid| !live_ids.contains(rid))
                .unwrap_or(false);
        let protected_needs_top_pin_grace = !protected_is_pinned
            && protected_rid
                .as_ref()
                .map(|rid| {
                    let is_streaming_this = active_stream_rid.as_deref() == Some(rid.as_str());
                    let very_fresh = recent_rid_info
                        .as_ref()
                        .map(|(r, secs)| r == rid && *secs < 4.5)
                        .unwrap_or(false);
                    (is_streaming_this || very_fresh) && first_live_unpinned_rid != Some(rid.as_str())
                })
                .unwrap_or(false);

        let mut added_count = 0usize;
        let base_time = Utc::now();
        let mut pinned_cursor = 0u32;
        let mut unpinned_cursor = if protected_is_missing_from_live || protected_needs_top_pin_grace
        {
            1u32
        } else {
            0u32
        };

        for item in live_ordered {
            let title_trimmed = item.title.trim();
            let is_protected_override = protected_needs_top_pin_grace
                && !item.pinned
                && protected_rid.as_deref() == Some(item.remote_id.as_str());

            let order_idx = if item.pinned {
                let idx = pinned_cursor;
                pinned_cursor = pinned_cursor.saturating_add(1);
                idx
            } else if is_protected_override {
                0
            } else {
                let idx = unpinned_cursor;
                unpinned_cursor = unpinned_cursor.saturating_add(1);
                idx
            };
            let ordered_ts = base_time - chrono::Duration::seconds(order_idx as i64 * 2);

            if let Some(existing) = self
                .conversations
                .iter_mut()
                .find(|c| c.summary.remote_id.as_deref() == Some(item.remote_id.as_str()))
            {
                if is_meaningful_remote_title(title_trimmed) {
                    existing.summary.title = title_trimmed.to_owned();
                }
                existing.summary.pinned = item.pinned;
                existing.summary.remote_order = Some(order_idx);
                // Sıralamayı Gemini'deki gerçek sırayla tutarlı koru (eski yüklenen sohbetler öne atlamasın)
                existing.summary.updated_at = ordered_ts;
                existing.summary.cached_at = Some(base_time);
            } else {
                let clean_title = if title_trimmed.is_empty() {
                    "Gemini sohbeti".to_owned()
                } else {
                    title_trimmed.to_owned()
                };
                let mut conv = Conversation::from_remote(item.remote_id, clean_title, item.pinned);
                conv.summary.remote_order = Some(order_idx);
                conv.summary.updated_at = ordered_ts;
                conv.summary.cached_at = Some(base_time);
                self.conversations.push(conv);
                added_count += 1;
            }
        }

        // Canlı listede henüz yer almayan kayıtları sırala:
        // - Az önce oluşturulan/mesaj atılan aktif sohbet en üstte (`remote_order = Some(0)`) korunur!
        // - Eski önbellek kayıtları kendi mevcut göreli sıralarıyla canlı listenin ALTINDA tutulur.
        if !live_ids.is_empty() {
            let mut overflow_rank = 100_000u32;
            for conv in &mut self.conversations {
                if let Some(rid) = &conv.summary.remote_id {
                    if !live_ids.contains(rid) {
                        if protected_rid.as_deref() == Some(rid.as_str()) {
                            if !conv.summary.pinned {
                                conv.summary.remote_order = Some(0);
                            }
                        } else {
                            conv.summary.remote_order = Some(overflow_rank);
                            overflow_rank = overflow_rank.saturating_add(1);
                        }
                    }
                }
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
        let now = Utc::now();
        conv.summary.cached_at = Some(now);
        conv.summary.last_accessed_at = Some(now);

        let mut title_changed = false;
        if let Some(t) = title {
            if is_meaningful_remote_title(t.trim())
                && (conv.summary.title == "Gemini sohbeti" || conv.summary.title == "Yeni sohbet")
            {
                conv.summary.title = t.trim().to_owned();
                title_changed = true;
            }
        }

        // Stale-while-revalidate: yerel DPAPI önbelleği zaten birebir güncel ise
        // mesajları sıfırlamadan, kaydırma konumunu zıplatmadan sessizce onayla!
        let matches_cached = !conv.messages.is_empty()
            && conv.messages.len() == turns.len()
            && conv.messages.iter().zip(turns.iter()).all(|(m, t)| {
                let expected_role = if t.is_user {
                    MessageRole::User
                } else {
                    MessageRole::Assistant
                };
                m.role == expected_role && m.raw_content().trim() == t.markdown.trim()
            });

        if matches_cached {
            let mut pending_images = Vec::new();
            for (msg, turn) in conv.messages.iter().zip(turns) {
                if !turn.image_urls.is_empty() && msg.attachments.is_empty() {
                    pending_images.push((msg.id.clone(), turn.image_urls));
                }
            }
            return Some(LoadedConversationOutcome {
                had_loading_screen: was_loading_screen,
                content_changed: title_changed || !pending_images.is_empty(),
                pending_images,
            });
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
        if was_loading_screen || self.stick_to_bottom {
            self.stick_to_bottom = true;
            self.scroll_to_bottom_requested = true;
        }

        Some(LoadedConversationOutcome {
            had_loading_screen: was_loading_screen,
            content_changed: true,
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
        conv.summary.cached_at = Some(now);
        conv.summary.last_accessed_at = Some(now);
        conv.summary.preview = derive_preview(&prompt, attachments.len());
        conv.loading_history = false;
        conv.load_error = None;

        let preceding_msg_ids: Vec<String> = conv
            .messages
            .iter()
            .rev()
            .take(4)
            .map(|m| m.id.clone())
            .collect();

        let user_msg = ChatMessage::user(&prompt, attachments);
        let user_id = user_msg.id.clone();
        let assistant_msg = ChatMessage::assistant_thinking();
        let assistant_id = assistant_msg.id.clone();
        let conv_id = conv.summary.id.clone();

        conv.messages.push(user_msg);
        conv.messages.push(assistant_msg);

        self.active_stream = Some(ActiveStream {
            turn_id,
            conversation_id: conv_id.clone(),
            message_id: assistant_id.clone(),
            started_at: Instant::now(),
            first_token_at: None,
            total_chars: 0,
        });
        self.recent_turn_conv = Some((turn_id, conv_id.clone()));
        self.stick_to_bottom = true;
        self.scroll_to_bottom_requested = true;
        self.promote_conversation_to_top(&conv_id);

        StartedTurn {
            turn_id,
            is_new_chat,
            expected_remote_id,
            user_msg_id: user_id,
            assistant_msg_id: assistant_id,
            preceding_msg_ids,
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

        let speed_mult = self.stream_speed_multiplier;
        let reduce_motion = self.reduce_motion_flag;
        let update = {
            let msg = self.find_message_mut(&conv_id, &msg_id)?;
            let update = msg.reconcile_snapshot_with_fade(snapshot, speed_mult, reduce_motion);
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
        let speed_mult = self.stream_speed_multiplier;
        let reduce_motion = self.reduce_motion_flag;
        let msg = self.find_message_mut(&stream.conversation_id, &stream.message_id)?;
        let update = if let Some(md) = final_markdown {
            msg.reconcile_snapshot_with_fade(md, speed_mult, reduce_motion)
        } else {
            StreamUpdate::default()
        };
        msg.status = MessageStatus::Complete;
        msg.stream_fade.flush_remaining(Instant::now(), reduce_motion);
        let conv_id = stream.conversation_id.clone();
        self.promote_conversation_to_top(&conv_id);
        Some((stream.message_id, update))
    }

    pub fn stop_active_stream(&mut self) {
        if let Some(stream) = self.active_stream.take() {
            if let Some(msg) = self.find_message_mut(&stream.conversation_id, &stream.message_id) {
                msg.status = MessageStatus::Stopped;
                msg.stream_fade.clear_and_settle();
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
                msg.stream_fade.clear_and_settle();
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
            .any(|m| m.stream_fade.is_active())
    }

    /// Hem mesaj giriş yaylarını hem de zaman damgalı canlı stream fade-in tamponlarını ilerletir.
    pub fn step_message_animations(
        &mut self,
        dt: f32,
        speed_multiplier: f32,
        reduce_motion: bool,
    ) -> bool {
        self.stream_speed_multiplier = speed_multiplier;
        self.reduce_motion_flag = reduce_motion;
        let now = Instant::now();
        let mut moving = false;
        let conv = self.active_conversation_mut();
        for msg in &mut conv.messages {
            if msg.entrance.step(dt, reduce_motion) {
                moving = true;
            }
            if msg.step_stream_fade(now, reduce_motion) {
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
        self.recently_active_remote = None;
        self.deleted_remote_tombstones.clear();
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

        let now = Utc::now();
        let persisted: Vec<PersistedConversation> = self
            .conversations
            .iter()
            .filter(|c| {
                let not_deleting = c.deleting_progress.is_none()
                    && !c
                        .summary
                        .remote_id
                        .as_deref()
                        .map(|rid| self.deleted_remote_tombstones.contains_key(rid))
                        .unwrap_or(false);
                let has_data = !c.messages.is_empty() || c.summary.remote_id.is_some();
                let valid_remote = c
                    .summary
                    .remote_id
                    .as_deref()
                    .map(is_valid_remote_conversation_id)
                    .unwrap_or(true);
                let clean_title = !is_disallowed_conversation_title(&c.summary.title)
                    || (c.summary.remote_id.is_none() && !c.messages.is_empty());
                // 21 günden (3 haftadan) eski sabitlenmemiş ve aktif olmayan yerel önbellek kayıtlarını at
                let keep_fresh = c.summary.id == self.active_conversation_id
                    || !is_local_cache_entry_expired(&c.summary, now);
                not_deleting && has_data && valid_remote && clean_title && keep_fresh
            })
            .take(300)
            .map(|c| {
                let mut summary = c.summary.clone();
                if summary.cached_at.is_none() {
                    summary.cached_at = Some(now);
                }
                PersistedConversation {
                    summary,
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
                }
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

        let now = Utc::now();
        let original_count = persisted.len();
        let mut loaded = Vec::with_capacity(persisted.len());
        let mut purged_any = false;

        for mut item in persisted {
            let invalid_remote = item
                .summary
                .remote_id
                .as_deref()
                .map(|rid| !is_valid_remote_conversation_id(rid))
                .unwrap_or(false);
            let bad_title = is_disallowed_conversation_title(&item.summary.title);
            // 21 günden (3 haftadan) eski sabitlenmemiş yerel önbellek kayıtlarını otomatik temizle
            // (Google sunucusuna dokunmaz, yalnızca yerel disk önbelleğini sadeleştirir)
            let expired = is_local_cache_entry_expired(&item.summary, now);
            if invalid_remote || bad_title || expired {
                purged_any = true;
                continue;
            }
            if item.summary.cached_at.is_none() {
                item.summary.cached_at = Some(item.summary.updated_at);
            }

            let messages = item
                .messages
                .into_iter()
                .map(|m| {
                    let mut entrance = SpringValue::md3_emphasized(1.0);
                    entrance.snap(1.0);
                    // Soğuk açılışta 50–300 etkin olmayan sohbetin tüm Markdown AST ağaçlarını
                    // peşin ayrıştırmak yerine ham metni sakla; sohbet açılınca anında ayrıştırılır.
                    let parser = StreamParser::from_raw_lazy(m.content);
                    let mut stream_fade = StreamFadeBuffer::new();
                    stream_fade.mark_all_settled(0);
                    ChatMessage {
                        id: m.id,
                        role: m.role,
                        parser,
                        attachments: Vec::new(),
                        status: MessageStatus::Complete,
                        created_at: m.created_at,
                        thinking_ms: None,
                        tokens_per_sec: None,
                        entrance,
                        stream_fade,
                        cached_layout_height: None,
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
        msg.reconcile_snapshot("Merhaba **dünya**, akıcı `stream` fade-in testi çalışıyor.");
        msg.status = MessageStatus::Complete;
        msg.stream_fade.flush_remaining(Instant::now(), false);
        assert!(
            msg.stream_fade.is_active(),
            "Yeni eklenen stream cümlesi fade-in tamponunda aktif olmalı"
        );

        // Eski/yüklenen geçmiş mesajlarda fade-in tamponu kesinlikle boş olmalı
        let history_msg =
            ChatMessage::loaded_from_history(MessageRole::Assistant, "Geçmiş mesaj metni");
        assert!(
            !history_msg.stream_fade.is_active(),
            "Geçmiş/tamamlanmış mesajlarda stream fade-in çalışmamalı"
        );

        // ~400 ms cümle fade-in süresi (450 ms) dolunca tampon temizlenip 0 FPS IdleSleep'e geçmeli
        let after = Instant::now() + std::time::Duration::from_millis(450);
        assert!(!msg.step_stream_fade(after, false));
        assert!(!msg.stream_fade.is_active());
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
                    remote_order: None,
                    cached_at: Some(Utc::now()),
                    last_accessed_at: None,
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
                    remote_order: None,
                    cached_at: Some(Utc::now()),
                    last_accessed_at: None,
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
                    remote_order: None,
                    cached_at: Some(Utc::now()),
                    last_accessed_at: None,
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

    #[test]
    fn preserves_exact_gemini_order_and_app_titled_chats_with_50_items() {
        let mut chat = ChatState::new();

        // Disk önbelleğinden gelmiş eski bir sohbetin daha yeni bir zaman damgası olsa bile
        // canlı Gemini sırasının önüne atlamamalı
        let mut stale_cached = Conversation::from_remote(
            "stale_cached_9999".into(),
            "Eski Önbellek Sohbeti".into(),
            false,
        );
        stale_cached.summary.updated_at = Utc::now() + chrono::Duration::hours(2);
        chat.conversations.push(stale_cached);

        // 5 sabitlenmiş sohbet + hemen altında "Windowsta Gemini Uygulaması 2" + 44 sohbet = 50 sohbet
        let mut remote_50 = Vec::with_capacity(50);
        for i in 1..=5 {
            remote_50.push(RemoteConversationItem {
                remote_id: format!("pinned_id_{i:06}"),
                title: format!("Sabitli {i}"),
                pinned: true,
            });
        }
        remote_50.push(RemoteConversationItem {
            remote_id: "win_gem_app_0002".into(),
            title: "Windowsta Gemini Uygulaması 2".into(),
            pinned: false,
        });
        for i in 7..=50 {
            remote_50.push(RemoteConversationItem {
                remote_id: format!("recent_id_{i:06}"),
                title: format!("Sohbet {i}"),
                pinned: false,
            });
        }

        let added = chat.merge_remote_conversations(remote_50);
        assert_eq!(added, 50);

        let ordered_remote_titles: Vec<&str> = chat
            .conversations
            .iter()
            .filter(|c| c.summary.remote_id.is_some())
            .map(|c| c.summary.title.as_str())
            .collect();

        assert_eq!(ordered_remote_titles.len(), 51);
        assert_eq!(ordered_remote_titles[0], "Sabitli 1");
        assert_eq!(ordered_remote_titles[4], "Sabitli 5");
        assert_eq!(
            ordered_remote_titles[5], "Windowsta Gemini Uygulaması 2",
            "5 sabitlenmiş sohbetin hemen altında eksiksiz korunmalı"
        );
        assert_eq!(ordered_remote_titles[6], "Sohbet 7");
        assert_eq!(ordered_remote_titles[49], "Sohbet 50");
        assert_eq!(
            ordered_remote_titles[50], "Eski Önbellek Sohbeti",
            "Canlı listede olmayan eski önbellek kaydı canlı 50 sohbetin altına itilmeli"
        );
    }

    #[test]
    fn dpapi_cache_purges_entries_older_than_21_days_and_supports_stale_while_revalidate() {
        let now = Utc::now();
        let old_ts = now - chrono::Duration::days(22);
        let fresh_ts = now - chrono::Duration::days(5);

        let mut chat = ChatState::new();
        // 1. 22 günlük sabitlenmemiş eski sohbet -> yerel önbellekten otomatik temizlenmeli
        let mut expired_chat =
            Conversation::from_remote("expired_old_0001".into(), "22 Günlük Eski".into(), false);
        expired_chat.summary.updated_at = old_ts;
        expired_chat.summary.cached_at = Some(old_ts);
        expired_chat.summary.last_accessed_at = Some(old_ts);
        expired_chat
            .messages
            .push(ChatMessage::loaded_from_history(MessageRole::User, "eski"));

        // 2. 22 günlük AMA SABİTLENMİŞ sohbet -> kesinlikle korunmalı
        let mut old_pinned =
            Conversation::from_remote("pinned_old_00002".into(), "Eski Sabitli".into(), true);
        old_pinned.summary.updated_at = old_ts;
        old_pinned.summary.cached_at = Some(old_ts);
        old_pinned.summary.last_accessed_at = Some(old_ts);

        // 3. 5 günlük taze sohbet (mesajlarıyla önbellekte) -> anında açılıp SWR ile doğrulanmalı
        let mut recent_chat =
            Conversation::from_remote("recent_swr_00003".into(), "Taze Sohbet".into(), false);
        recent_chat.summary.updated_at = fresh_ts;
        recent_chat.summary.cached_at = Some(fresh_ts);
        recent_chat.summary.last_accessed_at = Some(fresh_ts);
        recent_chat.messages.push(ChatMessage::loaded_from_history(
            MessageRole::User,
            "Merhaba",
        ));
        recent_chat.messages.push(ChatMessage::loaded_from_history(
            MessageRole::Assistant,
            "Selam!",
        ));

        chat.conversations.push(expired_chat);
        chat.conversations.push(old_pinned);
        chat.conversations.push(recent_chat);

        let run_id = Uuid::new_v4();
        let enc_path = std::env::temp_dir().join(format!("gemini_swr_21d_{run_id}.bin"));
        let legacy_path = std::env::temp_dir().join(format!("gemini_swr_21d_{run_id}.json"));

        chat.save_local_history(&enc_path, &legacy_path, true);

        let mut reloaded = ChatState::new();
        reloaded.load_local_history(&enc_path, &legacy_path, true);

        let titles: Vec<&str> = reloaded
            .conversations
            .iter()
            .filter(|c| c.summary.remote_id.is_some())
            .map(|c| c.summary.title.as_str())
            .collect();
        assert!(
            !titles.contains(&"22 Günlük Eski"),
            "21 günden eski sabitlenmemiş önbellek otomatik silinmeli"
        );
        assert!(
            titles.contains(&"Eski Sabitli"),
            "Sabitlenmiş sohbetler 21 gün geçse bile yerel önbellekte korunmalı"
        );
        assert!(titles.contains(&"Taze Sohbet"));

        // Stale-while-revalidate: önbellekli sohbete tıklayınca yükleme ekranı açılmadan mesajlar anında görünür
        let (req1, rid1) = reloaded
            .begin_select_conversation("remote:recent_swr_00003")
            .unwrap();
        assert_eq!(rid1, "recent_swr_00003");
        assert!(!reloaded.active_conversation().loading_history);
        assert_eq!(reloaded.active_conversation().messages.len(), 2);

        // Arka plandan birebir aynı veri gelince content_changed == false olmalı (titreme/kayma yok)
        let same_out = reloaded
            .accept_loaded_conversation(
                req1,
                "recent_swr_00003",
                Some("Taze Sohbet".into()),
                vec![
                    RemoteConversationTurn {
                        is_user: true,
                        markdown: "Merhaba".into(),
                        image_urls: vec![],
                    },
                    RemoteConversationTurn {
                        is_user: false,
                        markdown: "Selam!".into(),
                        image_urls: vec![],
                    },
                ],
            )
            .unwrap();
        assert!(!same_out.had_loading_screen);
        assert!(!same_out.content_changed);

        // Yeni bir mesaj eklendiyse fark sessizce güncellenmeli (content_changed == true)
        let (req2, _) = reloaded
            .begin_select_conversation("remote:recent_swr_00003")
            .unwrap();
        let diff_out = reloaded
            .accept_loaded_conversation(
                req2,
                "recent_swr_00003",
                Some("Taze Sohbet".into()),
                vec![
                    RemoteConversationTurn {
                        is_user: true,
                        markdown: "Merhaba".into(),
                        image_urls: vec![],
                    },
                    RemoteConversationTurn {
                        is_user: false,
                        markdown: "Selam! Güncel yanıt.".into(),
                        image_urls: vec![],
                    },
                ],
            )
            .unwrap();
        assert!(diff_out.content_changed);
        assert_eq!(
            reloaded.active_conversation().messages[1].raw_content(),
            "Selam! Güncel yanıt."
        );

        let _ = std::fs::remove_file(&enc_path);
        let _ = std::fs::remove_file(&legacy_path);
    }

    #[test]
    fn pagination_scales_past_100_and_tolerates_single_transient_empty_page() {
        let mut chat = ChatState::new();
        let make_batch = |n: usize| -> Vec<RemoteConversationItem> {
            (1..=n)
                .map(|i| RemoteConversationItem {
                    remote_id: format!("chat_scale_{i:05}"),
                    title: format!("Sohbet {i}"),
                    pinned: i <= 3,
                })
                .collect()
        };

        assert_eq!(chat.merge_remote_conversations(make_batch(50)), 50);

        // Geçici boş bir sayfa (has_more=true) geldiğinde erken kapanmamalı
        let req_transient = chat.begin_load_more_conversations().unwrap();
        chat.accept_more_conversations_page(req_transient, make_batch(50), 0, true);
        assert!(
            chat.has_more_conversations,
            "Tek bir geçici boş sayfada has_more hemen false olmamalı"
        );

        // Kullanıcı aşağı kaydırdıkça 110 sohbete kadar kesintisiz çıkabilmeli
        chat.last_load_more_finished_at = None;
        let req_more = chat.begin_load_more_conversations().unwrap();
        let changed = chat.accept_more_conversations_page(req_more, make_batch(110), 60, true);
        assert!(changed);
        assert!(chat.has_more_conversations);
        let total = chat
            .conversations
            .iter()
            .filter(|c| c.summary.remote_id.is_some())
            .count();
        assert_eq!(total, 110);
    }

    #[test]
    fn newly_created_or_messaged_chat_stays_at_top_below_pinned_across_syncs_and_chunks() {
        let mut chat = ChatState::new();

        // 1. Mevcut 2 sabitlenmiş + 20 normal sohbet yüklenir
        let mut initial = Vec::new();
        for i in 1..=2 {
            initial.push(RemoteConversationItem {
                remote_id: format!("pin_conv_{i:06}"),
                title: format!("Sabitli {i}"),
                pinned: true,
            });
        }
        for i in 1..=20 {
            initial.push(RemoteConversationItem {
                remote_id: format!("old_conv_{i:06}"),
                title: format!("Eski Sohbet {i}"),
                pinned: false,
            });
        }
        assert_eq!(chat.merge_remote_conversations(initial.clone()), 22);

        // 2. Kullanıcı yeni sohbet açıp "Gece Sohbeti" oluşturur ve remote_id bağlanır
        chat.create_new_conversation();
        let started = chat.begin_user_turn("İyi geceler".into(), Vec::new());
        assert!(started.is_new_chat);
        assert!(chat.reconcile_turn_remote(
            started.turn_id,
            "gece_sohbeti_01",
            Some("Gece Sohbeti")
        ));

        let titles_now = |c: &ChatState| -> Vec<String> {
            c.conversations
                .iter()
                .filter(|x| x.summary.remote_id.is_some())
                .map(|x| x.summary.title.clone())
                .collect()
        };
        let t1 = titles_now(&chat);
        assert_eq!(t1[0], "Sabitli 1");
        assert_eq!(t1[1], "Sabitli 2");
        assert_eq!(
            t1[2], "Gece Sohbeti",
            "Yeni oluşturulan sohbet sabitlenmişlerin hemen altında en üstte yer almalı"
        );
        assert_eq!(t1[3], "Eski Sohbet 1");

        // 3. WebView2'den henüz "Gece Sohbeti"ni içermeyen erken bir senkronizasyon gelse bile
        //    "Gece Sohbeti" listenin en altına (100_000) düşürülmemeli!
        chat.merge_remote_conversations(initial.clone());
        let t2 = titles_now(&chat);
        assert_eq!(
            t2[2], "Gece Sohbeti",
            "Erken senkronizasyon taze aktif sohbeti alt sıraya itmemeli"
        );
        assert_eq!(t2[3], "Eski Sohbet 1");

        // 4. Ardından Gemini DOM "Gece Sohbeti"ni en üstte döndürüp alta yeni chunk (21..30) ekleyince
        //    üst sıra bozulmadan yeni chunk alta eklenmeli
        let mut with_new_and_chunk = vec![
            RemoteConversationItem {
                remote_id: "pin_conv_000001".into(),
                title: "Sabitli 1".into(),
                pinned: true,
            },
            RemoteConversationItem {
                remote_id: "pin_conv_000002".into(),
                title: "Sabitli 2".into(),
                pinned: true,
            },
            RemoteConversationItem {
                remote_id: "gece_sohbeti_01".into(),
                title: "Gece Sohbeti".into(),
                pinned: false,
            },
        ];
        for i in 1..=30 {
            with_new_and_chunk.push(RemoteConversationItem {
                remote_id: format!("old_conv_{i:06}"),
                title: format!("Eski Sohbet {i}"),
                pinned: false,
            });
        }
        let req = chat.begin_load_more_conversations().unwrap();
        assert!(chat.accept_more_conversations_page(req, with_new_and_chunk, 10, true));
        let t3 = titles_now(&chat);
        assert_eq!(t3[0], "Sabitli 1");
        assert_eq!(t3[1], "Sabitli 2");
        assert_eq!(t3[2], "Gece Sohbeti");
        assert_eq!(t3[3], "Eski Sohbet 1");
        assert_eq!(t3[32], "Eski Sohbet 30");

        // 5. Eski bir sohbete ("Eski Sohbet 15") yeni mesaj gönderilince anında en üste terfi etmeli
        chat.begin_select_conversation("remote:old_conv_000015");
        let _ = chat.begin_user_turn("Devam edelim".into(), Vec::new());
        let t4 = titles_now(&chat);
        assert_eq!(t4[0], "Sabitli 1");
        assert_eq!(t4[1], "Sabitli 2");
        assert_eq!(
            t4[2], "Eski Sohbet 15",
            "Mesaj gönderilen mevcut sohbet sabitlenmişlerin hemen altına (en üste) taşınmalı"
        );
        assert_eq!(t4[3], "Gece Sohbeti");
    }

    #[test]
    fn deleted_conversation_tombstone_blocks_refresh_resurrection_until_reverted() {
        let mut chat = ChatState::new();
        let initial = vec![
            RemoteConversationItem {
                remote_id: "keep_chat_0001".into(),
                title: "Kalacak Sohbet".into(),
                pinned: false,
            },
            RemoteConversationItem {
                remote_id: "ghost_chat_002".into(),
                title: "Silinecek Sohbet".into(),
                pinned: false,
            },
        ];
        assert_eq!(chat.merge_remote_conversations(initial.clone()), 2);

        // Kullanıcı "Sil" dediğinde remote_id döner ve tombstone anında aktif olur
        let rid = chat.begin_delete_conversation("remote:ghost_chat_002");
        assert_eq!(rid.as_deref(), Some("ghost_chat_002"));
        assert!(chat.deleted_remote_tombstones.contains_key("ghost_chat_002"));

        // Kapanma animasyonu (~240 ms, kare başı max 50 ms) tamamlanınca listeden çıkar
        let mut removed = false;
        for _ in 0..8 {
            let (anim, did_remove) = chat.step_deleting_animations(0.05, false);
            if did_remove {
                removed = true;
            }
            if !anim {
                break;
            }
        }
        assert!(removed);
        assert!(!chat
            .conversations
            .iter()
            .any(|c| c.summary.remote_id.as_deref() == Some("ghost_chat_002")));

        // Hemen ardından "Yenile" / SyncAll eski listeyle dönse bile silinen sohbet hortlamamalı!
        let added = chat.merge_remote_conversations(initial.clone());
        assert_eq!(added, 0);
        assert!(
            !chat
                .conversations
                .iter()
                .any(|c| c.summary.remote_id.as_deref() == Some("ghost_chat_002")),
            "Tombstone aktifken Yenile komutu silinen sohbeti geri getirememeli"
        );

        // DOM silme başarısız olursa tombstone kaldırılır ve bir sonraki senkronizasyon dürüstçe geri ekler
        chat.revert_delete_tombstone("ghost_chat_002");
        let restored = chat.merge_remote_conversations(initial);
        assert_eq!(restored, 1);
        assert!(chat
            .conversations
            .iter()
            .any(|c| c.summary.remote_id.as_deref() == Some("ghost_chat_002")));
    }

    #[test]
    fn live_dom_refresh_repositions_previously_lower_chats_to_exact_top_order() {
        let mut chat = ChatState::new();
        let initial = vec![
            RemoteConversationItem {
                remote_id: "pin_alpha_0001".into(),
                title: "Sabitli 1".into(),
                pinned: true,
            },
            RemoteConversationItem {
                remote_id: "pin_beta_00002".into(),
                title: "Sabitli 2".into(),
                pinned: true,
            },
            RemoteConversationItem {
                remote_id: "chat_old_00001".into(),
                title: "Eski 1".into(),
                pinned: false,
            },
            RemoteConversationItem {
                remote_id: "chat_old_00002".into(),
                title: "Eski 2".into(),
                pinned: false,
            },
            RemoteConversationItem {
                remote_id: "chat_old_00003".into(),
                title: "Eski 3".into(),
                pinned: false,
            },
            RemoteConversationItem {
                remote_id: "chat_old_00004".into(),
                title: "Üste Çıkan A".into(),
                pinned: false,
            },
            RemoteConversationItem {
                remote_id: "chat_old_00005".into(),
                title: "Üste Çıkan B".into(),
                pinned: false,
            },
            RemoteConversationItem {
                remote_id: "chat_chunk_006".into(),
                title: "Derin Chunk 6".into(),
                pinned: false,
            },
        ];
        chat.merge_remote_conversations(initial);

        // Kullanıcı manuel "Yenile" yaptığında yerel geçici koruma temizlenir
        chat.promote_conversation_to_top("remote:chat_old_00003");
        chat.reset_pagination_state();

        // Canlı DOM taramasında eskiden alt sırada olan "Üste Çıkan B" ve "Üste Çıkan A" artık en üstte
        let live_top = vec![
            RemoteConversationItem {
                remote_id: "pin_alpha_0001".into(),
                title: "Sabitli 1".into(),
                pinned: true,
            },
            RemoteConversationItem {
                remote_id: "pin_beta_00002".into(),
                title: "Sabitli 2".into(),
                pinned: true,
            },
            RemoteConversationItem {
                remote_id: "chat_old_00005".into(),
                title: "Üste Çıkan B".into(),
                pinned: false,
            },
            RemoteConversationItem {
                remote_id: "chat_old_00004".into(),
                title: "Üste Çıkan A".into(),
                pinned: false,
            },
            RemoteConversationItem {
                remote_id: "chat_old_00001".into(),
                title: "Eski 1".into(),
                pinned: false,
            },
            RemoteConversationItem {
                remote_id: "chat_old_00002".into(),
                title: "Eski 2".into(),
                pinned: false,
            },
            RemoteConversationItem {
                remote_id: "chat_old_00003".into(),
                title: "Eski 3".into(),
                pinned: false,
            },
        ];
        chat.merge_remote_conversations(live_top);

        let ordered_titles: Vec<&str> = chat
            .conversations
            .iter()
            .filter(|c| c.summary.remote_id.is_some())
            .map(|c| c.summary.title.as_str())
            .collect();
        assert_eq!(
            ordered_titles,
            vec![
                "Sabitli 1",
                "Sabitli 2",
                "Üste Çıkan B",
                "Üste Çıkan A",
                "Eski 1",
                "Eski 2",
                "Eski 3",
                "Derin Chunk 6",
            ]
        );
    }

    #[test]
    fn lazy_history_and_inactive_conversation_compaction_bound_parsed_blocks() {
        let mut chat = ChatState::new();
        let mut items = Vec::new();
        for i in 1..=6 {
            items.push(RemoteConversationItem {
                remote_id: format!("compact_chat_{i:04}"),
                title: format!("Sohbet {i}"),
                pinned: false,
            });
        }
        chat.merge_remote_conversations(items);

        // Her sohbete zengin Markdown mesajları yükleyip sırayla gez
        for i in 1..=6 {
            let cid = format!("remote:compact_chat_{i:04}");
            let (req, rid) = chat.begin_select_conversation(&cid).unwrap();
            let _ = chat.accept_loaded_conversation(
                req,
                &rid,
                Some(format!("Sohbet {i}")),
                vec![RemoteConversationTurn {
                    is_user: false,
                    markdown: format!("## Başlık {i}\n\nUzun **kalın** metin ve `kod` bloğu."),
                    image_urls: Vec::new(),
                }],
            );
            // Farklı zaman damgaları için erişim zamanlarını kademelendir
            if let Some(c) = chat.conversations.iter_mut().find(|c| c.summary.id == cid) {
                c.summary.last_accessed_at = Some(Utc::now() - chrono::Duration::minutes(10 - i as i64));
            }
        }

        // Son sohbete geçildiğinde yalnızca aktif + en son 3 sohbet ayrıştırılmış kalmalı,
        // en eski sohbetlerin AST blokları sıkıştırılmış ama ham metinleri korunmuş olmalı
        chat.compact_inactive_conversations(3);
        let c1 = chat
            .conversations
            .iter()
            .find(|c| c.summary.id == "remote:compact_chat_0001")
            .unwrap();
        assert!(!c1.messages[0].parser.has_parsed_blocks());
        assert!(c1.messages[0].raw_content().contains("Başlık 1"));

        // Sıkıştırılmış sohbet tekrar seçildiğinde blokları anında yeniden ayrıştırılmalı
        let _ = chat.begin_select_conversation("remote:compact_chat_0001");
        let c1_after = chat
            .conversations
            .iter()
            .find(|c| c.summary.id == "remote:compact_chat_0001")
            .unwrap();
        assert!(c1_after.messages[0].parser.has_parsed_blocks());
        assert!(!c1_after.messages[0].stream_fade.is_active());
    }
}
