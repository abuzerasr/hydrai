//! Dashboard login: a signed, HttpOnly cookie instead of keeping the admin
//! token in the browser. Changing `HYDRAI_ADMIN_TOKEN` signs everyone out.

use axum::http::HeaderMap;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

pub const COOKIE: &str = "hydrai_session";
pub const TTL_SECS: i64 = 7 * 24 * 3600;

fn mac(admin_token: &str) -> Hmac<Sha256> {
    let key = Sha256::digest(format!("hydrai-session-v1:{admin_token}"));
    Hmac::new_from_slice(&key).expect("HMAC takes any key length")
}

/// `"<expiry>.<signature>"`, valid for [`TTL_SECS`].
pub fn issue(admin_token: &str, now: i64) -> String {
    let exp = now + TTL_SECS;
    let mut m = mac(admin_token);
    m.update(exp.to_string().as_bytes());
    format!("{exp}.{}", hex::encode(m.finalize().into_bytes()))
}

pub fn verify(admin_token: &str, value: &str, now: i64) -> bool {
    let Some((exp, sig)) = value.split_once('.') else { return false };
    let (Ok(exp_n), Ok(sig)) = (exp.parse::<i64>(), hex::decode(sig)) else {
        return false;
    };
    if exp_n <= now {
        return false;
    }
    let mut m = mac(admin_token);
    m.update(exp.as_bytes());
    m.verify_slice(&sig).is_ok()
}

/// The session cookie's value, if the request carries one.
pub fn from_headers(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all("cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|c| c.trim().split_once('='))
        .find(|(k, _)| *k == COOKIE)
        .map(|(_, v)| v.to_string())
}

/// `Set-Cookie` value. `secure` when the dashboard is reached over HTTPS.
pub fn set_cookie(value: &str, max_age: i64, secure: bool) -> String {
    format!(
        "{COOKIE}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{}",
        if secure { "; Secure" } else { "" }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issued_cookie_verifies_until_it_expires() {
        let c = issue("token-aaaaaaaaaaaaaaaaaaaaaaaa", 1000);
        assert!(verify("token-aaaaaaaaaaaaaaaaaaaaaaaa", &c, 1001));
        assert!(!verify("token-aaaaaaaaaaaaaaaaaaaaaaaa", &c, 1000 + TTL_SECS));
    }

    #[test]
    fn tampered_or_foreign_cookies_fail() {
        let c = issue("token-aaaaaaaaaaaaaaaaaaaaaaaa", 1000);
        assert!(!verify("another-token-bbbbbbbbbbbbbbbb", &c, 1001));
        let (_, sig) = c.split_once('.').unwrap();
        assert!(!verify("token-aaaaaaaaaaaaaaaaaaaaaaaa", &format!("99999999999.{sig}"), 1001));
        assert!(!verify("token-aaaaaaaaaaaaaaaaaaaaaaaa", "garbage", 1001));
        assert!(!verify("token-aaaaaaaaaaaaaaaaaaaaaaaa", "", 1001));
    }

    #[test]
    fn cookie_is_found_among_others() {
        let mut h = HeaderMap::new();
        h.insert("cookie", "a=1; hydrai_session=xyz.abc; b=2".parse().unwrap());
        assert_eq!(from_headers(&h).as_deref(), Some("xyz.abc"));
    }
}
