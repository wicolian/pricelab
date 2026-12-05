//! keep keys out of text: errors and messages that came back from a service can echo a key

/// hide anything that looks like a key in text that came back from a service
pub fn redact(s: &str) -> String {
    // split into runs of key-like characters, so a key after "=", a quote or a new line is caught too
    let is_tok = |c: char| c.is_ascii_alphanumeric() || "_-*".contains(c);
    let mut out = String::with_capacity(s.len());
    let mut tok = String::new();
    let flush = |tok: &mut String, out: &mut String| {
        if looks_like_key(tok) {
            out.push_str("[key hidden]");
        } else {
            out.push_str(tok);
        }
        tok.clear();
    };
    for c in s.chars() {
        if is_tok(c) {
            tok.push(c);
        } else {
            flush(&mut tok, &mut out);
            out.push(c);
        }
    }
    flush(&mut tok, &mut out);
    out
}

fn looks_like_key(t: &str) -> bool {
    const PREFIXES: [&str; 9] = ["sk-", "sk_", "rk_", "rkcs_", "vck_", "pk_", "whsec_", "sess-", "key-"];
    if t.len() < 12 {
        return false;
    }
    if t.contains("_test_") || t.contains("_live_") || PREFIXES.iter().any(|p| t.starts_with(p)) {
        return true;
    }
    // a long random-looking token (hex or base64-ish keys with no known prefix)
    let digits = t.chars().filter(|c| c.is_ascii_digit()).count();
    let letters = t.chars().filter(|c| c.is_ascii_alphabetic()).count();
    t.len() >= 32 && digits >= 4 && letters >= 4
}

/// a proxy address with a user name or password in it would put that secret in the config and in messages
pub fn has_userinfo(url: &str) -> bool {
    url.split("//").nth(1).unwrap_or(url).split('/').next().unwrap_or("").contains('@')
}
