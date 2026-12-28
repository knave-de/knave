//! Safe subset parser for notification body markup (`<b>`, `<i>`, `<u>`, `<a>`) and URL launching.
use knave_ui::{Color, FontStyle, TextSpan};
use std::{
    process::{Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
};

pub(super) const MAX_LINKS: usize = 8;
pub(super) const MAX_URL_BYTES: usize = 2048;
const MAX_OPEN_PROCESSES: usize = 4;

static ACTIVE_OPENERS: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct BodyLink {
    pub label: String,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ParsedBody {
    pub plain: String,
    pub spans: Vec<TextSpan>,
    pub links: Vec<BodyLink>,
    pub has_markup: bool,
}

#[derive(Clone, Debug)]
struct StyleFrame {
    bold: u16,
    italic: u16,
    underline: u16,
    link_url: Option<String>,
    link_label: String,
}

impl StyleFrame {
    fn new() -> Self {
        Self {
            bold: 0,
            italic: 0,
            underline: 0,
            link_url: None,
            link_label: String::new(),
        }
    }

    fn push_span(
        &mut self,
        spans: &mut Vec<TextSpan>,
        plain: &mut String,
        text: &str,
        link_color: Color,
    ) {
        if text.is_empty() {
            return;
        }
        plain.push_str(text);
        if self.link_url.is_some() {
            self.link_label.push_str(text);
        }
        let weight = if self.bold > 0 { 700 } else { 400 };
        let font_style = (self.italic > 0).then_some(FontStyle::Italic);
        // `knave-ui` 0.0.7 `TextSpan` has no underline decoration field, so
        // tint underlined and linked runs to distinguish them inline.
        let color = if self.link_url.is_some() || self.underline > 0 {
            Some(link_color)
        } else {
            None
        };
        if let Some(last) = spans.last_mut()
            && last.weight == weight
            && last.font_style == font_style
            && last.color == color
        {
            last.text.push_str(text);
            return;
        }
        spans.push(TextSpan {
            text: text.to_owned(),
            color,
            weight,
            font_style,
            ..Default::default()
        });
    }
}

/// Parses safe notification body markup, stripping unsupported tags and
/// rejecting unsafe URL schemes. `<script>` and `<style>` blocks are dropped.
pub(super) fn parse(input: &str, link_color: Color) -> ParsedBody {
    let mut style = StyleFrame::new();
    let mut spans = Vec::new();
    let mut plain = String::new();
    let mut links = Vec::new();
    let mut has_markup = false;
    let mut cursor = 0;

    while cursor < input.len() {
        let rest = &input[cursor..];
        let Some(lt_rel) = rest.find('<') else {
            push_plain_with_autolinks(
                rest,
                &mut style,
                &mut spans,
                &mut plain,
                &mut links,
                link_color,
                &mut has_markup,
            );
            break;
        };
        if lt_rel > 0 {
            push_plain_with_autolinks(
                &rest[..lt_rel],
                &mut style,
                &mut spans,
                &mut plain,
                &mut links,
                link_color,
                &mut has_markup,
            );
        }
        let tag_start = cursor + lt_rel;
        let after_lt = &input[tag_start + 1..];
        let Some(tag_end_rel) = find_tag_end(after_lt) else {
            // Unclosed `<`: treat literally.
            style.push_span(&mut spans, &mut plain, "<", link_color);
            cursor = tag_start + 1;
            continue;
        };
        let raw_tag = &after_lt[..tag_end_rel];
        let Some((closing, name, attrs)) = parse_tag(raw_tag) else {
            style.push_span(&mut spans, &mut plain, "<", link_color);
            cursor = tag_start + 1;
            continue;
        };
        cursor = tag_start + 1 + tag_end_rel + 1;
        has_markup = true;

        match (closing, name.as_str()) {
            (false, "b") => style.bold = style.bold.saturating_add(1),
            (true, "b") => style.bold = style.bold.saturating_sub(1),
            (false, "i") => style.italic = style.italic.saturating_add(1),
            (true, "i") => style.italic = style.italic.saturating_sub(1),
            (false, "u") => style.underline = style.underline.saturating_add(1),
            (true, "u") => style.underline = style.underline.saturating_sub(1),
            (false, "a") => {
                if style.link_url.is_none()
                    && let Some(href) = extract_href(attrs)
                    && let Some(url) = sanitize_url(&href)
                {
                    style.link_url = Some(url);
                    style.link_label.clear();
                }
            }
            (true, "a") => {
                if let Some(url) = style.link_url.take() {
                    record_link(&mut links, &style.link_label, url);
                    style.link_label.clear();
                }
            }
            (false, "script") | (false, "style") => {
                cursor = skip_raw_block(input, cursor, &name);
            }
            // All other well-formed tags are stripped while preserving safe inner text.
            _ => {}
        }
    }

    if let Some(url) = style.link_url.take() {
        record_link(&mut links, &style.link_label, url);
    }

    if spans.is_empty() && !plain.is_empty() {
        spans.push(TextSpan {
            text: plain.clone(),
            ..Default::default()
        });
    }
    if !links.is_empty() {
        has_markup = true;
    }

    ParsedBody {
        plain,
        spans,
        links,
        has_markup,
    }
}

/// Truncates a parsed body on Unicode character boundaries without breaking
/// styled spans or leaving partial markup tags.
pub(super) fn truncate(parsed: &ParsedBody, max_chars: usize) -> (ParsedBody, bool) {
    let total = parsed.plain.chars().count();
    if total <= max_chars {
        return (parsed.clone(), false);
    }
    let mut remaining = max_chars;
    let mut spans = Vec::new();
    let mut plain = String::new();
    for span in &parsed.spans {
        if remaining == 0 {
            break;
        }
        let count = span.text.chars().count();
        if count <= remaining {
            spans.push(span.clone());
            plain.push_str(&span.text);
            remaining -= count;
        } else {
            let cut: String = span.text.chars().take(remaining).collect();
            plain.push_str(&cut);
            let mut clipped = span.clone();
            clipped.text = cut;
            spans.push(clipped);
            remaining = 0;
        }
    }
    plain.push('…');
    if let Some(last) = spans.last_mut() {
        last.text.push('…');
    } else {
        spans.push(TextSpan {
            text: "…".into(),
            ..Default::default()
        });
    }
    (
        ParsedBody {
            plain,
            spans,
            links: parsed.links.clone(),
            has_markup: parsed.has_markup,
        },
        true,
    )
}

fn push_plain_with_autolinks(
    chunk: &str,
    style: &mut StyleFrame,
    spans: &mut Vec<TextSpan>,
    plain: &mut String,
    links: &mut Vec<BodyLink>,
    link_color: Color,
    has_markup: &mut bool,
) {
    let decoded = decode_entities(chunk);
    if style.link_url.is_some() || links.len() >= MAX_LINKS {
        style.push_span(spans, plain, &decoded, link_color);
        return;
    }
    let mut pos = 0;
    while pos < decoded.len() {
        let rest = &decoded[pos..];
        let next_http = rest.find("http://");
        let next_https = rest.find("https://");
        let start_rel = match (next_http, next_https) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let Some(start_rel) = start_rel else {
            style.push_span(spans, plain, rest, link_color);
            break;
        };
        if start_rel > 0 {
            style.push_span(spans, plain, &rest[..start_rel], link_color);
        }
        let candidate_slice = &rest[start_rel..];
        let raw_end = candidate_slice
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\''))
            .unwrap_or(candidate_slice.len());
        let candidate = trim_url_trailing_punctuation(&candidate_slice[..raw_end]);
        if links.len() < MAX_LINKS
            && let Some(url) = sanitize_url(candidate)
        {
            *has_markup = true;
            let saved = style.link_url.replace(url.clone());
            style.link_label.clear();
            style.push_span(spans, plain, candidate, link_color);
            record_link(links, candidate, url);
            style.link_label.clear();
            style.link_url = saved;
            pos += start_rel + candidate.len();
        } else {
            style.push_span(spans, plain, &candidate_slice[..raw_end], link_color);
            pos += start_rel + raw_end;
        }
    }
}

fn trim_url_trailing_punctuation(raw: &str) -> &str {
    let mut end = raw.len();
    while end > 0 {
        let ch = raw[..end].chars().next_back().unwrap();
        let strip = matches!(ch, '.' | ',' | ';' | ':' | '!' | '?')
            || (ch == ')' && raw[..end].matches(')').count() > raw[..end].matches('(').count());
        if strip {
            end -= ch.len_utf8();
        } else {
            break;
        }
    }
    &raw[..end]
}

fn record_link(links: &mut Vec<BodyLink>, label: &str, url: String) {
    if links.len() >= MAX_LINKS || links.iter().any(|existing| existing.url == url) {
        return;
    }
    // `style.link_label` is already entity-decoded once during chunk emission.
    let clean_label = label.trim().to_owned();
    let label = if clean_label.is_empty() {
        url.clone()
    } else {
        clean_label
    };
    links.push(BodyLink { label, url });
}

fn find_tag_end(after_lt: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    for (idx, ch) in after_lt.char_indices() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == '>' => return Some(idx),
            None => {}
        }
    }
    None
}

fn parse_tag(raw: &str) -> Option<(bool, String, &str)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('!') || trimmed.starts_with('?') {
        // Comments / declarations like `<!-- ... -->` are stripped as empty unknown tags.
        if trimmed.starts_with('!') {
            return Some((false, "comment".into(), ""));
        }
        return None;
    }
    let (closing, rest) = if let Some(after) = trimmed.strip_prefix('/') {
        (true, after.trim_start())
    } else {
        (false, trimmed)
    };
    let name_end = rest
        .find(|c: char| c.is_ascii_whitespace() || c == '/')
        .unwrap_or(rest.len());
    let name = &rest[..name_end];
    if name.is_empty()
        || !name.as_bytes()[0].is_ascii_alphabetic()
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return None;
    }
    let attrs = rest[name_end..].trim_end_matches('/').trim();
    Some((closing, name.to_ascii_lowercase(), attrs))
}

fn extract_href(attrs: &str) -> Option<String> {
    let bytes = attrs.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let name_start = i;
        while i < bytes.len()
            && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-' || bytes[i] == b'_')
        {
            i += 1;
        }
        let attr_name = &attrs[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let value = if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i] != quote {
                i += 1;
            }
            let val = &attrs[start..i];
            if i < bytes.len() {
                i += 1;
            }
            val
        } else {
            let start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            &attrs[start..i]
        };
        if attr_name.eq_ignore_ascii_case("href") {
            return Some(decode_entities(value));
        }
    }
    None
}

fn skip_raw_block(input: &str, start: usize, tag_name: &str) -> usize {
    let lower = input[start..].to_ascii_lowercase();
    let needle = format!("</{tag_name}");
    let mut search = 0;
    while let Some(rel) = lower[search..].find(&needle) {
        let after = start + search + rel + needle.len();
        let rest = &input[after..];
        if let Some(end) = rest.find('>') {
            let between = &rest[..end];
            if between.trim().is_empty() {
                return after + end + 1;
            }
        }
        search += rel + needle.len();
    }
    input.len()
}

/// Strict URL allowlist: permits only non-empty `http://`, `https://`, and `mailto:` targets.
pub(super) fn sanitize_url(raw: &str) -> Option<String> {
    let url = raw.trim();
    if url.is_empty()
        || url.len() > MAX_URL_BYTES
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let lower = url.to_ascii_lowercase();
    if let Some(rest) = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))
    {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        if host.is_empty() {
            return None;
        }
        return Some(url.to_owned());
    }
    if let Some(rest) = lower.strip_prefix("mailto:") {
        if rest.is_empty() || rest.starts_with('?') {
            return None;
        }
        return Some(url.to_owned());
    }
    None
}

fn decode_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp..];
        if let Some(stripped) = after.strip_prefix("&lt;") {
            out.push('<');
            rest = stripped;
        } else if let Some(stripped) = after.strip_prefix("&gt;") {
            out.push('>');
            rest = stripped;
        } else if let Some(stripped) = after.strip_prefix("&amp;") {
            out.push('&');
            rest = stripped;
        } else if let Some(stripped) = after.strip_prefix("&quot;") {
            out.push('"');
            rest = stripped;
        } else if let Some(stripped) = after.strip_prefix("&apos;") {
            out.push('\'');
            rest = stripped;
        } else {
            out.push('&');
            rest = &after[1..];
        }
    }
    out.push_str(rest);
    out
}

/// Opens a validated notification link using `xdg-open` without blocking the UI thread.
pub(super) fn open_url(url: &str) -> Result<(), String> {
    let safe = sanitize_url(url).ok_or_else(|| "blocked unsafe notification link".to_owned())?;
    if ACTIVE_OPENERS
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |count| {
            (count < MAX_OPEN_PROCESSES).then_some(count + 1)
        })
        .is_err()
    {
        return Err("too many links opening at once".into());
    }
    let spawned = std::thread::Builder::new()
        .name("knave-open-url".into())
        .spawn(move || {
            let result = Command::new("xdg-open")
                .arg("--")
                .arg(&safe)
                .env("XDG_CURRENT_DESKTOP", "GNOME:Knave")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            if let Err(error) = result {
                eprintln!("knave-shell: failed to open notification link: {error}");
            }
            ACTIVE_OPENERS.fetch_sub(1, Ordering::SeqCst);
        });
    if let Err(error) = spawned {
        ACTIVE_OPENERS.fetch_sub(1, Ordering::SeqCst);
        return Err(error.to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINK: Color = Color::rgba(88, 101, 242, 255);

    #[test]
    fn parses_bold_italic_underline_and_safe_links() {
        let parsed = parse(
            "<b>Bold</b> <i>italic</i> <u>under</u> <a href=\"https://example.com/path\">site</a>",
            LINK,
        );
        assert!(parsed.has_markup);
        assert_eq!(parsed.plain, "Bold italic under site");
        assert!(
            parsed
                .spans
                .iter()
                .any(|s| s.text == "Bold" && s.weight == 700)
        );
        assert!(
            parsed
                .spans
                .iter()
                .any(|s| s.text == "italic" && s.font_style == Some(FontStyle::Italic))
        );
        assert!(
            parsed
                .spans
                .iter()
                .any(|s| s.text == "under" && s.color == Some(LINK))
        );
        assert_eq!(
            parsed.links,
            vec![BodyLink {
                label: "site".into(),
                url: "https://example.com/path".into(),
            }]
        );
    }

    #[test]
    fn strips_scripts_unknown_tags_and_rejects_unsafe_schemes() {
        let parsed = parse(
            "Hello <script>alert(1)</script><style>body{}</style><img src=x onerror=alert(2)><div>world</div> \
             <a href=\"javascript:alert(3)\">bad</a> \
             <a href=\"data:text/html,hi\">data</a> \
             <a href=\"file:///etc/passwd\">file</a> \
             &lt;safe&gt; &amp; &quot;ok&quot;",
            LINK,
        );
        assert!(!parsed.plain.contains("alert"));
        assert!(!parsed.plain.contains("body{}"));
        assert!(!parsed.plain.contains("<div"));
        assert!(
            parsed
                .plain
                .contains("Hello world bad data file <safe> & \"ok\"")
        );
        assert!(parsed.links.is_empty());
    }

    #[test]
    fn auto_links_plain_http_urls_and_trims_punctuation() {
        let parsed = parse("See https://example.com/a(b). Also mailto? no.", LINK);
        assert!(parsed.has_markup);
        assert_eq!(
            parsed.links,
            vec![BodyLink {
                label: "https://example.com/a(b)".into(),
                url: "https://example.com/a(b)".into(),
            }]
        );
        assert_eq!(
            parsed.plain,
            "See https://example.com/a(b). Also mailto? no."
        );
    }

    #[test]
    fn plain_text_without_tags_or_links_stays_plain() {
        let parsed = parse("1280 × 800 pixels", LINK);
        assert!(!parsed.has_markup);
        assert!(parsed.links.is_empty());
        assert_eq!(parsed.plain, "1280 × 800 pixels");
    }

    #[test]
    fn entities_are_not_double_decoded_and_angle_brackets_stay_literal() {
        let parsed = parse("2 < 3 and &amp;lt;b&amp;gt; and &lt;b&gt;", LINK);
        assert!(!parsed.has_markup);
        assert_eq!(parsed.plain, "2 < 3 and &lt;b&gt; and <b>");
    }

    #[test]
    fn truncate_clips_styled_spans_without_breaking_markup() {
        let parsed = parse("<b>Hello world</b>", LINK);
        let (clipped, was_clipped) = truncate(&parsed, 5);
        assert!(was_clipped);
        assert_eq!(clipped.plain, "Hello…");
        assert_eq!(clipped.spans[0].weight, 700);
        assert_eq!(clipped.spans[0].text, "Hello…");
    }

    #[test]
    fn sanitize_url_enforces_scheme_allowlist() {
        assert!(sanitize_url("https://knave.dev").is_some());
        assert!(sanitize_url("http://localhost:8080/a").is_some());
        assert!(sanitize_url("mailto:hi@example.com").is_some());
        for bad in [
            "",
            "javascript:void(0)",
            "JAVASCRIPT:alert(1)",
            "data:text/plain,hi",
            "file:///etc/hosts",
            "ftp://example.com",
            "https://",
            "https://example.com/a\nb",
            "mailto:",
            "mailto:?subject=x",
            "//example.com",
        ] {
            assert!(sanitize_url(bad).is_none(), "{bad:?}");
        }
    }
}
