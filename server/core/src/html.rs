// SPDX-License-Identifier: Apache-2.0
//! html to plain text: the page title and readable text, with scripts, styles and markup out

/// the most page text kept, in bytes
pub const MAX_TEXT: usize = 24_000;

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
