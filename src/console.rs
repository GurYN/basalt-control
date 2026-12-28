//! The console Basalt serves itself (live speeds, chat, requests, config editor), relayed on a port of its own so the
//! control page can show it in a frame: the relay adds the API key, so the console never shows its lock screen, and a
//! session cookie handed out by the authenticated API stands for the control token. A port of its own keeps the console's
//! scripts in another origin than the control page, away from the control token the page keeps.

use crate::St;
use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const COOKIE: &str = "bc_console";
const LIFE: Duration = Duration::from_secs(12 * 3600);

#[derive(Default)]
pub struct Sessions(Mutex<Vec<(String, Instant)>>);

impl Sessions {
    /// A new session id, for the cookie.
    pub fn open(&self) -> String {
        let mut b = [0u8; 32];
        getrandom::fill(&mut b).expect("no system randomness");
        let id: String = b.iter().map(|x| format!("{x:02x}")).collect();
        let mut l = self.0.lock().unwrap();
        l.retain(|(_, t)| t.elapsed() < LIFE);
        if l.len() >= 32 {
            l.remove(0);
        }
        l.push((id.clone(), Instant::now()));
        id
    }

    pub fn valid(&self, id: &str) -> bool {
        self.0.lock().unwrap().iter().any(|(s, t)| {
            t.elapsed() < LIFE
                && s.len() == id.len()
                && s.bytes().zip(id.bytes()).fold(0u8, |a, (x, y)| a | (x ^ y)) == 0
        })
    }
}

/// The value of our cookie in a Cookie header.
pub fn cookie_of(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|p| {
            p.trim()
                .strip_prefix(COOKIE)
                .and_then(|r| r.strip_prefix('='))
        })
}

/// "host" of "host:port", brackets of an IPv6 literal kept.
fn host_name(host: &str) -> &str {
    match host.rfind(':') {
        Some(i) if !host[i..].contains(']') => &host[..i],
        _ => host,
    }
}

fn page(status: StatusCode, text: &str) -> Response {
    let html = format!(
        "<!doctype html><meta charset=\"utf-8\"><body style=\"margin:0;background:#14161a;color:#9aa3b2;font:14px system-ui;display:flex;align-items:center;justify-content:center;height:100vh\"><div>{text}</div>"
    );
    (
        status,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        html,
    )
        .into_response()
}

pub fn router(app: St) -> Router {
    Router::new().fallback(relay).with_state(app)
}

async fn relay(State(app): State<St>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    if !cookie_of(&parts.headers).is_some_and(|id| app.console.valid(id)) {
        return page(
            StatusCode::UNAUTHORIZED,
            crate::i18n::pick(
                "Session missing or expired: open the console from the \"Console\" tab of Basalt Control.",
                "Session absente ou expirée: ouvrir la console depuis l'onglet « Console » de Basalt Control.",
            ),
        );
    }
    let host = parts
        .headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !matches!(parts.method, Method::GET | Method::HEAD) {
        // A page of another site must not act through the cookie: a request that changes something comes from the console itself.
        let origin = parts
            .headers
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok());
        if origin.is_some_and(|o| o.split_once("://").map(|(_, h)| h) != Some(host)) {
            return page(
                StatusCode::FORBIDDEN,
                crate::i18n::pick(
                    "Request from another origin refused.",
                    "Requête d'une autre origine refusée.",
                ),
            );
        }
    }
    let Ok(bytes) = axum::body::to_bytes(body, 256 << 20).await else {
        return page(
            StatusCode::PAYLOAD_TOO_LARGE,
            crate::i18n::pick("Request too large.", "Requête trop volumineuse."),
        );
    };
    let path = parts
        .uri
        .path_and_query()
        .map(|p| p.as_str())
        .unwrap_or("/");
    let key = std::fs::read_to_string(app.api_key_file())
        .map(|k| k.trim().to_string())
        .unwrap_or_else(|_| app.basalt_key().to_string());
    let mut out = app
        .http
        .request(parts.method.clone(), app.basalt_url(path))
        .bearer_auth(key);
    for name in [
        header::CONTENT_TYPE,
        header::ACCEPT,
        header::ACCEPT_LANGUAGE,
    ] {
        if let Some(v) = parts.headers.get(&name) {
            out = out.header(name, v);
        }
    }
    if !bytes.is_empty() {
        out = out.body(bytes);
    }
    // No overall time limit: the state and log streams stay open, a reply streams for minutes.
    let resp = match out.send().await {
        Ok(r) => r,
        Err(_) => {
            return page(
                StatusCode::BAD_GATEWAY,
                crate::i18n::pick(
                    "Basalt is not responding: stopped, or still starting. Start a profile from the dashboard.",
                    "Basalt ne répond pas: arrêté, ou encore en démarrage. Lancer un profil depuis le tableau de bord.",
                ),
            );
        }
    };
    let mut answer = Response::builder().status(resp.status().as_u16());
    for name in [
        header::CONTENT_TYPE,
        header::CACHE_CONTROL,
        header::CONTENT_DISPOSITION,
        header::LOCATION,
    ] {
        if let Some(v) = resp.headers().get(&name) {
            answer = answer.header(name, v);
        }
    }
    // Only the control page of this machine may frame the console.
    let main_port = app.cfg.listen.rsplit(':').next().unwrap_or("8787");
    let ancestors = format!("frame-ancestors http://{}:{main_port}", host_name(host));
    if let Ok(v) = HeaderValue::from_str(&ancestors) {
        answer = answer.header(header::CONTENT_SECURITY_POLICY, v);
    }
    answer
        .body(Body::from_stream(resp.bytes_stream()))
        .unwrap_or_else(|_| {
            page(
                StatusCode::BAD_GATEWAY,
                crate::i18n::pick("Unreadable response.", "Réponse illisible."),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sessions_and_cookies() {
        let s = Sessions::default();
        let id = s.open();
        assert!(s.valid(&id));
        assert!(!s.valid("nope"));
        assert!(!s.valid(&id[1..]));
        let mut h = HeaderMap::new();
        h.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("a=b; {COOKIE}={id}; c=d")).unwrap(),
        );
        assert_eq!(cookie_of(&h), Some(id.as_str()));
        assert_eq!(host_name("192.168.1.20:8788"), "192.168.1.20");
        assert_eq!(host_name("desktop"), "desktop");
        assert_eq!(host_name("[::1]:8788"), "[::1]");
    }
}
