//! Console icon helpers: the Add sheet's Get-icon menu fetches a site's
//! own mark or validates a pasted image address server-side, so the
//! console never needs cross-origin fetches and stored providers keep a
//! small validated `data:` URL instead of an arbitrary remote link.
//!
//! Shapes mirror the reference console: success is `{icon}`, a usable
//! picture that fell through is `{icon: "", failed}` with HTTP 200, and
//! only malformed requests are HTTP 400.

use std::time::Duration;

use axum::Json;
use axum::body::Bytes;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use serde::Deserialize;

/// Stored icons stay small: a provider row embeds the mark in its config
/// JSON, so anything larger falls back to the letter avatar.
pub const MAX_ICON_BYTES: usize = 200 * 1024;

#[derive(Deserialize)]
struct UploadInput {
    #[serde(default)]
    data: String,
}

#[derive(Deserialize)]
struct FaviconInput {
    #[serde(default)]
    url: String,
    #[serde(default)]
    #[allow(dead_code)]
    name: String,
}

#[derive(Deserialize)]
struct UrlInput {
    #[serde(default)]
    url: String,
    #[serde(default)]
    #[allow(dead_code)]
    base: String,
    #[serde(default)]
    #[allow(dead_code)]
    name: String,
}

fn ok(icon: String) -> Response {
    Json(serde_json::json!({ "icon": icon })).into_response()
}

fn fell_back(why: &str) -> Response {
    Json(serde_json::json!({ "icon": "", "failed": why })).into_response()
}

fn bad(message: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(serde_json::json!({ "error": { "message": message } })),
    )
        .into_response()
}

/// Sniff an image format from magic bytes; SVG is text, so look for its
/// opening tag in the head instead.
pub fn sniff_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && bytes[..8] == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
        return Some("image/png");
    }
    if bytes.len() >= 3 && bytes[..3] == [0xFF, 0xD8, 0xFF] {
        return Some("image/jpeg");
    }
    if bytes.len() >= 6 && (bytes[..6] == *b"GIF87a" || bytes[..6] == *b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && bytes[..4] == *b"RIFF" && bytes[8..12] == *b"WEBP" {
        return Some("image/webp");
    }
    if bytes.len() >= 4 && bytes[..4] == [0x00, 0x00, 0x01, 0x00] {
        return Some("image/x-icon");
    }
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]).to_lowercase();
    let head = head.trim_start();
    if head.starts_with("<svg") || head.starts_with("<?xml") && head.contains("<svg") {
        return Some("image/svg+xml");
    }
    None
}

pub fn data_url(mime: &str, bytes: &[u8]) -> String {
    format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

fn is_safe_svg(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let lower = text.to_ascii_lowercase();
    for needle in [
        "<script",
        "javascript:",
        "vbscript:",
        "<foreignobject",
        "<iframe",
        "<object",
        "<embed",
    ] {
        if lower.contains(needle) {
            return false;
        }
    }
    let raw = lower.as_bytes();
    for i in 0..raw.len() {
        if raw[i..].starts_with(b"on")
            && (i == 0 || raw[i - 1].is_ascii_whitespace() || raw[i - 1] == b'/')
        {
            let mut j = i + 2;
            let mut alpha = 0;
            while j < raw.len() && raw[j].is_ascii_lowercase() {
                alpha += 1;
                j += 1;
            }
            while j < raw.len() && raw[j].is_ascii_whitespace() {
                j += 1;
            }
            if alpha > 0 && j < raw.len() && raw[j] == b'=' {
                return false;
            }
        }
    }
    true
}

fn validated(bytes: Vec<u8>) -> Result<String, &'static str> {
    if bytes.is_empty() {
        return Err("the picture was empty");
    }
    if bytes.len() > MAX_ICON_BYTES {
        return Err("the picture is larger than 200 KiB");
    }
    match sniff_mime(&bytes) {
        Some("image/svg+xml") if !is_safe_svg(&bytes) => {
            Err("SVG icons may not contain scripts or event handlers")
        }
        Some(mime) => Ok(data_url(mime, &bytes)),
        None => Err("that file is not a PNG, JPEG, GIF, WebP, ICO or SVG picture"),
    }
}

/// Validate a stored provider `icon` field (empty, vendored icon filename,
/// or a safe base64 `data:image/...` icon within `MAX_ICON_BYTES`).
pub(crate) fn validate_provider_icon(icon: &str) -> Result<(), String> {
    if icon.is_empty() {
        return Ok(());
    }
    if let Some(rest) = icon.strip_prefix("data:") {
        let Some((mime, b64)) = rest.split_once(";base64,") else {
            return Err("provider icon data URL must use base64 encoding".to_owned());
        };
        if !matches!(
            mime,
            "image/png"
                | "image/jpeg"
                | "image/gif"
                | "image/webp"
                | "image/x-icon"
                | "image/svg+xml"
        ) {
            return Err("provider icon must be PNG, JPEG, GIF, WebP, ICO, or SVG".to_owned());
        }
        if b64.len() > (MAX_ICON_BYTES * 4).div_ceil(3) + 4 {
            return Err("provider icon is larger than 200 KiB".to_owned());
        }
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|_| "provider icon data URL contains invalid base64".to_owned())?;
        if decoded.is_empty() || decoded.len() > MAX_ICON_BYTES {
            return Err("provider icon must be between 1 byte and 200 KiB".to_owned());
        }
        if sniff_mime(&decoded) != Some(mime) {
            return Err("provider icon bytes do not match its declared MIME type".to_owned());
        }
        if mime == "image/svg+xml" && !is_safe_svg(&decoded) {
            return Err("SVG icons may not contain scripts or event handlers".to_owned());
        }
        return Ok(());
    }
    let valid_vendored = icon.len() <= 128
        && !icon.starts_with('.')
        && !icon.contains("..")
        && icon
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'));
    if valid_vendored {
        Ok(())
    } else {
        Err("provider icon must be a vendored icon name or a safe data:image/... URL".to_owned())
    }
}

/// `true` for loopback hosts, where plain `http:` icon fetches are safe
/// (Ollama, LM Studio and friends serve no TLS).
pub fn is_loopback(host: &str) -> bool {
    let host = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

fn is_disallowed_ip(ip: std::net::IpAddr, allow_loopback: bool) -> bool {
    match ip.to_canonical() {
        std::net::IpAddr::V4(v4) => {
            let octets = v4.octets();
            let current_net = octets[0] == 0;
            let cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
            let benchmark = octets[0] == 198 && (octets[1] & 0xfe) == 18;
            let reserved = octets[0] >= 240;
            v4.is_unspecified()
                || current_net
                || v4.is_link_local()
                || v4.is_private()
                || cgnat
                || benchmark
                || reserved
                || v4.is_multicast()
                || v4.is_broadcast()
                || (!allow_loopback && v4.is_loopback())
        }
        std::net::IpAddr::V6(v6) => {
            let segs = v6.segments();
            let first = segs[0];
            let link_local = (first & 0xffc0) == 0xfe80;
            let unique_local = (first & 0xfe00) == 0xfc00;
            let nat64 = segs[0] == 0x0064
                && segs[1] == 0xff9b
                && (segs[2] == 0x0001 || segs[2..6] == [0, 0, 0, 0]);
            v6.is_unspecified()
                || link_local
                || unique_local
                || nat64
                || v6.is_multicast()
                || (!allow_loopback && v6.is_loopback())
        }
    }
}

fn allow_url(raw: &str) -> Result<reqwest::Url, &'static str> {
    let url = reqwest::Url::parse(raw).map_err(|_| "that address is not a valid URL")?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("icons are fetched from public https addresses");
    }
    let Some(host) = url.host_str() else {
        return Err("that address is not a valid URL");
    };
    let allow_loopback = is_loopback(host);
    match url.scheme() {
        "https" => {}
        "http" if allow_loopback => {}
        _ => return Err("icons are fetched from public https addresses"),
    }
    let stripped = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    if let Ok(ip) = stripped.parse::<std::net::IpAddr>()
        && is_disallowed_ip(ip, allow_loopback)
    {
        return Err("icons are fetched from public https addresses");
    }
    Ok(url)
}

async fn validate_resolved_target(
    url: &reqwest::Url,
) -> Result<Vec<std::net::SocketAddr>, &'static str> {
    let host = url.host_str().ok_or("that address is not a valid URL")?;
    let allow_loopback = is_loopback(host);
    let stripped = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    let port = url
        .port_or_known_default()
        .ok_or("that address is not a valid URL")?;
    if let Ok(ip) = stripped.parse::<std::net::IpAddr>() {
        if is_disallowed_ip(ip, allow_loopback) {
            return Err("icons are fetched from public https addresses");
        }
        return Ok(vec![std::net::SocketAddr::new(ip, port)]);
    }
    let resolved: Vec<std::net::SocketAddr> = tokio::net::lookup_host((stripped, port))
        .await
        .map_err(|_| "that address could not be reached")?
        .collect();
    if resolved.is_empty() {
        return Err("that address could not be reached");
    }
    for addr in &resolved {
        if is_disallowed_ip(addr.ip(), allow_loopback) {
            return Err("icons are fetched from public https addresses");
        }
    }
    Ok(resolved)
}

fn http_pinned(
    url: &reqwest::Url,
    addrs: &[std::net::SocketAddr],
) -> Result<reqwest::Client, &'static str> {
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10));
    if let Some(host) = url.host_str() {
        let stripped = host
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .unwrap_or(host);
        if stripped.parse::<std::net::IpAddr>().is_err() && !addrs.is_empty() {
            builder = builder.resolve_to_addrs(stripped, addrs);
        }
    }
    builder
        .build()
        .map_err(|_| "could not create icon HTTP client")
}

async fn get_bytes(http: &reqwest::Client, url: &reqwest::Url) -> Result<Vec<u8>, &'static str> {
    let response = http
        .get(url.clone())
        .header(reqwest::header::ACCEPT, "image/*")
        .send()
        .await
        .map_err(|_| "that address could not be reached")?;
    if !response.status().is_success() {
        return Err("that address could not be reached");
    }
    if let Some(length) = response.content_length()
        && length > MAX_ICON_BYTES as u64
    {
        return Err("the picture is larger than 200 KiB");
    }
    let mut bytes = Vec::new();
    let mut body = response;
    while let Some(chunk) = body
        .chunk()
        .await
        .map_err(|_| "that address could not be reached")?
    {
        if bytes.len() + chunk.len() > MAX_ICON_BYTES {
            return Err("the picture is larger than 200 KiB");
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn fetch_validated_bytes(url: &reqwest::Url) -> Result<Vec<u8>, &'static str> {
    let addrs = validate_resolved_target(url).await?;
    let http = http_pinned(url, &addrs)?;
    get_bytes(&http, url).await
}

/// Where a site's own mark may live: the conventional files first, then
/// whatever the homepage's `<link rel="icon">` points at.
pub fn favicon_candidates(origin: &str, link_href: Option<&str>) -> Vec<String> {
    let mut out = vec![
        format!("{origin}/favicon.ico"),
        format!("{origin}/favicon.svg"),
        format!("{origin}/apple-touch-icon.png"),
    ];
    if let Some(href) = link_href.filter(|href| !href.is_empty())
        && !out.contains(&href.to_owned())
    {
        out.push(href.to_owned());
    }
    out
}

fn link_icon(html: &[u8], origin: &str) -> Option<String> {
    let text = String::from_utf8_lossy(&html[..html.len().min(64 * 1024)]);
    let mut search = text.as_ref();
    // `<link rel="apple-touch-icon" href="...">` or `rel="icon"`: take
    // the first href on a link tag naming an icon.
    while let Some(start) = search.find("<link") {
        let rest = &search[start..];
        let tag_end = rest.find('>')?;
        let href = href_of(&rest[..tag_end]).map(|href| href.trim().to_owned());
        search = &rest[tag_end + 1..];
        if let Some(href) = href.filter(|_| rest[..tag_end].to_lowercase().contains("icon")) {
            if href.is_empty() {
                break;
            }
            if href.starts_with("data:") {
                return None;
            }
            if href.starts_with("http://") || href.starts_with("https://") {
                return Some(href);
            }
            if let Some(url) = origin.strip_suffix('/').or(Some(origin)) {
                let path = href.strip_prefix('/').unwrap_or(&href);
                return Some(format!("{url}/{path}"));
            }
            break;
        }
    }
    None
}

fn href_of(tag: &str) -> Option<&str> {
    let mut search = tag;
    while let Some(at) = search.find("href") {
        let rest = search[at + 4..].trim_start_matches([' ', '\t', '\n', '=']);
        let quote = rest.as_bytes().first()?;
        if *quote == b'"' || *quote == b'\'' {
            let rest = &rest[1..];
            let end = rest.find(*quote as char)?;
            return Some(&rest[..end]);
        }
        search = &search[at + 4..];
    }
    None
}

/// POST `/config/icons` — validate a file-picker upload (base64 bytes)
/// and hand back a `data:` URL for the draft.
pub async fn upload(bytes: Bytes) -> Response {
    let input: UploadInput = match serde_json::from_slice(&bytes) {
        Ok(input) => input,
        Err(_) => return bad("expected icon JSON with base64 data"),
    };
    // Accept a bare base64 body or a full `data:…;base64,…` URL.
    let encoded = input.data.split(',').next_back().unwrap_or("");
    if encoded.trim().is_empty() {
        return bad("expected icon JSON with base64 data");
    }
    let raw = match base64::engine::general_purpose::STANDARD.decode(encoded.trim()) {
        Ok(raw) => raw,
        Err(_) => return bad("that picture could not be read"),
    };
    match validated(raw) {
        Ok(icon) => ok(icon),
        Err(why) => bad(why),
    }
}

/// POST `/config/icons/url` — fetch a pasted image address server-side,
/// validate it, and hand back a `data:` URL for the draft.
pub async fn url_icon(bytes: Bytes) -> Response {
    let input: UrlInput = match serde_json::from_slice(&bytes) {
        Ok(input) => input,
        Err(_) => return bad("expected icon JSON with a url"),
    };
    let target = input.url.trim();
    if target.is_empty() {
        return bad("expected icon JSON with a url");
    }
    let url = match allow_url(target) {
        Ok(url) => url,
        Err(why) => return fell_back(why),
    };
    let bytes = match fetch_validated_bytes(&url).await {
        Ok(bytes) => bytes,
        Err(why) => return fell_back(why),
    };
    match validated(bytes) {
        Ok(icon) => ok(icon),
        Err(why) => fell_back(why),
    }
}

/// POST `/config/icons/favicon` — look for a site's own mark starting
/// from a provider base URL and hand back a `data:` URL for the draft.
pub async fn favicon(bytes: Bytes) -> Response {
    let input: FaviconInput = match serde_json::from_slice(&bytes) {
        Ok(input) => input,
        Err(_) => return bad("expected icon JSON with a url"),
    };
    let base = input.url.trim();
    if base.is_empty() {
        return fell_back("add a Base URL first");
    }
    let parsed = match allow_url(base) {
        Ok(parsed) => parsed,
        Err(why) => return fell_back(why),
    };
    let origin = format!(
        "{}://{}",
        parsed.scheme(),
        parsed.host_str().unwrap_or_default()
    );
    let origin = match parsed.port() {
        Some(port) => format!("{origin}:{port}"),
        None => origin,
    };
    // The homepage's `<link rel="icon">` wins when present; the
    // conventional files are the fallback.
    let mut link = None;
    if let Ok(home) = allow_url(&format!("{origin}/"))
        && let Ok(html) = fetch_validated_bytes(&home).await
    {
        link = link_icon(&html, &origin);
    }
    for candidate in favicon_candidates(&origin, link.as_deref()) {
        let Ok(url) = allow_url(&candidate) else {
            continue;
        };
        let Ok(bytes) = fetch_validated_bytes(&url).await else {
            continue;
        };
        if let Ok(icon) = validated(bytes) {
            return ok(icon);
        }
    }
    fell_back("no usable mark was found on that site")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffing_names_common_picture_formats() {
        assert_eq!(
            sniff_mime(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]),
            Some("image/png")
        );
        assert_eq!(sniff_mime(&[0xFF, 0xD8, 0xFF, 0x00]), Some("image/jpeg"));
        assert_eq!(sniff_mime(b"GIF89a..."), Some("image/gif"));
        let mut webp = b"RIFF____WEBP".to_vec();
        webp[4..8].copy_from_slice(&[0, 0, 0, 0]);
        assert_eq!(sniff_mime(&webp), Some("image/webp"));
        assert_eq!(sniff_mime(&[0x00, 0x00, 0x01, 0x00]), Some("image/x-icon"));
        assert_eq!(
            sniff_mime(b"<?xml version=\"1.0\"?><svg xmlns=\"x\"></svg>"),
            Some("image/svg+xml")
        );
        assert_eq!(
            sniff_mime(b"<svg xmlns=\"x\"></svg>"),
            Some("image/svg+xml")
        );
        assert_eq!(sniff_mime(b"hello"), None);
    }

    #[test]
    fn oversized_and_unknown_pictures_are_rejected() {
        assert_eq!(
            validated(vec![0u8; MAX_ICON_BYTES + 1]).unwrap_err(),
            "the picture is larger than 200 KiB"
        );
        assert_eq!(
            validated(b"not a picture".to_vec()).unwrap_err(),
            "that file is not a PNG, JPEG, GIF, WebP, ICO or SVG picture"
        );
    }

    #[test]
    fn favicon_tries_conventional_files_then_the_page_link() {
        let candidates = favicon_candidates(
            "https://api.example.com",
            Some("https://cdn.example.com/mark.png"),
        );
        assert_eq!(
            candidates,
            vec![
                "https://api.example.com/favicon.ico",
                "https://api.example.com/favicon.svg",
                "https://api.example.com/apple-touch-icon.png",
                "https://cdn.example.com/mark.png",
            ]
        );
    }

    #[test]
    fn page_link_icons_resolve_against_the_origin() {
        let html = br#"<html><head><link rel="icon" href="/assets/mark.svg"></head></html>"#;
        assert_eq!(
            link_icon(html, "https://api.example.com"),
            Some("https://api.example.com/assets/mark.svg".to_owned())
        );
        let html = br#"<html><head><link rel="stylesheet" href="/x.css"><link rel="apple-touch-icon" href="https://cdn.example.com/touch.png"></head></html>"#;
        assert_eq!(
            link_icon(html, "https://api.example.com"),
            Some("https://cdn.example.com/touch.png".to_owned())
        );
    }

    #[test]
    fn loopback_hosts_keep_plain_http() {
        assert!(is_loopback("localhost"));
        assert!(is_loopback("127.0.0.1"));
        assert!(is_loopback("[::1]"));
        assert!(!is_loopback("api.example.com"));
        assert!(allow_url("http://localhost:11434/v1").is_ok());
        assert!(allow_url("http://api.example.com/v1").is_err());
        assert!(allow_url("https://api.example.com/v1").is_ok());
        assert!(allow_url("http://169.254.169.254/latest/meta-data/").is_err());
        assert!(allow_url("https://169.254.169.254/icon.png").is_err());
        assert!(allow_url("https://10.0.0.1/icon.png").is_err());
        assert!(allow_url("https://[::ffff:169.254.169.254]/icon.png").is_err());
        assert!(allow_url("https://user@api.example.com/icon.png").is_err());
    }

    /// The full auto-icon flow against a loopback origin: the homepage's
    /// `<link rel="icon">` resolves, conventional misses fall through,
    /// and the draft gets a validated `data:` URL back.
    #[tokio::test]
    async fn favicon_flows_from_homepage_link_to_data_url() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let mark = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x01, 0x02];
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            for _ in 0..8 {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while head.len() < 4096 {
                    if stream.read_exact(&mut byte).await.is_err() {
                        break;
                    }
                    head.extend_from_slice(&byte);
                    if head.ends_with(b"\r\n\r\n") {
                        break;
                    }
                }
                let path = String::from_utf8_lossy(&head)
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_owned();
                let (status, body) = match path.as_str() {
                    "/" => (
                        "200 OK",
                        b"<html><head><link rel=\"icon\" href=\"/mark.png\"></head></html>"
                            .to_vec(),
                    ),
                    "/mark.png" => ("200 OK", mark.clone()),
                    _ => ("404 Not Found", Vec::new()),
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                if stream.write_all(response.as_bytes()).await.is_err() {
                    break;
                }
                if stream.write_all(&body).await.is_err() {
                    break;
                }
            }
        });
        let payload = Bytes::from(format!("{{\"url\":\"http://127.0.0.1:{port}/v1\"}}"));
        let body = axum::body::to_bytes(favicon(payload).await.into_body(), 1_000_000)
            .await
            .unwrap();
        server.abort();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(
            value
                .get("icon")
                .and_then(|icon| icon.as_str())
                .is_some_and(|icon| icon.starts_with("data:image/png;base64,")),
            "unexpected favicon reply: {value}"
        );
    }

    #[tokio::test]
    async fn favicon_rejects_non_loopback_http_and_metadata_urls() {
        for target in [
            "http://example.com/v1",
            "http://169.254.169.254/latest/meta-data/",
            "https://169.254.169.254/v1",
        ] {
            let payload = Bytes::from(serde_json::json!({ "url": target }).to_string());
            let body = axum::body::to_bytes(favicon(payload).await.into_body(), 1_000_000)
                .await
                .unwrap();
            let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(value["icon"], "");
            assert!(
                value["failed"].as_str().is_some_and(|s| !s.is_empty()),
                "expected failure reason, got {value}"
            );
        }
    }

    #[test]
    fn rejects_unsafe_svg_and_external_provider_icons() {
        assert!(validated(b"<svg><script>alert(1)</script></svg>".to_vec()).is_err());
        assert!(validated(b"<svg onload=alert(1)></svg>".to_vec()).is_err());
        let safe_svg = data_url("image/svg+xml", b"<svg viewBox=\"0 0 1 1\"></svg>");
        assert!(validate_provider_icon(&safe_svg).is_ok());
        assert!(validate_provider_icon("openai.svg").is_ok());
        assert!(validate_provider_icon("").is_ok());
        assert!(validate_provider_icon("https://example.com/icon.png").is_err());
        assert!(validate_provider_icon("http://example.com/icon.png").is_err());
        assert!(validate_provider_icon("evil);background:url(//x").is_err());
        let bad_svg = data_url("image/svg+xml", b"<svg><foreignObject><body onload=alert(1)/></foreignObject></svg>");
        assert!(validate_provider_icon(&bad_svg).is_err());
    }

    #[test]
    fn blocks_reserved_and_nat64_ips() {
        for addr in ["0.1.2.3", "198.18.0.1", "240.0.0.1", "64:ff9b::127.0.0.1"] {
            let ip: std::net::IpAddr = addr.parse().unwrap();
            assert!(is_disallowed_ip(ip, false), "expected disallowed IP {addr}");
        }
    }
}
