//! Privacy & sensitive-data sanitization utilities.
//!
//! Ensures session cookies, bearer/OAuth tokens, Google API keys, inline base64
//! media payloads, and personal OS filesystem paths are never leaked to logs,
//! crash dumps, or console output.

use regex::Regex;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::EnvFilter;

/// Hassas dizgeler (çerezler, kimlik/oturum token'ları, Cookie başlıkları) için opak sarmalayıcı.
/// - `Debug` ve `Display` çıktıları daima `[REDACTED]` yazar.
/// - `Serialize` / `Deserialize` bilinçli olarak uygulanmaz (diske serileştirilmesi derleme zamanında imkansızdır).
/// - Bellekten düşerken (`Drop`) tüm dahili baytları `write_volatile` ile sıfırlar (RAM zeroization).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SensitiveString(String);

impl SensitiveString {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl Drop for SensitiveString {
    fn drop(&mut self) {
        // SAFETY: `as_bytes_mut()` üzerinden dahili tamponun geçerli tüm baytları sıfırlanır
        // ve ardından `clear()` çağrıldığı için UTF-8 geçerliliği korunur.
        unsafe {
            let bytes = self.0.as_bytes_mut();
            for b in bytes.iter_mut() {
                std::ptr::write_volatile(b, 0);
            }
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
        self.0.clear();
    }
}

impl fmt::Debug for SensitiveString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for SensitiveString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

struct ScrubPatterns {
    bearer_auth: Regex,
    cookie_header: Regex,
    google_cookie_pair: Regex,
    google_api_key: Regex,
    oauth_token: Regex,
    jwt_token: Regex,
    query_secret: Regex,
    data_uri_base64: Regex,
    email_address: Regex,
    google_account_label: Regex,
    windows_user_path: Regex,
    unix_user_path: Regex,
}

fn patterns() -> &'static ScrubPatterns {
    static PATTERNS: OnceLock<ScrubPatterns> = OnceLock::new();
    PATTERNS.get_or_init(|| ScrubPatterns {
        bearer_auth: Regex::new(
            r"(?i)\b(Authorization\s*:\s*(?:Bearer|Basic|SAPISIDHASH|SAPISID1PHASH|SAPISID3PHASH)\s+)[^\s,;]+"
        )
        .expect("valid bearer regex"),
        cookie_header: Regex::new(r"(?i)\b((?:Set-)?Cookie\s*:\s*)[^\r\n]+")
            .expect("valid cookie header regex"),
        google_cookie_pair: Regex::new(
            r"(?i)\b((?:__Secure-[13]PSID(?:TS|CC|RTS)?|__Secure-ENID|SID|HSID|SSID|APISID|SAPISID|SIDCC|NID|AEC|SOCS|OSID)=)[^;\s\r\n&]+"
        )
        .expect("valid google cookie regex"),
        google_api_key: Regex::new(r"\bAIza[0-9A-Za-z_\-]{20,}\b")
            .expect("valid google api key regex"),
        oauth_token: Regex::new(r"\bya29\.[0-9A-Za-z_\-\.]{16,}\b")
            .expect("valid oauth token regex"),
        jwt_token: Regex::new(r"\beyJ[0-9A-Za-z_\-]{8,}\.eyJ[0-9A-Za-z_\-]{8,}\.[0-9A-Za-z_\-]{8,}\b")
            .expect("valid jwt regex"),
        query_secret: Regex::new(
            r"(?i)([?&](?:key|token|auth|access_token|id_token|at|snlm0e|session|cookie|sid)=)[^&\s#]+"
        )
        .expect("valid query secret regex"),
        data_uri_base64: Regex::new(r"(data:[a-zA-Z0-9.+/-]+;base64,)[A-Za-z0-9+/=]{24,}")
            .expect("valid data uri regex"),
        email_address: Regex::new(r"\b[A-Za-z0-9._%+\-]+@[A-Za-z0-9.\-]+\.[A-Za-z]{2,}\b")
            .expect("valid email regex"),
        google_account_label: Regex::new(r"(?i)(Google\s+(?:Hesab[ıi]|Account)\s*:\s*)[^\r\n]+")
            .expect("valid google account label regex"),
        windows_user_path: Regex::new(r"(?i)[A-Z]:\\Users\\[^\\/:*?\x22<>|\r\n]+")
            .expect("valid windows user path regex"),
        unix_user_path: Regex::new(r"/(?:Users|home)/[^/\s\r\n:]+")
            .expect("valid unix user path regex"),
    })
}

/// Scrubs tokens, cookies, API keys, JWTs, inline base64 payloads, emails,
/// Google account labels, and personal user profile paths from any diagnostic
/// or error message.
pub fn scrub(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let p = patterns();
    let s = p.bearer_auth.replace_all(input, "${1}[REDACTED]");
    let s = p.cookie_header.replace_all(&s, "${1}[REDACTED_COOKIES]");
    let s = p.google_cookie_pair.replace_all(&s, "${1}[REDACTED]");
    let s = p.google_api_key.replace_all(&s, "[REDACTED_API_KEY]");
    let s = p.oauth_token.replace_all(&s, "[REDACTED_OAUTH]");
    let s = p.jwt_token.replace_all(&s, "[REDACTED_JWT]");
    let s = p.query_secret.replace_all(&s, "${1}[REDACTED]");
    let s = p.data_uri_base64.replace_all(&s, "${1}[REDACTED_BASE64]");
    let s = p
        .google_account_label
        .replace_all(&s, "${1}[REDACTED_ACCOUNT]");
    let s = p.email_address.replace_all(&s, "[REDACTED_EMAIL]");
    let s = p.windows_user_path.replace_all(&s, "%USERPROFILE%");
    let s = p.unix_user_path.replace_all(&s, "$HOME");
    s.into_owned()
}

/// Scrubs a URL for safe display/logging by removing query parameters & fragments
/// that might carry temporary signed tokens while preserving host and path.
pub fn scrub_url(raw: &str) -> String {
    if let Ok(mut parsed) = url::Url::parse(raw) {
        if parsed.query().is_some() {
            parsed.set_query(Some("redacted"));
        }
        parsed.set_fragment(None);
        return scrub(parsed.as_str());
    }
    scrub(raw)
}

/// Harici tarayıcıda açılacak bağlantılar için kesin şema doğrulaması (RCE / enjeksiyon koruması).
/// Yalnızca geçerli bir sunucu adına sahip `https://` ve `http://` bağlantılarına izin verir;
/// `file://`, `javascript:`, `data:`, `vbscript:`, `ms-msdt:`, `cmd:`, `powershell:` ve
/// yerel Windows yollarını (`C:\...`, `\\sunucu\...`) kesinlikle reddeder.
pub fn is_safe_external_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 4096 {
        return false;
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return false;
    }
    if trimmed.starts_with("\\\\") || trimmed.starts_with('/') {
        return false;
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return false;
    };
    if !matches!(parsed.scheme(), "https" | "http") {
        return false;
    }
    parsed.host_str().map(|h| !h.trim().is_empty()).unwrap_or(false)
}

/// İndirilen görsel veya dosya adlarını path traversal (`../`, `\`, `:`) ve Windows
/// ayrılmış cihaz adlarına (`CON`, `PRN`, `NUL`, `COM1` vb.) karşı temizler.
pub fn sanitize_filename(raw: &str, fallback: &str) -> String {
    let leaf = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim();

    let mut cleaned = String::with_capacity(leaf.len().min(96));
    for ch in leaf.chars() {
        if cleaned.len() >= 96 {
            break;
        }
        let forbidden = matches!(
            ch,
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\0'
        ) || ch.is_control();
        if !forbidden {
            cleaned.push(ch);
        }
    }

    let cleaned = cleaned.trim_matches(|c| c == '.' || c == ' ').to_owned();
    if cleaned.is_empty() {
        return fallback.to_owned();
    }

    let stem = cleaned.split('.').next().unwrap_or("").to_ascii_uppercase();
    let is_reserved = matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    if is_reserved {
        format!("_{cleaned}")
    } else {
        cleaned
    }
}

/// DPAPI şifreli yerel geçmiş dosyası sihirli başlığı (`GDENC01\0`).
const DPAPI_ENVELOPE_MAGIC: &[u8; 8] = b"GDENC01\0";
/// Uygulamaya özgü DPAPI ek entropisi (yalnızca mevcut Windows kullanıcısına bağlıdır).
const DPAPI_ENTROPY: &[u8] = b"gemini-desktop:dpapi:user-history:v1";

/// Verilen düz metin baytlarını Windows DPAPI (`CryptProtectData`, yalnızca mevcut Windows
/// kullanıcısına bağlı — `CRYPTPROTECT_LOCAL_MACHINE` olmadan) ile şifreleyip zarflar.
pub fn dpapi_encrypt_user_scope(plaintext: &[u8]) -> Result<Vec<u8>, String> {
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::{LocalFree, HLOCAL};
        use windows::Win32::Security::Cryptography::{
            CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
        };

        let in_blob = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(plaintext.len())
                .map_err(|_| "Şifrelenecek veri boyutu çok büyük".to_owned())?,
            pbData: plaintext.as_ptr() as *mut u8,
        };
        let entropy_blob = CRYPT_INTEGER_BLOB {
            cbData: DPAPI_ENTROPY.len() as u32,
            pbData: DPAPI_ENTROPY.as_ptr() as *mut u8,
        };
        let mut out_blob = CRYPT_INTEGER_BLOB::default();

        unsafe {
            CryptProtectData(
                &in_blob,
                PCWSTR::null(),
                Some(&entropy_blob),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out_blob,
            )
            .map_err(|e| format!("DPAPI şifreleme hatası: {}", scrub(&e.to_string())))?;

            let mut envelope =
                Vec::with_capacity(DPAPI_ENVELOPE_MAGIC.len() + out_blob.cbData as usize);
            envelope.extend_from_slice(DPAPI_ENVELOPE_MAGIC);
            if !out_blob.pbData.is_null() && out_blob.cbData > 0 {
                let cipher_slice =
                    std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize);
                envelope.extend_from_slice(cipher_slice);
                let _ = LocalFree(Some(HLOCAL(out_blob.pbData as *mut core::ffi::c_void)));
            }
            Ok(envelope)
        }
    }

    #[cfg(not(windows))]
    {
        let _ = plaintext;
        Err("DPAPI şifreleme yalnızca Windows üzerinde desteklenir".to_owned())
    }
}

/// `dpapi_encrypt_user_scope` ile şifrelenmiş zarfı Windows DPAPI (`CryptUnprotectData`) ile çözer;
/// geçici Win32 belleğini `LocalFree` öncesi `write_volatile` ile sıfırlar.
pub fn dpapi_decrypt_user_scope(envelope: &[u8]) -> Result<Vec<u8>, String> {
    if envelope.len() <= DPAPI_ENVELOPE_MAGIC.len()
        || !envelope.starts_with(DPAPI_ENVELOPE_MAGIC)
    {
        return Err("Geçersiz şifreli dosya başlığı".to_owned());
    }

    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{LocalFree, HLOCAL};
        use windows::Win32::Security::Cryptography::{
            CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
        };

        let cipher = &envelope[DPAPI_ENVELOPE_MAGIC.len()..];
        let in_blob = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(cipher.len())
                .map_err(|_| "Şifreli veri boyutu çok büyük".to_owned())?,
            pbData: cipher.as_ptr() as *mut u8,
        };
        let entropy_blob = CRYPT_INTEGER_BLOB {
            cbData: DPAPI_ENTROPY.len() as u32,
            pbData: DPAPI_ENTROPY.as_ptr() as *mut u8,
        };
        let mut out_blob = CRYPT_INTEGER_BLOB::default();

        unsafe {
            CryptUnprotectData(
                &in_blob,
                None,
                Some(&entropy_blob),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out_blob,
            )
            .map_err(|e| format!("DPAPI çözme hatası: {}", scrub(&e.to_string())))?;

            let mut plaintext = Vec::new();
            if !out_blob.pbData.is_null() && out_blob.cbData > 0 {
                let len = out_blob.cbData as usize;
                let plain_slice = std::slice::from_raw_parts_mut(out_blob.pbData, len);
                plaintext.extend_from_slice(plain_slice);
                // Geçici DPAPI çıktısını serbest bırakmadan önce RAM'den sıfırla
                for b in plain_slice.iter_mut() {
                    std::ptr::write_volatile(b, 0);
                }
                std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
                let _ = LocalFree(Some(HLOCAL(out_blob.pbData as *mut core::ffi::c_void)));
            }
            Ok(plaintext)
        }
    }

    #[cfg(not(windows))]
    {
        let _ = envelope;
        Err("DPAPI çözme yalnızca Windows üzerinde desteklenir".to_owned())
    }
}

/// A writer adapter that scrubs every emitted log buffer before forwarding.
#[derive(Clone)]
struct ScrubbingMakeWriter {
    file: Option<Arc<Mutex<File>>>,
    to_stderr: bool,
}

struct ScrubbingWriter {
    file: Option<Arc<Mutex<File>>>,
    to_stderr: bool,
    buf: Vec<u8>,
}

impl<'a> MakeWriter<'a> for ScrubbingMakeWriter {
    type Writer = ScrubbingWriter;

    fn make_writer(&'a self) -> Self::Writer {
        ScrubbingWriter {
            file: self.file.clone(),
            to_stderr: self.to_stderr,
            buf: Vec::with_capacity(256),
        }
    }
}

impl Write for ScrubbingWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let raw = String::from_utf8_lossy(&self.buf);
        let cleaned = scrub(&raw);
        self.buf.clear();

        if self.to_stderr {
            let mut stderr = io::stderr().lock();
            let _ = stderr.write_all(cleaned.as_bytes());
        }
        if let Some(file_arc) = &self.file {
            if let Ok(mut guard) = file_arc.lock() {
                let _ = guard.write_all(cleaned.as_bytes());
            }
        }
        Ok(())
    }
}

impl Drop for ScrubbingWriter {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

/// Initializes scrubbed tracing diagnostics.
///
/// File logging inside `%LOCALAPPDATA%\gemini-desktop\logs\` is only activated
/// when `GEMINI_DESKTOP_DEBUG` is set, and every emitted record passes through
/// [`scrub`] before leaving process memory.
pub fn init_scrubbed_logging(logs_dir: Option<&Path>) {
    let debug_enabled = std::env::var("GEMINI_DESKTOP_DEBUG")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false);

    let filter = if let Ok(env_filter) = EnvFilter::try_from_default_env() {
        env_filter
    } else if debug_enabled {
        EnvFilter::new("gemini_desktop=debug,warn")
    } else {
        EnvFilter::new("gemini_desktop=warn,error")
    };

    let file = if debug_enabled {
        logs_dir.and_then(|dir| {
            let _ = std::fs::create_dir_all(dir);
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join("gemini-desktop.log"))
                .ok()
                .map(|f| Arc::new(Mutex::new(f)))
        })
    } else {
        None
    };

    let writer = ScrubbingMakeWriter {
        file,
        to_stderr: cfg!(debug_assertions) || debug_enabled,
    };

    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_target(true)
        .with_writer(writer)
        .try_init();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubs_cookies_tokens_and_paths() {
        let raw = r"Cookie: __Secure-1PSID=abcdef123456; SID=xyz987
Authorization: Bearer ya29.a0AfH6SMExampleToken1234567890
Error reading C:\Users\ExampleUser\AppData\Local\gemini-desktop\test.png
Google Hesabı: Ornek Kullanici (person@example.invalid)
Contact: person@example.invalid
URL https://gemini.google.com/img?token=secret123&id=42";
        let cleaned = scrub(raw);
        assert!(!cleaned.contains("abcdef123456"));
        assert!(!cleaned.contains("ya29.a0AfH6SM"));
        assert!(!cleaned.contains("ExampleUser"));
        assert!(!cleaned.contains("person@example.invalid"));
        assert!(!cleaned.contains("Ornek Kullanici"));
        assert!(!cleaned.contains("secret123"));
        assert!(cleaned.contains("%USERPROFILE%"));
        assert!(cleaned.contains("[REDACTED_EMAIL]"));
        assert!(cleaned.contains("[REDACTED_ACCOUNT]"));
        assert!(cleaned.contains("[REDACTED]"));
    }

    #[test]
    fn sensitive_string_redacts_in_display_and_debug() {
        let secret = SensitiveString::new("super-secret-cookie");
        assert_eq!(format!("{secret}"), "[REDACTED]");
        assert_eq!(format!("{secret:?}"), "[REDACTED]");
        assert_eq!(secret.expose(), "super-secret-cookie");
    }

    #[test]
    fn dpapi_encrypts_and_decrypts_user_scoped_payload() {
        let sample = br#"[{"title":"Gizli sohbet","messages":["Merhaba DPAPI"]}]"#;
        let encrypted = dpapi_encrypt_user_scope(sample).expect("DPAPI şifreleme başarılı olmalı");
        assert!(encrypted.starts_with(DPAPI_ENVELOPE_MAGIC));
        assert!(
            !encrypted.windows(sample.len()).any(|w| w == sample),
            "Şifreli çıktı düz metin içermemeli"
        );
        let decrypted = dpapi_decrypt_user_scope(&encrypted).expect("DPAPI çözme başarılı olmalı");
        assert_eq!(decrypted.as_slice(), sample);
        assert!(dpapi_decrypt_user_scope(b"not-valid-envelope").is_err());
    }

    #[test]
    fn rejects_dangerous_url_schemes_and_sanitizes_filenames() {
        assert!(is_safe_external_url("https://gemini.google.com/app"));
        assert!(is_safe_external_url("http://example.com/docs"));

        for dangerous in [
            "file:///C:/Windows/System32/calc.exe",
            "javascript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "vbscript:msgbox(1)",
            "ms-msdt:/id PCWDiagnostic",
            "cmd:/c calc",
            "powershell:-enc AA",
            r"\\evil-server\share\payload.exe",
            r"C:\Windows\System32\cmd.exe",
            "https://example.com/\r\ninjected",
            "",
        ] {
            assert!(
                !is_safe_external_url(dangerous),
                "Tehlikeli bağlantı engellenmeliydi: {dangerous}"
            );
        }

        assert_eq!(sanitize_filename("../../evil.png", "photo.png"), "evil.png");
        assert_eq!(sanitize_filename(r"..\secret\..\img:1.png", "photo.png"), "img1.png");
        assert_eq!(sanitize_filename("CON.png", "photo.png"), "_CON.png");
        assert_eq!(sanitize_filename("...", "photo.png"), "photo.png");
    }
}
