use crate::error::{AppError, AppResult};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, ACCEPT_LANGUAGE, CONTENT_TYPE, USER_AGENT};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use url::Url;

pub const MAX_FETCH_BYTES: usize = 50 * 1024 * 1024; // 50 MB

const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

#[derive(Debug, Clone)]
pub struct FetchedUrl {
    pub final_url: String,
    pub content_type: String,
    pub charset: Option<String>,
    pub bytes: Vec<u8>,
}

/// DNS resolver that rejects private, loopback, link-local, and reserved IP ranges
/// to prevent SSRF across both initial requests and HTTP redirects.
struct SsrfSafeResolver;

impl Resolve for SsrfSafeResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let resolved: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?
                .collect();

            if resolved.is_empty() {
                return Err(Box::new(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("Could not resolve host '{host}'"),
                )) as Box<dyn std::error::Error + Send + Sync>);
            }

            for addr in &resolved {
                if !is_public_ip(addr.ip()) {
                    return Err(Box::new(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("Access to non-public network address for host '{host}' is blocked"),
                    )) as Box<dyn std::error::Error + Send + Sync>);
                }
            }

            let addrs: Addrs = Box::new(resolved.into_iter());
            Ok(addrs)
        })
    }
}

pub(crate) fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    if ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
    {
        return false;
    }

    let [a, b, _, _] = ip.octets();
    // 0.0.0.0/8 ("this network")
    if a == 0 {
        return false;
    }
    // 100.64.0.0/10 (Carrier-grade NAT / shared address space)
    if a == 100 && (b & 0xc0) == 64 {
        return false;
    }
    // 198.18.0.0/15 (Benchmarking)
    if a == 198 && (b & 0xfe) == 18 {
        return false;
    }
    // 240.0.0.0/4 (Reserved for future use)
    if a >= 240 {
        return false;
    }
    true
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_public_ipv4(v4);
    }
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    let segs = ip.segments();
    // fc00::/7 (Unique Local Addresses)
    if (segs[0] & 0xfe00) == 0xfc00 {
        return false;
    }
    // fe80::/10 (Link-Local)
    if (segs[0] & 0xffc0) == 0xfe80 {
        return false;
    }
    // 2001:db8::/32 (Documentation)
    if segs[0] == 0x2001 && segs[1] == 0x0db8 {
        return false;
    }
    true
}

pub fn build_http_client(allow_private_ips: bool) -> anyhow::Result<reqwest::Client> {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(BROWSER_USER_AGENT));
    headers.insert(
        ACCEPT,
        HeaderValue::from_static(
            "text/html,application/xhtml+xml,application/xml;q=0.9,application/pdf,*/*;q=0.8",
        ),
    );
    headers.insert(
        ACCEPT_LANGUAGE,
        HeaderValue::from_static("es-ES,es;q=0.9,en-US;q=0.8,en;q=0.7"),
    );

    let redirect_policy = if allow_private_ips {
        reqwest::redirect::Policy::limited(10)
    } else {
        reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 10 {
                return attempt.error("too many redirects");
            }
            if let Err(msg) = validate_url_host(attempt.url(), false) {
                return attempt.error(msg);
            }
            attempt.follow()
        })
    };

    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .redirect(redirect_policy)
        .default_headers(headers);

    if !allow_private_ips {
        builder = builder.dns_resolver(Arc::new(SsrfSafeResolver));
    }

    Ok(builder.build()?)
}

fn validate_url_host(parsed: &Url, allow_private_ips: bool) -> Result<(), String> {
    if !matches!(parsed.scheme(), "https" | "http") {
        return Err("Only HTTP(S) URLs are supported".to_string());
    }
    let Some(host) = parsed.host() else {
        return Err("URL must include a valid host".to_string());
    };

    if !allow_private_ips {
        match host {
            url::Host::Ipv4(v4) if !is_public_ipv4(v4) => {
                return Err(format!(
                    "Access to non-public IP address '{v4}' is blocked"
                ));
            }
            url::Host::Ipv6(v6) if !is_public_ipv6(v6) => {
                return Err(format!(
                    "Access to non-public IP address '{v6}' is blocked"
                ));
            }
            url::Host::Domain(domain)
                if domain.eq_ignore_ascii_case("localhost")
                    || domain.to_ascii_lowercase().ends_with(".localhost") =>
            {
                return Err(format!("Access to local host '{domain}' is blocked"));
            }
            _ => {}
        }
    }

    Ok(())
}

pub async fn fetch_url(
    client: &reqwest::Client,
    raw_url: &str,
    allow_private_ips: bool,
) -> AppResult<FetchedUrl> {
    let parsed = Url::parse(raw_url.trim())
        .map_err(|e| AppError::BadRequest(format!("Invalid URL: {e}")))?;

    validate_url_host(&parsed, allow_private_ips).map_err(AppError::BadRequest)?;

    let mut resp = client
        .get(parsed)
        .send()
        .await
        .map_err(|e| AppError::Internal(anyhow::anyhow!("Could not fetch URL: {e}")))?;

    let status = resp.status();
    if !status.is_success() {
        return Err(AppError::Internal(anyhow::anyhow!(
            "Remote server returned HTTP {status}"
        )));
    }

    if let Some(len) = resp.content_length()
        && len as usize > MAX_FETCH_BYTES
    {
        return Err(AppError::Internal(anyhow::anyhow!(
            "Remote resource exceeds the 50MB size limit"
        )));
    }

    let final_url = resp.url().to_string();
    let (content_type, charset) = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(parse_content_type_header)
        .unwrap_or_default();

    let mut bytes = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| AppError::Internal(anyhow::anyhow!("Error reading response body: {e}")))?
    {
        if bytes.len().saturating_add(chunk.len()) > MAX_FETCH_BYTES {
            return Err(AppError::Internal(anyhow::anyhow!(
                "Remote resource exceeds the 50MB size limit"
            )));
        }
        bytes.extend_from_slice(&chunk);
    }

    Ok(FetchedUrl {
        final_url,
        content_type,
        charset,
        bytes,
    })
}

pub fn parse_content_type_header(header: &str) -> (String, Option<String>) {
    let mut parts = header.split(';');
    let mime = parts
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    let mut charset = None;
    for param in parts {
        let trimmed = param.trim();
        if let Some((key, val)) = trimmed.split_once('=')
            && key.trim().eq_ignore_ascii_case("charset")
        {
            let cleaned = val.trim().trim_matches('"').trim_matches('\'');
            if !cleaned.is_empty() {
                charset = Some(cleaned.to_string());
            }
        }
    }

    (mime, charset)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssrf_ip_check_blocks_private_and_allows_public() {
        assert!(!is_public_ip(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert!(!is_public_ip(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))));
        assert!(!is_public_ip(IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1))));
        assert!(!is_public_ip(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1))));
        assert!(!is_public_ip(IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254))));
        assert!(!is_public_ip(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1))));
        assert!(!is_public_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)));
        assert!(!is_public_ip(IpAddr::V6("fc00::1".parse().unwrap())));
        assert!(!is_public_ip(IpAddr::V6("fe80::1".parse().unwrap())));
        assert!(!is_public_ip(IpAddr::V6("::ffff:127.0.0.1".parse().unwrap())));

        assert!(is_public_ip(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))));
        assert!(is_public_ip(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1))));
        assert!(is_public_ip(IpAddr::V6("2606:4700:4700::1111".parse().unwrap())));
    }

    #[test]
    fn parses_content_type_and_charset() {
        assert_eq!(
            parse_content_type_header("text/html; charset=\"UTF-8\""),
            ("text/html".to_string(), Some("UTF-8".to_string()))
        );
        assert_eq!(
            parse_content_type_header("application/pdf"),
            ("application/pdf".to_string(), None)
        );
    }
}
