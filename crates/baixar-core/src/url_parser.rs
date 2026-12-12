//! Smart URL / Magnet / InfoHash / cURL input interpreter.

use std::collections::HashMap;
use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedSourceKind {
    Http,
    Magnet,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSourceItem {
    pub uri: String,
    pub kind: ParsedSourceKind,
    pub headers: HashMap<String, String>,
    pub user_agent: Option<String>,
    pub referer: Option<String>,
    pub cookie: Option<String>,
    pub proxy: Option<String>,
    pub filename: Option<String>,
}

/// Interpret raw multi-line user input: HTTP/HTTPS URLs, magnet URIs,
/// bare 40-char hex / 32-char base32 BitTorrent info-hashes, or `curl` commands.
pub fn parse_download_input(raw: &str) -> Vec<ParsedSourceItem> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    if let Some(curl_item) = try_parse_curl(trimmed) {
        return vec![curl_item];
    }

    let mut items = Vec::new();
    for line in trimmed.lines() {
        let token = line.trim();
        if token.is_empty() || token.starts_with('#') {
            continue;
        }
        if let Some(item) = parse_single_line(token) {
            items.push(item);
        }
    }
    items
}

pub fn looks_like_download_text(raw: &str) -> bool {
    !parse_download_input(raw).is_empty()
}

fn parse_single_line(token: &str) -> Option<ParsedSourceItem> {
    if token.starts_with("magnet:?") {
        return Some(ParsedSourceItem {
            uri: token.to_string(),
            kind: ParsedSourceKind::Magnet,
            headers: HashMap::new(),
            user_agent: None,
            referer: None,
            cookie: None,
            proxy: None,
            filename: extract_magnet_display_name(token),
        });
    }

    if is_bare_info_hash(token) {
        let uri = format!("magnet:?xt=urn:btih:{}", token.to_lowercase());
        return Some(ParsedSourceItem {
            uri,
            kind: ParsedSourceKind::Magnet,
            headers: HashMap::new(),
            user_agent: None,
            referer: None,
            cookie: None,
            proxy: None,
            filename: None,
        });
    }

    if let Ok(parsed) = Url::parse(token)
        && matches!(parsed.scheme(), "http" | "https")
        && parsed.host_str().is_some()
    {
        return Some(ParsedSourceItem {
            uri: parsed.to_string(),
            kind: ParsedSourceKind::Http,
            headers: HashMap::new(),
            user_agent: None,
            referer: None,
            cookie: None,
            proxy: None,
            filename: None,
        });
    }

    None
}

pub fn extract_magnet_display_name(magnet: &str) -> Option<String> {
    let parsed = Url::parse(magnet).ok()?;
    for (k, v) in parsed.query_pairs() {
        if k == "dn" && !v.trim().is_empty() {
            return Some(v.trim().to_string());
        }
    }
    None
}

pub fn extract_magnet_info_hash(magnet: &str) -> Option<String> {
    let parsed = Url::parse(magnet).ok()?;
    for (k, v) in parsed.query_pairs() {
        if k == "xt" {
            if let Some(hash) = v.strip_prefix("urn:btih:") {
                let clean = hash.trim();
                if !clean.is_empty() {
                    return Some(clean.to_lowercase());
                }
            }
            if let Some(hash) = v.strip_prefix("urn:btmh:1220") {
                let clean = hash.trim();
                if !clean.is_empty() {
                    return Some(clean.to_lowercase());
                }
            }
        }
    }
    None
}

fn is_bare_info_hash(s: &str) -> bool {
    let len = s.len();
    if len == 40 && s.chars().all(|c| c.is_ascii_hexdigit()) {
        return true;
    }
    if len == 32
        && s.chars()
            .all(|c| matches!(c.to_ascii_uppercase(), 'A'..='Z' | '2'..='7'))
    {
        return true;
    }
    false
}

fn try_parse_curl(raw: &str) -> Option<ParsedSourceItem> {
    let normalized = raw.replace("\\\r\n", " ").replace("\\\n", " ");
    let tokens = split_shell_words(&normalized);
    let first = tokens.first()?.as_str();
    if !first.eq_ignore_ascii_case("curl") && !first.ends_with("/curl") {
        return None;
    }

    let mut url: Option<String> = None;
    let mut headers = HashMap::new();
    let mut user_agent = None;
    let mut referer = None;
    let mut cookie = None;
    let mut proxy = None;
    let mut filename = None;

    let mut i = 1usize;
    while i < tokens.len() {
        let arg = tokens[i].as_str();
        match arg {
            "-H" | "--header" => {
                if let Some(val) = tokens.get(i + 1) {
                    if let Some((k, v)) = val.split_once(':') {
                        let key = k.trim();
                        let value = v.trim();
                        if key.eq_ignore_ascii_case("user-agent") {
                            user_agent = Some(value.to_string());
                        } else if key.eq_ignore_ascii_case("referer") {
                            referer = Some(value.to_string());
                        } else if key.eq_ignore_ascii_case("cookie") {
                            cookie = Some(value.to_string());
                        } else if !key.is_empty() {
                            headers.insert(key.to_string(), value.to_string());
                        }
                    }
                    i += 2;
                    continue;
                }
            }
            "-A" | "--user-agent" => {
                if let Some(val) = tokens.get(i + 1) {
                    user_agent = Some(val.clone());
                    i += 2;
                    continue;
                }
            }
            "-e" | "--referer" => {
                if let Some(val) = tokens.get(i + 1) {
                    referer = Some(val.clone());
                    i += 2;
                    continue;
                }
            }
            "-b" | "--cookie" => {
                if let Some(val) = tokens.get(i + 1) {
                    cookie = Some(val.clone());
                    i += 2;
                    continue;
                }
            }
            "-x" | "--proxy" => {
                if let Some(val) = tokens.get(i + 1) {
                    proxy = Some(val.clone());
                    i += 2;
                    continue;
                }
            }
            "-o" | "--output" => {
                if let Some(val) = tokens.get(i + 1) {
                    filename = std::path::Path::new(val)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .map(|s| s.to_string());
                    i += 2;
                    continue;
                }
            }
            "--url" => {
                if let Some(val) = tokens.get(i + 1) {
                    url = Some(val.clone());
                    i += 2;
                    continue;
                }
            }
            "-X" | "--request" | "-d" | "--data" | "--data-raw" | "--data-binary" => {
                i += 2;
                continue;
            }
            other if !other.starts_with('-') => {
                if url.is_none()
                    && let Ok(parsed) = Url::parse(other)
                    && matches!(parsed.scheme(), "http" | "https")
                {
                    url = Some(parsed.to_string());
                }
            }
            _ => {}
        }
        i += 1;
    }

    let uri = url?;
    Some(ParsedSourceItem {
        uri,
        kind: ParsedSourceKind::Http,
        headers,
        user_agent,
        referer,
        cookie,
        proxy,
        filename,
    })
}

fn split_shell_words(input: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        match quote {
            Some(q) => {
                if ch == '\\' && q == '"' {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                } else if ch == q {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            None => match ch {
                '\'' | '"' => quote = Some(ch),
                '\\' => {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                }
                c if c.is_whitespace() => {
                    if !current.is_empty() {
                        words.push(std::mem::take(&mut current));
                    }
                }
                other => current.push(other),
            },
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_urls_magnets_and_bare_hashes() {
        let input = r#"
            https://example.com/a.zip
            magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&dn=Ubuntu%20ISO
            0123456789abcdef0123456789abcdef01234567
        "#;
        let items = parse_download_input(input);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].kind, ParsedSourceKind::Http);
        assert_eq!(items[1].kind, ParsedSourceKind::Magnet);
        assert_eq!(items[1].filename.as_deref(), Some("Ubuntu ISO"));
        assert_eq!(items[2].kind, ParsedSourceKind::Magnet);
        assert!(items[2].uri.starts_with("magnet:?xt=urn:btih:01234567"));
    }

    #[test]
    fn parses_curl_command_with_headers() {
        let cmd = r#"curl 'https://cdn.example.com/file.bin' -H 'Referer: https://example.com' -H 'Authorization: Bearer tok' -A 'CustomUA/1.0' -o archive.bin"#;
        let items = parse_download_input(cmd);
        assert_eq!(items.len(), 1);
        let item = &items[0];
        assert_eq!(item.uri, "https://cdn.example.com/file.bin");
        assert_eq!(item.referer.as_deref(), Some("https://example.com"));
        assert_eq!(item.user_agent.as_deref(), Some("CustomUA/1.0"));
        assert_eq!(item.filename.as_deref(), Some("archive.bin"));
        assert_eq!(
            item.headers.get("Authorization").map(String::as_str),
            Some("Bearer tok")
        );
    }
}
