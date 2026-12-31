//! Parser for Claude Code's `--output-format stream-json` newline-delimited
//! events. The final `result` event carries the answer; assistant events
//! carry the tool names and model for the run record.

use serde_json::Value;

/// What the runner needs from one headless Claude Code run.
#[derive(Debug, Default)]
pub(crate) struct ParsedOutput {
    pub answer: String,
    pub model: Option<String>,
    pub session_id: Option<String>,
    pub usage: Option<Value>,
    pub total_cost_usd: Option<f64>,
    pub num_turns: Option<u64>,
    pub tools_used: Vec<String>,
    pub event_count: usize,
    pub reported_error: Option<String>,
}

/// Parse the complete stdout of a Claude Code stream-json run.
///
/// # Errors
///
/// A line is not JSON, no `result` event appears, a successful result has no
/// answer string, or the CLI reported an error (`is_error` / non-success
/// subtype).
pub(crate) fn parse_stream_json(stdout: &str, truncated: bool) -> Result<ParsedOutput, String> {
    if truncated {
        return Err("claude stdout was truncated before the result event".to_owned());
    }
    let mut parsed = ParsedOutput::default();
    let mut saw_result = false;
    let mut last_error: Option<String> = None;
    for (index, line) in stdout.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let event: Value = serde_json::from_str(line)
            .map_err(|e| format!("claude output line {} is not JSON: {e}", index + 1))?;
        parsed.event_count += 1;
        match event.get("type").and_then(Value::as_str) {
            Some("system") => {
                take_string(&event, "model", &mut parsed.model);
                take_string(&event, "session_id", &mut parsed.session_id);
            }
            Some("assistant") => {
                take_string(&event, "session_id", &mut parsed.session_id);
                if let Some(message) = event.get("message") {
                    take_string(message, "model", &mut parsed.model);
                    if let Some(content) = message.get("content").and_then(Value::as_array) {
                        for block in content {
                            if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                                if let Some(name) = block.get("name").and_then(Value::as_str) {
                                    parsed.tools_used.push(name.to_owned());
                                }
                            }
                        }
                    }
                }
            }
            Some("result") => {
                saw_result = true;
                take_string(&event, "model", &mut parsed.model);
                take_string(&event, "session_id", &mut parsed.session_id);
                if let Some(usage) = event.get("usage") {
                    parsed.usage = Some(usage.clone());
                }
                if let Some(cost) = event.get("total_cost_usd").and_then(Value::as_f64) {
                    parsed.total_cost_usd = Some(cost);
                }
                if let Some(turns) = event.get("num_turns").and_then(Value::as_u64) {
                    parsed.num_turns = Some(turns);
                }
                let subtype = event.get("subtype").and_then(Value::as_str);
                let is_error = event
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || subtype.is_some_and(|value| value != "success");
                let result = event.get("result").and_then(Value::as_str);
                if is_error {
                    let message = result
                        .filter(|text| !text.trim().is_empty())
                        .or(subtype)
                        .unwrap_or("claude reported an error")
                        .to_owned();
                    parsed.answer.clear();
                    last_error = Some(message);
                } else if let Some(answer) = result {
                    parsed.answer = answer.to_owned();
                    last_error = None;
                } else {
                    return Err("claude result event has no result string".to_owned());
                }
            }
            _ => {}
        }
    }
    if !saw_result {
        return Err("claude output has no result event".to_owned());
    }
    if let Some(error) = last_error {
        parsed.reported_error = Some(error);
    }
    Ok(parsed)
}

fn take_string(value: &Value, key: &str, slot: &mut Option<String>) {
    if let Some(found) = value.get(key).and_then(Value::as_str) {
        if !found.is_empty() {
            *slot = Some(found.to_owned());
        }
    }
}
