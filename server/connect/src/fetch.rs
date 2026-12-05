//! fetch a public web page for its text, safely. pricelab reads pricing pages a
//! person gives it, so this must never become a way to reach the server's own
//! network: https on port 443 only, every address the name resolves to must be
//! public, the connection is pinned to the address that was checked, redirects
//! are followed by hand and checked again, and the body is capped.

use anyhow::{anyhow, bail, Result};
use reqwest::Url;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

pub const MAX_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_REDIRECTS: usize = 5;
pub const MAX_TEXT: usize = 24_000;
const TIMEOUT: Duration = Duration::from_secs(12);
const UA: &str = "pricelab/0.2 (+https://github.com/wicolian/pricelab)";

pub struct Page {
    /// the url after redirects
    pub url: String,
    pub title: String,
    pub text: String,
}

fn v4_public(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || o[0] == 0
        || (o[0] == 100 && (o[1] & 0xc0) == 64) // 100.64.0.0/10, carrier nat and tailnets
        || (o[0] == 192 && o[1] == 0 && o[2] == 0)
        || (o[0] == 198 && (o[1] & 0xfe) == 18) // benchmarking
        || o[0] >= 240)
}

fn v6_public(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    if let Some(v4) = ip.to_ipv4_mapped() {
        return v4_public(v4);
    }
    // nat64 and 6to4 carry an ipv4 address inside
    if s[0] == 0x64 && s[1] == 0xff9b && s[2..6] == [0, 0, 0, 0] {
        return v4_public(Ipv4Addr::new((s[6] >> 8) as u8, s[6] as u8, (s[7] >> 8) as u8, s[7] as u8));
    }
    if s[0] == 0x2002 {
        return v4_public(Ipv4Addr::new((s[1] >> 8) as u8, s[1] as u8, (s[2] >> 8) as u8, s[2] as u8));
    }
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (s[0] & 0xfe00) == 0xfc00 // unique local
        || (s[0] & 0xffc0) == 0xfe80 // link local
        || (s[0] & 0xffc0) == 0xfec0 // old site local
        || (s[0] == 0x2001 && s[1] == 0x0db8) // documentation
        || s[0..6] == [0, 0, 0, 0, 0, 0]) // ipv4 compatible, deprecated
}

pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v4_public(v),
        IpAddr::V6(v) => v6_public(v),
    }
}

/// a url a person typed: tolerate a missing scheme and stray spaces, refuse anything but plain https
pub fn parse_url(input: &str) -> Result<Url> {
    let s = input.trim();
    if s.is_empty() {
        bail!("Enter a web address");
    }
    let s = if s.contains("://") { s.to_string() } else { format!("https://{s}") };
    let u = Url::parse(&s).map_err(|_| anyhow!("That is not a web address: {}", input.trim()))?;
    check_url(&u)?;
    Ok(u)
}

fn check_url(u: &Url) -> Result<()> {
    if u.scheme() != "https" {
        bail!("Use an https address. pricelab only reads pages over https");
    }
    if !u.username().is_empty() || u.password().is_some() {
        bail!("Leave the user name and password out of the address");
    }
    if u.port().is_some_and(|p| p != 443) {
        bail!("Use the normal https port. pricelab does not read other ports");
    }
    if u.host_str().is_none_or(|h| h.is_empty()) {
        bail!("The address has no host name");
    }
    Ok(())
}

/// resolve the host and refuse if any address is not public
async fn resolve(u: &Url) -> Result<SocketAddr> {
    let host = u.host_str().unwrap_or_default();
    let addrs: Vec<SocketAddr> = match host.trim_matches(['[', ']']).parse::<IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, 443)],
        Err(_) => tokio::time::timeout(Duration::from_secs(5), tokio::net::lookup_host((host, 443)))
            .await
            .map_err(|_| anyhow!("Looking up {host} took too long"))?
            .map_err(|_| anyhow!("Could not find {host}. Check the address"))?
            .collect(),
    };
    if addrs.is_empty() {
        bail!("Could not find {host}. Check the address");
    }
    if let Some(bad) = addrs.iter().find(|a| !is_public(a.ip())) {
        tracing::warn!("refused to fetch {host}: it resolves to {}", bad.ip());
        bail!("{host} points to a private network address, so pricelab will not read it");
    }
    Ok(addrs[0])
}

pub async fn fetch(input: &str) -> Result<Page> {
    let mut url = parse_url(input)?;
    let started = std::time::Instant::now();
    for _ in 0..=MAX_REDIRECTS {
        check_url(&url)?;
        let addr = resolve(&url).await?;
        let host = url.host_str().unwrap_or_default().to_string();
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .resolve(&host, addr)
            .connect_timeout(Duration::from_secs(5))
            .timeout(TIMEOUT.saturating_sub(started.elapsed()).max(Duration::from_secs(1)))
            .user_agent(UA)
            .build()?;
        let mut res = client
            .get(url.clone())
            .header("accept", "text/html,application/xhtml+xml,text/plain;q=0.9")
            .send()
            .await
            .map_err(|e| if e.is_timeout() { anyhow!("{host} did not answer in time") } else { anyhow!("Could not reach {host}") })?;
        let status = res.status();
        if status.is_redirection() {
            let loc = res.headers().get("location").and_then(|v| v.to_str().ok()).ok_or_else(|| anyhow!("{host} sent a redirect with no address"))?;
            url = url.join(loc).map_err(|_| anyhow!("{host} sent a redirect to a bad address"))?;
            continue;
        }
        if !status.is_success() {
            bail!("{host} answered {}. Check the address, or that the page is public", status.as_u16());
        }
        let ctype = res.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_ascii_lowercase();
        if !(ctype.is_empty() || ctype.contains("html") || ctype.contains("text/plain")) {
            bail!("That address is not a web page ({})", ctype.split(';').next().unwrap_or(""));
        }
        if res.content_length().is_some_and(|n| n as usize > MAX_BYTES) {
            bail!("The page is larger than 2 MB");
        }
        let mut body: Vec<u8> = vec![];
        while let Some(chunk) = res.chunk().await.map_err(|_| anyhow!("{host} stopped sending the page"))? {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_BYTES {
                bail!("The page is larger than 2 MB");
            }
        }
        let html = String::from_utf8_lossy(&body);
        let (title, text) = readable(&html);
        if text.trim().len() < 40 {
            bail!("The page has almost no text. If prices load with JavaScript, paste the address of a plain page, or enter the plans by hand");
        }
        return Ok(Page { url: url.to_string(), title, text });
    }
    bail!("The page redirects more than {MAX_REDIRECTS} times")
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest[..rest.len().min(12)].find(';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..end];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" | "#39" => Some('\''),
            "nbsp" | "#160" => Some(' '),
            "euro" => Some('€'),
            "pound" => Some('£'),
            "yen" => Some('¥'),
            "rsquo" | "lsquo" => Some('\''),
            "ldquo" | "rdquo" => Some('"'),
            "ndash" | "mdash" => Some('-'),
            "middot" | "bull" => Some('·'),
            "times" => Some('x'),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32),
            _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

const BLOCK: [&str; 24] = [
    "p", "div", "li", "ul", "ol", "h1", "h2", "h3", "h4", "h5", "h6", "tr", "td", "th", "br", "section", "article", "header", "footer",
    "table", "dt", "dd", "blockquote", "hr",
];

/// page title and readable text: scripts, styles and markup out, one block per line
pub fn readable(html: &str) -> (String, String) {
    let lower = html.to_ascii_lowercase();
    let mut out = String::new();
    let mut title = String::new();
    let mut i = 0;
    let b = html.as_bytes();
    while i < b.len() {
        if b[i] == b'<' {
            let end = match lower[i..].find('>') {
                Some(e) => i + e,
                None => break,
            };
            let tag = lower[i + 1..end].trim_start_matches('/');
            let name: String = tag.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
            if lower[i..].starts_with("<!--") {
                i = lower[i..].find("-->").map(|e| i + e + 3).unwrap_or(b.len());
                continue;
            }
            if matches!(name.as_str(), "script" | "style" | "noscript" | "svg" | "template" | "iframe") && !lower[i + 1..].starts_with('/') {
                let close = format!("</{name}");
                i = lower[end..].find(&close).map(|e| end + e).and_then(|e| lower[e..].find('>').map(|x| e + x + 1)).unwrap_or(b.len());
                continue;
            }
            if name == "title" && !lower[i + 1..].starts_with('/') {
                if let Some(e) = lower[end..].find("</title") {
                    title = decode_entities(html[end + 1..end + e].trim());
                    i = end + e;
                    continue;
                }
            }
            if BLOCK.contains(&name.as_str()) {
                out.push('\n');
            } else {
                out.push(' ');
            }
            i = end + 1;
        } else {
            let next = lower[i..].find('<').map(|e| i + e).unwrap_or(b.len());
            out.push_str(&html[i..next]);
            i = next;
        }
    }
    let text = decode_entities(&out);
    let mut lines: Vec<String> = vec![];
    for l in text.lines() {
        let l = l.split_whitespace().collect::<Vec<_>>().join(" ");
        if l.is_empty() {
            continue;
        }
        lines.push(l);
    }
    let mut text = lines.join("\n");
    if text.len() > MAX_TEXT {
        let mut cut = MAX_TEXT;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
    }
    (title.split_whitespace().collect::<Vec<_>>().join(" "), text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_and_internal_addresses_are_refused() {
        for ip in [
            "127.0.0.1", "10.1.2.3", "172.16.0.1", "192.168.1.1", "169.254.169.254", "100.100.1.1", "0.0.0.0", "::1", "fe80::1",
            "fd00::1", "::ffff:10.0.0.1", "::ffff:169.254.169.254", "64:ff9b::a9fe:a9fe", "2002:a9fe:a9fe::1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip} should be refused");
        }
        for ip in ["93.184.216.34", "1.1.1.1", "2606:4700:4700::1111"] {
            assert!(is_public(ip.parse().unwrap()), "{ip} should be allowed");
        }
    }

    #[test]
    fn only_plain_https_urls_pass() {
        assert!(parse_url("example.com/pricing").is_ok());
        assert!(parse_url("http://example.com").is_err());
        assert!(parse_url("https://user:pw@example.com").is_err());
        assert!(parse_url("https://example.com:8443/").is_err());
        assert!(parse_url("file:///etc/passwd").is_err());
    }

    #[tokio::test]
    async fn a_host_that_resolves_to_loopback_is_refused_before_any_request() {
        let e = fetch("https://localhost/pricing").await.err().unwrap().to_string();
        assert!(e.contains("private network"), "{e}");
    }
}
