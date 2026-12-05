//! stripe webhook signatures

/// verify a stripe webhook signature (t=...,v1=...) with the endpoint secret
pub fn verify_webhook(secret: &str, header: &str, body: &[u8]) -> bool {
    use hmac::{Hmac, KeyInit, Mac};
    let mut t = None;
    let mut sigs = vec![];
    for part in header.split(',') {
        match part.split_once('=') {
            Some(("t", v)) => t = Some(v.to_string()),
            Some(("v1", v)) => sigs.push(v.to_string()),
            _ => {}
        }
    }
    let Some(t) = t else { return false };
    if let Ok(ts) = t.parse::<i64>() {
        if (chrono::Utc::now().timestamp() - ts).abs() > 300 {
            return false;
        }
    }
    let Ok(mut mac) = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()) else { return false };
    mac.update(t.as_bytes());
    mac.update(b".");
    mac.update(body);
    let expected = hex::encode(mac.finalize().into_bytes());
    sigs.iter().any(|s| constant_eq(s.as_bytes(), expected.as_bytes()))
}

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::verify_webhook;
    use hmac::{Hmac, KeyInit, Mac};

    /// stripe's scheme: v1 = hex(hmac_sha256(secret, "{t}.{body}"))
    fn header(secret: &str, t: i64, body: &[u8]) -> String {
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(format!("{t}.").as_bytes());
        mac.update(body);
        format!("t={t},v1={}", hex::encode(mac.finalize().into_bytes()))
    }

    #[test]
    fn webhook_signature_gates_credit_grants() {
        let body = br#"{"type":"checkout.session.completed"}"#;
        let now = chrono::Utc::now().timestamp();
        assert!(verify_webhook("whsec_a", &header("whsec_a", now, body), body));
        // forged: other secret, edited body, replayed old event, no signature
        assert!(!verify_webhook("whsec_a", &header("whsec_b", now, body), body));
        assert!(!verify_webhook("whsec_a", &header("whsec_a", now, body), br#"{"type":"x"}"#));
        assert!(!verify_webhook("whsec_a", &header("whsec_a", now - 3600, body), body));
        assert!(!verify_webhook("whsec_a", &format!("t={now}"), body));
    }
}
