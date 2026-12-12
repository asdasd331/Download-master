//! HTTP helpers: probing, header parsing (Content-Disposition, Content-Range), file-name
//! sanitizing and error classification.
use reqwest::header::{HeaderMap, ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, RANGE};
use reqwest::StatusCode;

const MAX_NAME_CHARS: usize = 200;

/// Result of one failed network attempt.
#[derive(Debug, Clone)]
pub(crate) enum NetError {
    /// Worth retrying (network error, 5xx, 408, 429, truncated body...).
    Transient(String),
    /// Retrying will not help (4xx, bad URL, redirect loop...).
    Permanent(String),
}

#[derive(Debug, Default, Clone)]
pub(crate) struct Probe {
    pub total: Option<u64>,
    pub resumable: bool,
    pub file_name: Option<String>,
}

/// HEAD (falling back to `GET Range: bytes=0-0`) to learn size, range support and file name.
pub(crate) async fn probe(client: &reqwest::Client, url: &str) -> Result<Probe, NetError> {
    let mut info = Probe::default();
    let mut need_range_check = true;
    match client.head(url).send().await {
        Ok(resp) if resp.status().is_success() => {
            let h = resp.headers();
            info.total = header_u64(h, CONTENT_LENGTH);
            info.resumable = h
                .get(ACCEPT_RANGES)
                .map(|v| String::from_utf8_lossy(v.as_bytes()).to_ascii_lowercase().contains("bytes"))
                .unwrap_or(false);
            info.file_name = disposition_name(h).or_else(|| redirect_name(url, resp.url()));
            need_range_check = !(info.resumable && info.total.is_some());
        }
        Ok(_) => {} // HEAD rejected (405, 403, ...): try GET below.
        Err(e) => {
            let err = classify_reqwest(&e);
            if matches!(err, NetError::Permanent(_)) || e.is_connect() || e.is_timeout() {
                return Err(err);
            }
        }
    }
    if need_range_check {
        let resp = client.get(url).header(RANGE, "bytes=0-0").send().await.map_err(|e| classify_reqwest(&e))?;
        let status = resp.status();
        let h = resp.headers();
        if status == StatusCode::PARTIAL_CONTENT {
            let total = h
                .get(CONTENT_RANGE)
                .and_then(|v| parse_content_range(&String::from_utf8_lossy(v.as_bytes())))
                .and_then(|(_, _, total)| total);
            if total.is_some() {
                info.total = total;
            }
            info.resumable = total.is_some();
        } else if status.is_success() {
            info.resumable = false;
            if let Some(t) = header_u64(h, CONTENT_LENGTH) {
                info.total = Some(t);
            }
        } else {
            return Err(classify_status(status));
        }
        if info.file_name.is_none() {
            info.file_name = disposition_name(h).or_else(|| redirect_name(url, resp.url()));
        }
        // `resp` dropped here: the (possibly full) body is not read.
    }
    Ok(info)
}

fn header_u64(h: &HeaderMap, name: reqwest::header::HeaderName) -> Option<u64> {
    h.get(name)?.to_str().ok()?.trim().parse().ok()
}

fn disposition_name(h: &HeaderMap) -> Option<String> {
    let v = h.get(CONTENT_DISPOSITION)?;
    let raw = parse_content_disposition(&String::from_utf8_lossy(v.as_bytes()))?;
    sanitize_file_name(&raw)
}

/// When the request was redirected, the final URL's last path segment (if it looks like a file).
fn redirect_name(original: &str, final_url: &reqwest::Url) -> Option<String> {
    if final_url.as_str() == original {
        return None;
    }
    let seg = final_url.path_segments()?.rev().find(|s| !s.is_empty())?;
    let decoded = percent_encoding::percent_decode_str(seg).decode_utf8_lossy();
    if !decoded.contains('.') {
        return None;
    }
    sanitize_file_name(&decoded)
}

pub(crate) fn classify_status(status: StatusCode) -> NetError {
    let msg = match status.canonical_reason() {
        Some(r) => format!("HTTP {} {r}", status.as_u16()),
        None => format!("HTTP {}", status.as_u16()),
    };
    let code = status.as_u16();
    if code == 408 || code == 429 || status.is_server_error() {
        NetError::Transient(msg)
    } else {
        NetError::Permanent(msg)
    }
}

pub(crate) fn classify_reqwest(e: &reqwest::Error) -> NetError {
    if e.is_builder() {
        return NetError::Permanent(format!("invalid request: {}", root_cause(e)));
    }
    if e.is_redirect() {
        return NetError::Permanent("too many redirects".into());
    }
    let msg = if e.is_timeout() {
        "connection timed out".to_string()
    } else if e.is_connect() {
        format!("could not connect to server: {}", root_cause(e))
    } else {
        format!("network error: {}", root_cause(e))
    };
    NetError::Transient(msg)
}

fn root_cause(e: &(dyn std::error::Error + 'static)) -> String {
    let mut cur = e;
    while let Some(src) = cur.source() {
        cur = src;
    }
    cur.to_string()
}

/// `bytes a-b/total` -> (a, b, Some(total)); `*` total -> None.
pub(crate) fn parse_content_range(v: &str) -> Option<(u64, u64, Option<u64>)> {
    let v = v.trim();
    let rest = v.strip_prefix("bytes").or_else(|| v.strip_prefix("Bytes"))?.trim_start();
    let (range, total) = rest.split_once('/')?;
    let (a, b) = range.trim().split_once('-')?;
    let a: u64 = a.trim().parse().ok()?;
    let b: u64 = b.trim().parse().ok()?;
    if b < a {
        return None;
    }
    let total = match total.trim() {
        "*" => None,
        t => Some(t.parse().ok()?),
    };
    Some((a, b, total))
}

/// RFC 6266 file name: `filename*` (RFC 5987 ext-value) wins over `filename`.
/// Returns the raw (unsanitized) name.
pub(crate) fn parse_content_disposition(v: &str) -> Option<String> {
    let params = split_params(v);
    if let Some((_, ext)) = params.iter().find(|(k, _)| k == "filename*") {
        if let Some(name) = decode_ext_value(ext) {
            if !name.trim().is_empty() {
                return Some(name);
            }
        }
    }
    params.into_iter().find(|(k, _)| k == "filename").map(|(_, v)| v).filter(|v| !v.trim().is_empty())
}

/// Parameters after the disposition type, keys lowercased, quoted strings unescaped.
fn split_params(v: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut chars = v.chars().peekable();
    // Skip disposition type.
    for c in chars.by_ref() {
        if c == ';' {
            break;
        }
    }
    loop {
        // key
        let mut key = String::new();
        while let Some(&c) = chars.peek() {
            chars.next();
            if c == '=' || c == ';' {
                if c == ';' {
                    key.clear();
                    continue;
                }
                break;
            }
            key.push(c);
        }
        let key = key.trim().to_ascii_lowercase();
        if key.is_empty() && chars.peek().is_none() {
            break;
        }
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        let mut val = String::new();
        if chars.peek() == Some(&'"') {
            chars.next();
            while let Some(c) = chars.next() {
                match c {
                    '\\' => {
                        if let Some(n) = chars.next() {
                            val.push(n);
                        }
                    }
                    '"' => break,
                    _ => val.push(c),
                }
            }
            // Skip to next ';'.
            for c in chars.by_ref() {
                if c == ';' {
                    break;
                }
            }
        } else {
            for c in chars.by_ref() {
                if c == ';' {
                    break;
                }
                val.push(c);
            }
            val = val.trim().to_string();
        }
        if !key.is_empty() {
            out.push((key, val));
        }
        if chars.peek().is_none() {
            break;
        }
    }
    out
}

/// RFC 5987: `charset'lang'pct-encoded`.
fn decode_ext_value(v: &str) -> Option<String> {
    let v = v.trim().trim_matches('"');
    let mut parts = v.splitn(3, '\'');
    let charset = parts.next()?.trim().to_ascii_lowercase();
    let _lang = parts.next()?;
    let encoded = parts.next()?;
    let bytes: Vec<u8> = percent_encoding::percent_decode_str(encoded).collect();
    Some(match charset.as_str() {
        "iso-8859-1" | "latin1" | "latin-1" => bytes.iter().map(|&b| b as char).collect(),
        _ => String::from_utf8_lossy(&bytes).into_owned(),
    })
}

/// Makes a server-suggested name a safe Windows file name (last path component only,
/// illegal/control chars -> '_', no trailing dots/spaces, no reserved device names).
pub(crate) fn sanitize_file_name(name: &str) -> Option<String> {
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let replaced: String =
        last.chars().map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c }).collect();
    let mut out = replaced.trim_start().trim_end_matches(['.', ' ']).to_string();
    if out.is_empty() || out.chars().all(|c| c == '.') {
        return None;
    }
    let device = out.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let numbered = device.len() == 4
        && (device.starts_with("COM") || device.starts_with("LPT"))
        && device.ends_with(|c: char| c.is_ascii_digit());
    if matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered {
        out.insert(0, '_');
    }
    if out.chars().count() > MAX_NAME_CHARS {
        let ext: String = match out.rfind('.') {
            Some(dot) if out.len() - dot <= 16 && dot > 0 => out[dot..].to_string(),
            _ => String::new(),
        };
        let keep = MAX_NAME_CHARS - ext.chars().count();
        let stem: String = out.chars().take(keep).collect();
        out = format!("{}{ext}", stem.trim_end_matches(['.', ' ']));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_disposition() {
        let p = parse_content_disposition;
        assert_eq!(p("attachment; filename=\"a b.zip\"").as_deref(), Some("a b.zip"));
        assert_eq!(p("attachment; filename=plain.txt").as_deref(), Some("plain.txt"));
        assert_eq!(p("attachment;filename=plain.txt ; size=3").as_deref(), Some("plain.txt"));
        assert_eq!(p(r#"attachment; filename="q\"uo\\te.bin""#).as_deref(), Some(r#"q"uo\te.bin"#));
        assert_eq!(
            p("attachment; filename=\"fallback.txt\"; filename*=UTF-8''%E2%82%AC%20rates.txt").as_deref(),
            Some("€ rates.txt")
        );
        assert_eq!(p("attachment; filename*=utf-8'en'na%C3%AFve.pdf; filename=x.pdf").as_deref(), Some("naïve.pdf"));
        assert_eq!(p("attachment; filename*=iso-8859-1''caf%E9.txt").as_deref(), Some("café.txt"));
        assert_eq!(p("attachment; FILENAME=\"semi;colon.txt\"").as_deref(), Some("semi;colon.txt"));
        assert_eq!(p("inline"), None);
        assert_eq!(p("attachment; filename=\"\""), None);
        assert_eq!(p("attachment; name=foo"), None);
        assert_eq!(p(""), None);
    }

    #[test]
    fn sanitizing() {
        let s = |n: &str| sanitize_file_name(n);
        assert_eq!(s("normal.zip").as_deref(), Some("normal.zip"));
        assert_eq!(s("../../etc/passwd").as_deref(), Some("passwd"));
        assert_eq!(s("C:\\Windows\\evil.exe").as_deref(), Some("evil.exe"));
        assert_eq!(s("a<b>c:d\"e|f?g*h.txt").as_deref(), Some("a_b_c_d_e_f_g_h.txt"));
        assert_eq!(s("tab\there.txt").as_deref(), Some("tab_here.txt"));
        assert_eq!(s("  name. . ").as_deref(), Some("name"));
        assert_eq!(s("con.txt").as_deref(), Some("_con.txt"));
        assert_eq!(s("LPT1").as_deref(), Some("_LPT1"));
        assert_eq!(s("console.log").as_deref(), Some("console.log"));
        assert_eq!(s(".."), None);
        assert_eq!(s("dir/"), None);
        assert_eq!(s(""), None);
        let long = format!("{}.tar.gz", "x".repeat(500));
        let out = s(&long).unwrap();
        assert_eq!(out.chars().count(), MAX_NAME_CHARS);
        assert!(out.ends_with(".gz"));
    }

    #[test]
    fn content_range() {
        assert_eq!(parse_content_range("bytes 0-0/1234"), Some((0, 0, Some(1234))));
        assert_eq!(parse_content_range("bytes 100-199/*"), Some((100, 199, None)));
        assert_eq!(parse_content_range("bytes 5-1/10"), None);
        assert_eq!(parse_content_range("items 0-1/2"), None);
        assert_eq!(parse_content_range("bytes */1234"), None);
    }

    #[test]
    fn status_classes() {
        assert!(matches!(classify_status(StatusCode::NOT_FOUND), NetError::Permanent(_)));
        assert!(matches!(classify_status(StatusCode::FORBIDDEN), NetError::Permanent(_)));
        assert!(matches!(classify_status(StatusCode::REQUEST_TIMEOUT), NetError::Transient(_)));
        assert!(matches!(classify_status(StatusCode::TOO_MANY_REQUESTS), NetError::Transient(_)));
        assert!(matches!(classify_status(StatusCode::BAD_GATEWAY), NetError::Transient(_)));
    }
}
