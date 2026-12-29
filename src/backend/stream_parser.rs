//! Real-time streaming response assembler and incremental markdown block parser.
//!
//! Supports both incremental token deltas and DOM snapshot reconciliations with
//! longest-common-prefix merging, extracting inline image references on the fly
//! and chunking finalized markdown blocks to eliminate streaming jitter.

use regex::Regex;
use std::collections::HashSet;
use std::sync::OnceLock;

/// A single structured markdown block rendered natively by `ui/markdown.rs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkdownBlock {
    Heading {
        level: u8,
        text: String,
    },
    Paragraph {
        text: String,
    },
    CodeBlock {
        language: String,
        code: String,
        closed: bool,
    },
    BulletList {
        items: Vec<String>,
    },
    OrderedList {
        items: Vec<(usize, String)>,
    },
    Blockquote {
        text: String,
    },
    Table {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    HorizontalRule,
    ImageRef {
        alt: String,
        url: String,
    },
}

/// Parsed inline formatting runs within paragraphs, headings, lists, and quotes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineSpan {
    Text(String),
    Bold(String),
    Italic(String),
    BoldItalic(String),
    Strikethrough(String),
    Code(String),
    Link { label: String, url: String },
}

/// Output from ingesting a streaming delta or DOM snapshot.
#[derive(Debug, Default)]
pub struct StreamUpdate {
    /// Newly discovered image URLs (with optional alt text) not yet emitted.
    pub new_images: Vec<(String, String)>,
    /// Approximate newly appended character count for throughput estimation.
    pub added_chars: usize,
}

/// Stateful per-turn streaming parser that merges live chunks without flicker.
#[derive(Debug, Clone, Default)]
pub struct StreamParser {
    raw: String,
    blocks: Vec<MarkdownBlock>,
    seen_image_urls: HashSet<String>,
}

impl StreamParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_complete(markdown: &str) -> Self {
        let mut parser = Self::new();
        parser.reconcile_snapshot(markdown);
        parser
    }

    /// Yalnızca ham Markdown metnini saklar; `MarkdownBlock` AST ağacını ve görsel kümesini
    /// sohbet gerçekten ekranda açılana kadar (lazy) ayırmaz. Yüzlerce önbellekli geçmiş sohbette
    /// soğuk açılış RAM kullanımını belirgin biçimde düşürür.
    pub fn from_raw_lazy(raw: String) -> Self {
        let mut normalized = normalize_newlines(&raw);
        normalized.shrink_to_fit();
        Self {
            raw: normalized,
            blocks: Vec::new(),
            seen_image_urls: HashSet::new(),
        }
    }

    /// Sohbet aktif hale geldiğinde henüz ayrıştırılmamış `blocks` ağacını isteğe bağlı olarak üretir.
    pub fn ensure_parsed(&mut self) {
        if self.blocks.is_empty() && !self.raw.trim().is_empty() {
            self.blocks = parse_markdown_blocks(&self.raw);
        }
    }

    /// Etkin olmayan eski sohbetlerde yinelenen `MarkdownBlock` string kopyalarını ve
    /// `seen_image_urls` kümesini bellekten düşürür; ham Markdown metni kayıpsız korunur.
    pub fn compact_inactive(&mut self) {
        if !self.blocks.is_empty() {
            self.blocks = Vec::new();
        }
        if !self.seen_image_urls.is_empty() {
            self.seen_image_urls = HashSet::new();
        }
        self.raw.shrink_to_fit();
    }

    #[cfg(test)]
    pub fn has_parsed_blocks(&self) -> bool {
        !self.blocks.is_empty()
    }

    pub fn raw_text(&self) -> &str {
        &self.raw
    }

    pub fn blocks(&self) -> &[MarkdownBlock] {
        &self.blocks
    }

    /// Appends an incremental text delta (token or small chunk).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn push_delta(&mut self, delta: &str) -> StreamUpdate {
        if delta.is_empty() {
            return StreamUpdate::default();
        }
        self.raw.push_str(delta);
        self.reparse(delta.chars().count())
    }

    /// Reconciles a full DOM-extracted markdown snapshot against the current buffer.
    /// Avoids churn if content is unchanged and calculates net newly arrived chars.
    pub fn reconcile_snapshot(&mut self, snapshot: &str) -> StreamUpdate {
        let normalized = normalize_newlines(snapshot);
        if normalized == self.raw {
            return StreamUpdate::default();
        }

        let prev_chars = self.raw.chars().count();
        let next_chars = normalized.chars().count();
        let added = next_chars.saturating_sub(prev_chars);
        self.raw = normalized;
        self.reparse(added)
    }

    fn reparse(&mut self, added_chars: usize) -> StreamUpdate {
        self.blocks = parse_markdown_blocks(&self.raw);
        let mut new_images = Vec::new();

        for block in &self.blocks {
            if let MarkdownBlock::ImageRef { alt, url } = block {
                if self.seen_image_urls.insert(url.clone()) {
                    new_images.push((alt.clone(), url.clone()));
                }
            }
        }

        // Also detect inline markdown image references embedded inside paragraphs.
        for (alt, url) in extract_markdown_images(&self.raw) {
            if self.seen_image_urls.insert(url.clone()) {
                new_images.push((alt, url));
            }
        }

        StreamUpdate {
            new_images,
            added_chars,
        }
    }
}

fn normalize_newlines(input: &str) -> String {
    if input.contains('\r') {
        input.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        input.to_owned()
    }
}

fn image_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"!\[([^\]]*)\]\(([^)\s]+)\)").expect("valid markdown image regex")
    })
}

pub fn extract_markdown_images(text: &str) -> Vec<(String, String)> {
    image_regex()
        .captures_iter(text)
        .filter_map(|cap| {
            let alt = cap.get(1)?.as_str().trim().to_owned();
            let url = cap.get(2)?.as_str().trim().to_owned();
            if url.is_empty() {
                None
            } else {
                Some((alt, url))
            }
        })
        .collect()
}

/// Parses markdown into structured blocks cleanly, gracefully handling unclosed
/// fenced code blocks during active streaming.
pub fn parse_markdown_blocks(markdown: &str) -> Vec<MarkdownBlock> {
    let mut blocks = Vec::new();
    let lines: Vec<&str> = markdown.lines().collect();
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();

        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // 1. Fenced code block (``` or ~~~)
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            let fence_char = trimmed.chars().next().unwrap_or('`');
            let fence_len = trimmed.chars().take_while(|&c| c == fence_char).count();
            let language = trimmed[fence_len..].trim().to_owned();
            i += 1;

            let mut code_lines = Vec::new();
            let mut closed = false;
            while i < lines.len() {
                let candidate = lines[i].trim();
                let closing_count = candidate.chars().take_while(|&c| c == fence_char).count();
                if closing_count >= fence_len && candidate[closing_count..].trim().is_empty() {
                    closed = true;
                    i += 1;
                    break;
                }
                code_lines.push(lines[i]);
                i += 1;
            }

            blocks.push(MarkdownBlock::CodeBlock {
                language,
                code: code_lines.join("\n"),
                closed,
            });
            continue;
        }

        // 2. Standalone image line: `![alt](url)`
        if let Some(cap) = image_regex().captures(trimmed) {
            if cap.get(0).map(|m| m.as_str()) == Some(trimmed) {
                blocks.push(MarkdownBlock::ImageRef {
                    alt: cap[1].trim().to_owned(),
                    url: cap[2].trim().to_owned(),
                });
                i += 1;
                continue;
            }
        }

        // 3. Horizontal rule
        if is_horizontal_rule(trimmed) {
            blocks.push(MarkdownBlock::HorizontalRule);
            i += 1;
            continue;
        }

        // 4. ATX Headings (# to ######)
        if let Some((level, heading_text)) = parse_heading(trimmed) {
            blocks.push(MarkdownBlock::Heading {
                level,
                text: heading_text.to_owned(),
            });
            i += 1;
            continue;
        }

        // 5. Blockquote
        if trimmed.starts_with('>') {
            let mut quote_lines = Vec::new();
            while i < lines.len() {
                let t = lines[i].trim();
                if let Some(rest) = t.strip_prefix('>') {
                    quote_lines.push(rest.trim_start().to_owned());
                    i += 1;
                } else {
                    break;
                }
            }
            blocks.push(MarkdownBlock::Blockquote {
                text: quote_lines.join("\n"),
            });
            continue;
        }

        // 6. GFM Pipe Table (header row + separator row)
        if trimmed.contains('|') && i + 1 < lines.len() && is_table_separator(lines[i + 1].trim()) {
            let headers = split_table_row(trimmed);
            i += 2;
            let mut rows = Vec::new();
            while i < lines.len() {
                let row_trimmed = lines[i].trim();
                if row_trimmed.is_empty() || !row_trimmed.contains('|') {
                    break;
                }
                rows.push(split_table_row(row_trimmed));
                i += 1;
            }
            blocks.push(MarkdownBlock::Table { headers, rows });
            continue;
        }

        // 7. Unordered Bullet List
        if let Some(first_item) = parse_bullet_item(trimmed) {
            let mut items = vec![first_item.to_owned()];
            i += 1;
            while i < lines.len() {
                let t = lines[i].trim();
                if let Some(next_item) = parse_bullet_item(t) {
                    items.push(next_item.to_owned());
                    i += 1;
                } else if !t.is_empty()
                    && (lines[i].starts_with("  ") || lines[i].starts_with('\t'))
                {
                    if let Some(last) = items.last_mut() {
                        last.push(' ');
                        last.push_str(t);
                    }
                    i += 1;
                } else {
                    break;
                }
            }
            blocks.push(MarkdownBlock::BulletList { items });
            continue;
        }

        // 8. Ordered List
        if let Some((num, first_item)) = parse_ordered_item(trimmed) {
            let mut items = vec![(num, first_item.to_owned())];
            i += 1;
            while i < lines.len() {
                let t = lines[i].trim();
                if let Some((n, next_item)) = parse_ordered_item(t) {
                    items.push((n, next_item.to_owned()));
                    i += 1;
                } else if !t.is_empty()
                    && (lines[i].starts_with("  ") || lines[i].starts_with('\t'))
                {
                    if let Some((_, last)) = items.last_mut() {
                        last.push(' ');
                        last.push_str(t);
                    }
                    i += 1;
                } else {
                    break;
                }
            }
            blocks.push(MarkdownBlock::OrderedList { items });
            continue;
        }

        // 9. Paragraph (collect contiguous plain lines)
        let mut para_lines = vec![line.trim_end()];
        i += 1;
        while i < lines.len() {
            let next_trimmed = lines[i].trim();
            if next_trimmed.is_empty()
                || next_trimmed.starts_with("```")
                || next_trimmed.starts_with("~~~")
                || next_trimmed.starts_with('>')
                || parse_heading(next_trimmed).is_some()
                || parse_bullet_item(next_trimmed).is_some()
                || parse_ordered_item(next_trimmed).is_some()
                || is_horizontal_rule(next_trimmed)
            {
                break;
            }
            if next_trimmed.contains('|')
                && i + 1 < lines.len()
                && is_table_separator(lines[i + 1].trim())
            {
                break;
            }
            para_lines.push(lines[i].trim_end());
            i += 1;
        }

        blocks.push(MarkdownBlock::Paragraph {
            text: para_lines.join("\n"),
        });
    }

    blocks
}

fn parse_heading(trimmed: &str) -> Option<(u8, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) {
        let rest = &trimmed[hashes..];
        if rest.starts_with(' ') || rest.is_empty() {
            return Some((hashes as u8, rest.trim()));
        }
    }
    None
}

fn parse_bullet_item(trimmed: &str) -> Option<&str> {
    for prefix in ["- ", "* ", "+ ", "• "] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            return Some(rest.trim());
        }
    }
    None
}

fn parse_ordered_item(trimmed: &str) -> Option<(usize, &str)> {
    let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 || digits > 4 {
        return None;
    }
    let after = &trimmed[digits..];
    let rest = after.strip_prefix(". ").or_else(|| after.strip_prefix(") "))?;
    let num = trimmed[..digits].parse::<usize>().ok()?;
    Some((num, rest.trim()))
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    if trimmed.len() < 3 {
        return false;
    }
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.len() < 3 {
        return false;
    }
    let first = compact.chars().next().unwrap_or(' ');
    matches!(first, '-' | '*' | '_') && compact.chars().all(|c| c == first)
}

fn is_table_separator(trimmed: &str) -> bool {
    if !trimmed.contains('-') {
        return false;
    }
    let cells = split_table_row(trimmed);
    !cells.is_empty()
        && cells.iter().all(|cell| {
            let c = cell.trim();
            !c.is_empty() && c.chars().all(|ch| matches!(ch, '-' | ':' | ' '))
        })
}

fn split_table_row(row: &str) -> Vec<String> {
    let stripped = row.trim().trim_start_matches('|').trim_end_matches('|');
    stripped
        .split('|')
        .map(|cell| cell.trim().to_owned())
        .collect()
}

/// Parses inline markdown formatting (`**bold**`, `*italic*`, `***both***`,
/// `` `code` ``, `~~strike~~`, `[label](url)`) without panicking on partial
/// unclosed markers during live streaming.
pub fn parse_inline_spans(input: &str) -> Vec<InlineSpan> {
    let mut spans = Vec::new();
    let mut plain = String::new();
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    let flush_plain = |plain: &mut String, spans: &mut Vec<InlineSpan>| {
        if !plain.is_empty() {
            spans.push(InlineSpan::Text(std::mem::take(plain)));
        }
    };

    while i < len {
        // Inline code: `...`
        if bytes[i] == b'`' {
            if let Some(end_rel) = input[i + 1..].find('`') {
                flush_plain(&mut plain, &mut spans);
                let content = &input[i + 1..i + 1 + end_rel];
                spans.push(InlineSpan::Code(content.to_owned()));
                i = i + 2 + end_rel;
                continue;
            }
        }

        // Markdown link: [label](url)
        if bytes[i] == b'[' {
            if let Some(close_bracket_rel) = input[i + 1..].find("](") {
                let label_end = i + 1 + close_bracket_rel;
                let url_start = label_end + 2;
                if let Some(close_paren_rel) = input[url_start..].find(')') {
                    let label = &input[i + 1..label_end];
                    let url = &input[url_start..url_start + close_paren_rel];
                    if !label.is_empty() && !url.is_empty() && !label.contains('\n') {
                        flush_plain(&mut plain, &mut spans);
                        spans.push(InlineSpan::Link {
                            label: label.to_owned(),
                            url: url.to_owned(),
                        });
                        i = url_start + close_paren_rel + 1;
                        continue;
                    }
                }
            }
        }

        // Bold + Italic: ***...***
        if input[i..].starts_with("***") {
            if let Some(end_rel) = input[i + 3..].find("***") {
                if end_rel > 0 {
                    flush_plain(&mut plain, &mut spans);
                    spans.push(InlineSpan::BoldItalic(
                        input[i + 3..i + 3 + end_rel].to_owned(),
                    ));
                    i = i + 6 + end_rel;
                    continue;
                }
            }
        }

        // Bold: **...** or __...__
        if input[i..].starts_with("**") || input[i..].starts_with("__") {
            let delim = &input[i..i + 2];
            if let Some(end_rel) = input[i + 2..].find(delim) {
                if end_rel > 0 {
                    flush_plain(&mut plain, &mut spans);
                    spans.push(InlineSpan::Bold(input[i + 2..i + 2 + end_rel].to_owned()));
                    i = i + 4 + end_rel;
                    continue;
                }
            }
        }

        // Strikethrough: ~~...~~
        if input[i..].starts_with("~~") {
            if let Some(end_rel) = input[i + 2..].find("~~") {
                if end_rel > 0 {
                    flush_plain(&mut plain, &mut spans);
                    spans.push(InlineSpan::Strikethrough(
                        input[i + 2..i + 2 + end_rel].to_owned(),
                    ));
                    i = i + 4 + end_rel;
                    continue;
                }
            }
        }

        // Italic: *...*
        if bytes[i] == b'*' && !input[i..].starts_with("**") {
            if let Some(end_rel) = input[i + 1..].find('*') {
                let candidate = &input[i + 1..i + 1 + end_rel];
                if !candidate.is_empty()
                    && !candidate.starts_with(' ')
                    && !candidate.ends_with(' ')
                    && !candidate.contains('\n')
                {
                    flush_plain(&mut plain, &mut spans);
                    spans.push(InlineSpan::Italic(candidate.to_owned()));
                    i = i + 2 + end_rel;
                    continue;
                }
            }
        }

        // Advance one UTF-8 character safely.
        let ch = input[i..].chars().next().unwrap();
        plain.push(ch);
        i += ch.len_utf8();
    }

    flush_plain(&mut plain, &mut spans);
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_code_and_extracts_images() {
        let mut parser = StreamParser::new();
        let u1 = parser.push_delta("# Hello Gemini\n\nHere is **Rust** `code`:\n```rust\nfn main() {}\n");
        assert!(u1.added_chars > 0);
        assert!(matches!(
            parser.blocks().last(),
            Some(MarkdownBlock::CodeBlock { closed: false, .. })
        ));

        let u2 = parser.push_delta("```\n\n![Sunset](https://lh3.googleusercontent.com/sunset.jpg)");
        assert_eq!(u2.new_images.len(), 1);
        assert_eq!(u2.new_images[0].0, "Sunset");
        assert!(matches!(
            parser.blocks().get(2),
            Some(MarkdownBlock::CodeBlock {
                language,
                closed: true,
                ..
            }) if language == "rust"
        ));
    }

    #[test]
    fn parses_inline_links_and_styles() {
        let spans = parse_inline_spans("Check **bold**, *italic*, `fn()`, and [Gemini](https://gemini.google.com).");
        assert!(spans.iter().any(|s| matches!(s, InlineSpan::Bold(t) if t == "bold")));
        assert!(spans.iter().any(|s| matches!(s, InlineSpan::Italic(t) if t == "italic")));
        assert!(spans.iter().any(|s| matches!(s, InlineSpan::Code(t) if t == "fn()")));
        assert!(spans.iter().any(|s| matches!(s, InlineSpan::Link { label, .. } if label == "Gemini")));
    }
}
