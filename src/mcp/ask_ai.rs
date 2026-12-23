//! `ask_ai` — hand a self-contained prompt to another model.
//!
//! The idea comes from imaami/askai: a local model asks a second model for a
//! second opinion, and that other model sees only the prompt. The caller must
//! put every fact the answer needs inside `prompt`. This tool does not read
//! the tree, the conversation, or the filesystem for the upstream model.
//!
//! Jobs are in-memory. `ask` returns a job id immediately. `result` returns
//! the answer once the upstream call finishes, or says the job is still
//! running. `cancel` drops the handle.

use anyhow::Result;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

const JOB_TTL: Duration = Duration::from_secs(60 * 60);
const MAX_JOBS: usize = 64;
const MAX_PROMPT_CHARS: usize = 32_768;

enum JobState {
    Running,
    Done(String),
    Failed(String),
}

struct Job {
    created: Instant,
    state: JobState,
    /// Taken on cancel or on the first finished poll.
    cancel: Option<oneshot::Sender<()>>,
    result: Option<oneshot::Receiver<std::result::Result<String, String>>>,
}

fn jobs() -> &'static Mutex<HashMap<String, Job>> {
    static JOBS: OnceLock<Mutex<HashMap<String, Job>>> = OnceLock::new();
    JOBS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn prune(map: &mut HashMap<String, Job>) {
    let now = Instant::now();
    map.retain(|_, job| now.duration_since(job.created) < JOB_TTL);
    while map.len() > MAX_JOBS {
        let oldest = map
            .iter()
            .min_by_key(|(_, job)| job.created)
            .map(|(id, _)| id.clone());
        let Some(id) = oldest else { break };
        map.remove(&id);
    }
}

fn text_result(text: impl Into<String>) -> Value {
    json!({
        "content": [{ "type": "text", "text": text.into() }]
    })
}

fn arg<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params
        .get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
}

/// MCP tool definition. The description tells the caller the prompt is the
/// whole context the other model will see.
pub fn tool_definition() -> Value {
    json!({
        "name": "ask_ai",
        "description": "Ask another model for a second opinion (imaami/askai idea). The other model sees ONLY `prompt` and optional `system`. Put every fact the answer needs inside the prompt. action 'ask' returns a job id immediately. 'result' polls it. 'cancel' drops it. Upstream is OpenAI-compatible: ST_ASK_AI_URL (default http://127.0.0.1:11434/v1), ST_ASK_AI_MODEL or `model`, optional ST_ASK_AI_KEY.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["ask", "result", "cancel"],
                    "description": "ask starts a job. result polls it. cancel drops it.",
                    "default": "ask"
                },
                "prompt": {
                    "type": "string",
                    "description": "Self-contained question. The upstream model receives nothing else from this session."
                },
                "system": {
                    "type": "string",
                    "description": "Optional system instruction sent with the prompt."
                },
                "model": {
                    "type": "string",
                    "description": "Upstream model id. Defaults to ST_ASK_AI_MODEL or llama3.2."
                },
                "job": {
                    "type": "string",
                    "description": "Job id from action 'ask'. Required for result and cancel."
                }
            },
            "required": []
        }
    })
}

pub async fn handle(params: Option<Value>) -> Result<Value> {
    let params = params.unwrap_or_else(|| json!({}));
    match arg(&params, "action").unwrap_or("ask") {
        "ask" => ask(&params),
        "result" => poll(&params).await,
        "cancel" => cancel(&params),
        other => Ok(text_result(format!(
            "ask_ai: unknown action '{other}'. Use ask, result, or cancel."
        ))),
    }
}

fn ask(params: &Value) -> Result<Value> {
    let Some(prompt) = arg(params, "prompt") else {
        return Ok(text_result(
            "ask_ai: `prompt` is required. It must contain every fact the other model needs.",
        ));
    };
    if prompt.chars().count() > MAX_PROMPT_CHARS {
        return Ok(text_result(format!(
            "ask_ai: prompt is longer than {MAX_PROMPT_CHARS} characters. Shorten it."
        )));
    }

    let system = arg(params, "system").map(str::to_string);
    let model = arg(params, "model")
        .map(str::to_string)
        .or_else(|| std::env::var("ST_ASK_AI_MODEL").ok())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "llama3.2".to_string());
    let base = std::env::var("ST_ASK_AI_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:11434/v1".to_string());
    let key = std::env::var("ST_ASK_AI_KEY")
        .ok()
        .filter(|s| !s.is_empty());

    let mut messages = Vec::with_capacity(2);
    if let Some(system) = system {
        messages.push(json!({"role": "system", "content": system}));
    }
    messages.push(json!({"role": "user", "content": prompt}));

    let (cancel_tx, mut cancel_rx) = oneshot::channel::<()>();
    let (result_tx, result_rx) = oneshot::channel();
    tokio::spawn(async move {
        let call = crate::llm_client::call_openai_compatible_with_model(
            &base,
            key.as_deref(),
            &model,
            &messages,
        );
        let outcome = tokio::select! {
            _ = &mut cancel_rx => Err("cancelled".to_string()),
            result = call => result.map_err(|err| err.to_string()),
        };
        let _ = result_tx.send(outcome);
    });

    let id = uuid::Uuid::new_v4().simple().to_string();
    {
        let mut map = jobs().lock().unwrap_or_else(|poison| poison.into_inner());
        prune(&mut map);
        map.insert(
            id.clone(),
            Job {
                created: Instant::now(),
                state: JobState::Running,
                cancel: Some(cancel_tx),
                result: Some(result_rx),
            },
        );
    }

    Ok(text_result(format!(
        "ask_ai job {id} started. The other model sees only the prompt you sent. Poll with ask_ai {{\"action\":\"result\",\"job\":\"{id}\"}}."
    )))
}

async fn poll(params: &Value) -> Result<Value> {
    let Some(id) = arg(params, "job") else {
        return Ok(text_result("ask_ai: `job` is required for action result."));
    };

    let receiver = {
        let mut map = jobs().lock().unwrap_or_else(|poison| poison.into_inner());
        let Some(job) = map.get_mut(id) else {
            return Ok(text_result(format!("ask_ai: no job {id}.")));
        };
        match &job.state {
            JobState::Done(answer) => return Ok(text_result(answer.clone())),
            JobState::Failed(err) => return Ok(text_result(err.clone())),
            JobState::Running => {}
        }
        let Some(rx) = job.result.as_mut() else {
            return Ok(text_result(format!(
                "ask_ai job {id} has no result channel."
            )));
        };
        match rx.try_recv() {
            Ok(outcome) => {
                let (text, failed) = match outcome {
                    Ok(answer) => (answer, false),
                    Err(err) => (format!("ask_ai upstream error: {err}"), true),
                };
                job.state = if failed {
                    JobState::Failed(text.clone())
                } else {
                    JobState::Done(text.clone())
                };
                job.result = None;
                job.cancel = None;
                return Ok(text_result(text));
            }
            Err(oneshot::error::TryRecvError::Empty) => {
                return Ok(text_result(format!(
                    "ask_ai job {id} is still running. Poll again with action result."
                )));
            }
            Err(oneshot::error::TryRecvError::Closed) => job.result.take(),
        }
    };

    // The sender dropped without a value. Await confirms that, off the lock.
    if let Some(rx) = receiver {
        if let Ok(outcome) = rx.await {
            let (text, failed) = match outcome {
                Ok(answer) => (answer, false),
                Err(err) => (format!("ask_ai upstream error: {err}"), true),
            };
            if let Ok(mut map) = jobs().lock() {
                if let Some(job) = map.get_mut(id) {
                    job.state = if failed {
                        JobState::Failed(text.clone())
                    } else {
                        JobState::Done(text.clone())
                    };
                }
            }
            return Ok(text_result(text));
        }
    }
    Ok(text_result(format!(
        "ask_ai job {id} ended without an answer."
    )))
}

fn cancel(params: &Value) -> Result<Value> {
    let Some(id) = arg(params, "job") else {
        return Ok(text_result("ask_ai: `job` is required for action cancel."));
    };
    let mut map = jobs().lock().unwrap_or_else(|poison| poison.into_inner());
    match map.remove(id) {
        Some(job) => {
            if let Some(cancel) = job.cancel {
                let _ = cancel.send(());
            }
            Ok(text_result(format!("ask_ai job {id} cancelled.")))
        }
        None => Ok(text_result(format!("ask_ai: no job {id}."))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(value: &Value) -> String {
        value["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }

    #[tokio::test]
    async fn ask_requires_a_self_contained_prompt() {
        let missing = handle(Some(json!({"action": "ask"}))).await.unwrap();
        assert!(text_of(&missing).contains("prompt"));

        let blank = handle(Some(json!({"action": "ask", "prompt": ""})))
            .await
            .unwrap();
        assert!(text_of(&blank).contains("prompt"));
    }

    #[tokio::test]
    async fn unknown_job_and_cancel_are_explicit() {
        let missing = handle(Some(json!({"action": "result", "job": "nope"})))
            .await
            .unwrap();
        assert!(text_of(&missing).contains("no job"));

        let cancelled = handle(Some(json!({"action": "cancel"}))).await.unwrap();
        assert!(text_of(&cancelled).contains("job"));
    }

    #[tokio::test]
    async fn ask_returns_a_job_and_cancel_drops_it() {
        std::env::set_var("ST_ASK_AI_URL", "http://127.0.0.1:9/v1");
        let started = handle(Some(json!({
            "action": "ask",
            "prompt": "Reply with the single word pong.",
            "system": "You only see this prompt."
        })))
        .await
        .unwrap();
        let text = text_of(&started);
        let id = text.split_whitespace().nth(2).expect("job id").to_string();
        assert!(text.contains("sees only the prompt"));

        let dropped = handle(Some(json!({"action": "cancel", "job": id})))
            .await
            .unwrap();
        assert!(text_of(&dropped).contains("cancelled"));
        std::env::remove_var("ST_ASK_AI_URL");
    }
}
