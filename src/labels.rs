//! Display names of models ("DeepSeek V4.1 Flash Uncensored") from the
//! providers' own model lists; the id stays what requests use.

use std::collections::BTreeMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};

use crate::app::AppState;
use crate::model::ApiKind;

type Labels = BTreeMap<String, String>;
static CACHE: LazyLock<Mutex<Option<(Instant, Labels)>>> = LazyLock::new(|| Mutex::new(None));

pub fn routes() -> Router<AppState> {
    Router::new().route("/model-labels", get(labels))
}

/// "id" + "(web)"-style suffixes trimmed; `None` when it says nothing new.
fn clean(id: &str, name: &str) -> Option<String> {
    let n = name.trim().trim_end_matches("(web)").trim();
    (!n.is_empty() && !n.eq_ignore_ascii_case(id)).then(|| n.to_string())
}

async fn fetch(state: &AppState) -> Labels {
    let providers = state.store.providers().await.unwrap_or_default();
    let jobs = providers.into_iter().filter(|p| p.enabled).map(|p| {
        let http = state.http.clone();
        async move {
            let mut rb = http
                .get(format!("{}/models", p.base_url.trim_end_matches('/')))
                .timeout(Duration::from_secs(6));
            match (p.kind, p.api_key.as_deref()) {
                (ApiKind::Openai, Some(k)) => rb = rb.bearer_auth(k),
                (ApiKind::Anthropic, k) => {
                    if let Some(k) = k {
                        rb = rb.header("x-api-key", k);
                    }
                    rb = rb.header("anthropic-version", "2023-06-01");
                }
                _ => {}
            }
            let v: serde_json::Value = match rb.send().await {
                Ok(r) if r.status().is_success() => r.json().await.unwrap_or_default(),
                _ => return vec![],
            };
            v["data"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| {
                    let id = m["id"].as_str()?;
                    let name = m["name"].as_str().or(m["display_name"].as_str())?;
                    clean(id, name).map(|n| (format!("{}/{id}", p.name), n))
                })
                .collect::<Vec<_>>()
        }
    });
    futures_util::future::join_all(jobs).await.into_iter().flatten().collect()
}

async fn labels(State(s): State<AppState>) -> Json<Labels> {
    if let Some((at, l)) = CACHE.lock().unwrap().as_ref() {
        if at.elapsed() < Duration::from_secs(1800) {
            return Json(l.clone());
        }
    }
    let l = fetch(&s).await;
    *CACHE.lock().unwrap() = Some((Instant::now(), l.clone()));
    Json(l)
}

#[cfg(test)]
mod tests {
    use super::clean;

    #[test]
    fn display_names_only_when_they_add_something() {
        assert_eq!(
            clean("deepseek-v4-1-flash-free", "DeepSeek V4.1 Flash Uncensored (web)").as_deref(),
            Some("DeepSeek V4.1 Flash Uncensored")
        );
        assert_eq!(clean("gpt-x", "gpt-x"), None);
        assert_eq!(clean("a", " (web)"), None);
    }
}
