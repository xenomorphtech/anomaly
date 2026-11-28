//! The adjutant's model backend when it is not codex: one OpenAI-style
//! `/chat/completions` call per message, made on a thread.
//!
//! Default: z.ai's coding endpoint with `glm-5.4`. Codex can't talk to z.ai
//! (codex dropped the chat wire api and z.ai has no `/responses`), so the daemon
//! speaks to it directly. There is no server-side thread: the engine rebuilds
//! the conversation from the chat transcript each time (`adjutant::messages`).
//!
//! Env (daemon):
//!   COMMANDER_ADJUTANT        zai (default) | codex
//!   COMMANDER_ADJUTANT_MODEL  glm-5.4
//!   COMMANDER_ADJUTANT_URL    https://api.z.ai/api/coding/paas/v4
//!   ZAI_API_KEY               the key; else read from ~/.config/commander/zai_api_key
//! The key file is read on every message, so it can be rotated without a restart.

use std::time::Duration;

pub const DEFAULT_URL: &str = "https://api.z.ai/api/coding/paas/v4";
pub const DEFAULT_MODEL: &str = "glm-5.4";
/// a long answer with reasoning can take a while; halt is the way out sooner
const TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Backend {
    Codex,
    Api { url: String, model: String },
}

impl Backend {
    pub fn from_env() -> Backend {
        let pick = std::env::var("COMMANDER_ADJUTANT").unwrap_or_default();
        if pick.trim().eq_ignore_ascii_case("codex") {
            return Backend::Codex;
        }
        let var = |k: &str, d: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty()).unwrap_or_else(|| d.into());
        Backend::Api {
            url: var("COMMANDER_ADJUTANT_URL", DEFAULT_URL).trim_end_matches('/').to_string(),
            model: var("COMMANDER_ADJUTANT_MODEL", DEFAULT_MODEL),
        }
    }

    /// short name for the chat room header and /state
    pub fn label(&self) -> String {
        match self {
            Backend::Codex => "codex".into(),
            Backend::Api { url, model } if url.contains("z.ai") => format!("z.ai {}", model),
            Backend::Api { model, .. } => model.clone(),
        }
    }
}

pub fn key_path() -> Option<std::path::PathBuf> {
    Some(std::path::PathBuf::from(std::env::var("HOME").ok()?).join(".config/commander/zai_api_key"))
}

/// the api key: ZAI_API_KEY, else the key file
pub fn api_key() -> Result<String, String> {
    if let Ok(k) = std::env::var("ZAI_API_KEY") {
        if !k.trim().is_empty() {
            return Ok(k.trim().to_string());
        }
    }
    let path = key_path().ok_or("HOME is not set")?;
    match std::fs::read_to_string(&path) {
        Ok(k) if !k.trim().is_empty() => Ok(k.trim().to_string()),
        _ => Err(format!("no z.ai api key: set ZAI_API_KEY or write it to {}", path.display())),
    }
}

pub struct Reply {
    pub text: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
}

/// one blocking completion. `messages` are (role, content), roles
/// system / user / assistant.
pub fn complete(url: &str, model: &str, key: &str, messages: &[(&'static str, String)]) -> Result<Reply, String> {
    let body = serde_json::json!({
        "model": model,
        "messages": messages.iter().map(|(r, c)| serde_json::json!({ "role": r, "content": c })).collect::<Vec<_>>(),
        "stream": false,
    });
    let agent = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(10)).timeout(TIMEOUT).build();
    let resp = agent
        .post(&format!("{}/chat/completions", url))
        .set("Authorization", &format!("Bearer {}", key))
        .set("Content-Type", "application/json")
        .send_string(&body.to_string());
    let v: serde_json::Value = match resp {
        Ok(r) => {
            let raw = r.into_string().map_err(|e| format!("{}: {}", model, e))?;
            serde_json::from_str(&raw).map_err(|e| format!("{}: bad response: {}", model, e))?
        }
        Err(ureq::Error::Status(code, r)) => {
            let raw = r.into_string().unwrap_or_default();
            let msg = serde_json::from_str::<serde_json::Value>(&raw)
                .ok()
                .and_then(|v| v["error"]["message"].as_str().map(String::from))
                .unwrap_or(raw);
            return Err(format!("{} HTTP {}: {}", model, code, msg.chars().take(200).collect::<String>()));
        }
        Err(e) => return Err(format!("{}: {}", model, e)),
    };
    let text = v["choices"][0]["message"]["content"].as_str().unwrap_or("").to_string();
    if text.trim().is_empty() {
        let why = v["choices"][0]["finish_reason"].as_str().unwrap_or("no content");
        return Err(format!("{} returned an empty answer ({})", model, why));
    }
    let u = &v["usage"];
    Ok(Reply {
        text,
        input_tokens: u["prompt_tokens"].as_i64().unwrap_or(0),
        output_tokens: u["completion_tokens"].as_i64().unwrap_or(0),
    })
}
