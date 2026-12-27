use super::{BackendError, Progress, Result, check, isolation::Process, rpc::Rpc};
use crate::provider::Encoded;
use a206_core::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tokio::sync::mpsc;
struct Turn {
    thread: String,
    id: Option<String>,
    messages: BTreeMap<String, String>,
    order: Vec<String>,
    complete: Option<bool>,
    usage: Usage,
    progress: mpsc::Sender<Progress>,
}
impl Turn {
    async fn receive(&mut self, rpc: &mut Rpc) -> Result<Value> {
        let value = rpc.receive().await?;
        if let Some(method) = value.get("method").and_then(Value::as_str) {
            if let Some(id) = value.get("id") {
                // Never grant escalation, install tools, answer credentials or widen the OS sandbox.
                let response = if matches!(
                    method,
                    "item/commandExecution/requestApproval" | "item/fileChange/requestApproval"
                ) {
                    json!({"id": id, "result": {"decision": "decline"}})
                } else {
                    json!({"id": id, "error": {"code": -32601, "message": "Unsupported backend request"}})
                };
                rpc.send(response).await?;
                // Progress is advisory: a full or closed channel only drops an update.
                self.progress
                    .try_send(Progress::Activity(
                        "Backend permission request denied".into(),
                    ))
                    .ignore();
            } else {
                self.notification(method, value.get("params").unwrap_or(&Value::Null))?;
            }
        }
        Ok(value)
    }
    fn notification(&mut self, method: &str, params: &Value) -> Result<()> {
        if params.get("threadId").and_then(Value::as_str) != Some(self.thread.as_str()) {
            return Ok(());
        }
        if let Some(id) = &self.id {
            if params
                .get("turnId")
                .and_then(Value::as_str)
                .is_some_and(|v| v != id)
            {
                return Ok(());
            }
            if params
                .pointer("/turn/id")
                .and_then(Value::as_str)
                .is_some_and(|v| v != id)
            {
                return Ok(());
            }
        }
        match method {
            "item/agentMessage/delta" => {
                let id =
                    params
                        .get("itemId")
                        .and_then(Value::as_str)
                        .ok_or(BackendError::Malformed(
                            "backend text omitted its item identifier",
                        ))?;
                let delta = params
                    .get("delta")
                    .and_then(Value::as_str)
                    .ok_or(BackendError::Malformed("backend text omitted its delta"))?;
                check(
                    self.messages.len() < 256 || self.messages.contains_key(id),
                    BackendError::Malformed("too many backend messages"),
                )?;
                if !self.messages.contains_key(id) {
                    self.order.push(id.into());
                }
                self.messages.entry(id.into()).or_default().push_str(delta);
                self.publish()?;
            }
            "item/completed"
                if params.pointer("/item/type").and_then(Value::as_str) == Some("agentMessage") =>
            {
                let id = params.pointer("/item/id").and_then(Value::as_str).ok_or(
                    BackendError::Malformed("backend item omitted its identifier"),
                )?;
                let text = params
                    .pointer("/item/text")
                    .and_then(Value::as_str)
                    .ok_or(BackendError::Malformed("backend item omitted its text"))?;
                check(
                    self.messages.len() < 256 || self.messages.contains_key(id),
                    BackendError::Malformed("too many backend messages"),
                )?;
                if !self.messages.contains_key(id) {
                    self.order.push(id.into());
                }
                self.messages.insert(id.into(), text.into());
                self.publish()?;
            }
            "item/started" => {
                if let Some(kind) = params
                    .pointer("/item/type")
                    .and_then(Value::as_str)
                    .filter(|s| s.len() <= 128 && !s.chars().any(char::is_control))
                {
                    // Progress is advisory: a full or closed channel only drops an update.
                    self.progress
                        .try_send(Progress::Activity(format!("Codex: {kind}")))
                        .ignore();
                }
            }
            "thread/tokenUsage/updated" => {
                self.usage.input_tokens = params
                    .pointer("/tokenUsage/last/inputTokens")
                    .and_then(Value::as_u64);
                self.usage.output_tokens = params
                    .pointer("/tokenUsage/last/outputTokens")
                    .and_then(Value::as_u64);
            }
            "turn/completed" => {
                self.complete = Some(
                    params.pointer("/turn/status").and_then(Value::as_str) == Some("completed"),
                );
            }
            _ => {}
        }
        Ok(())
    }
    fn text(&self) -> String {
        self.order
            .iter()
            .filter_map(|id| self.messages.get(id))
            .cloned()
            .collect::<Vec<_>>()
            .join("\n\n")
    }
    fn publish(&self) -> Result<()> {
        let text = self.text();
        check(text.len() <= 128 * 1024, BackendError::MessageTooLarge)?;
        // Progress is advisory: a full or closed channel only drops an update.
        self.progress.try_send(Progress::Text(text)).ignore();
        Ok(())
    }
    async fn request(
        &mut self,
        rpc: &mut Rpc,
        id: u64,
        method: &'static str,
        params: Value,
    ) -> Result<Value> {
        rpc.send(json!({"id": id, "method": method, "params": params}))
            .await?;
        loop {
            let value = self.receive(rpc).await?;
            if value.get("id").and_then(Value::as_u64) == Some(id) && value.get("method").is_none()
            {
                check(
                    value.get("error").is_none(),
                    BackendError::Rejected { method },
                )?;
                return value
                    .get("result")
                    .cloned()
                    .ok_or(BackendError::Malformed("Codex response omitted its result"));
            }
        }
    }
}
pub async fn run(
    process: &mut Process,
    thread: &Thread,
    prompt: &str,
    input: &str,
    images: &[Encoded],
    progress: mpsc::Sender<Progress>,
) -> Result<(String, Usage)> {
    let mut rpc = Rpc::new(process)?;
    let mut turn = Turn {
        thread: String::new(),
        id: None,
        messages: BTreeMap::new(),
        order: vec![],
        complete: None,
        usage: Usage {
            input_tokens: None,
            output_tokens: None,
            cost: None,
        },
        progress,
    };
    turn.request(&mut rpc, 1, "initialize", json!({"clientInfo": {"name": "agent206", "title": "Agent 206", "version": env!("CARGO_PKG_VERSION")}})).await?;
    rpc.send(json!({"method": "initialized", "params": {}}))
        .await?;
    let model = &thread.model.as_ref().ok_or(BackendError::NoModel)?.model;
    let started = turn.request(&mut rpc, 2, "thread/start", json!({"model": model, "modelProvider": "agent206", "cwd": process.cwd,
        "approvalPolicy": "never", "sandbox": "read-only", "baseInstructions": prompt, "ephemeral": true})).await?;
    turn.thread = started
        .pointer("/thread/id")
        .and_then(Value::as_str)
        .ok_or(BackendError::Malformed(
            "Codex omitted its thread identifier",
        ))?
        .to_owned();
    let mut params = json!({"threadId": turn.thread, "model": model, "cwd": process.cwd,
        "approvalPolicy": "never", "sandboxPolicy": {"type": "externalSandbox", "networkAccess": "restricted"},
        "input": turn_input(input, images) });
    if let Some(effort) = &thread.effort {
        params["effort"] = json!(effort);
    }
    let started = turn.request(&mut rpc, 3, "turn/start", params).await?;
    turn.id = Some(
        started
            .pointer("/turn/id")
            .and_then(Value::as_str)
            .ok_or(BackendError::Malformed("Codex omitted its turn identifier"))?
            .into(),
    );
    while turn.complete.is_none() {
        turn.receive(&mut rpc).await?;
    }
    if turn.complete != Some(true) {
        return Err(BackendError::Incomplete {
            backend: "Codex".into(),
        });
    }
    let text = turn.text();
    check(
        !text.is_empty(),
        BackendError::Empty {
            backend: "Codex".into(),
            detail: None,
            blocked_hosts: Vec::new(),
        },
    )?;
    Ok((text, turn.usage))
}
/// The items of a Codex turn: the transcript, then each image as an inline
/// data URL (the app server refuses remote image URLs).
fn turn_input(text: &str, images: &[Encoded]) -> Value {
    let mut items = vec![json!({"type": "text", "text": text})];
    items.extend(images.iter().map(|image| {
        json!({"type": "image", "url": format!("data:{};base64,{}", image.mime, image.base64)})
    }));
    Value::Array(items)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn images_follow_the_transcript_as_data_urls() {
        let text = uuid::Uuid::new_v4().to_string();
        let images: Vec<_> = ["image/png", "image/webp"]
            .into_iter()
            .map(|mime| Encoded {
                name: uuid::Uuid::new_v4().to_string(),
                mime,
                base64: uuid::Uuid::new_v4().simple().to_string(),
            })
            .collect();
        let input = turn_input(&text, &images);
        assert_eq!(input[0], json!({"type": "text", "text": text}));
        for (item, image) in input.as_array().unwrap()[1..].iter().zip(&images) {
            assert_eq!(item["type"], "image");
            assert_eq!(
                item["url"],
                format!("data:{};base64,{}", image.mime, image.base64)
            );
        }
        assert_eq!(input.as_array().unwrap().len(), 3);
        assert_eq!(
            turn_input(&text, &[]),
            json!([{"type": "text", "text": text}])
        );
    }
}
