//! Parser for Claude Code's `--output-format stream-json` newline-delimited
//! events. The final `result` event carries the answer; assistant events
//! carry the tool names and model for the run record.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

// Keep paths only in memory. The serializable record still contains just names.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct FileCalls {
    // None permanently disqualifies an ambiguous ID, including a replayed result.
    by_id: BTreeMap<String, Option<FileCall>>,
}

#[derive(Debug, Clone, PartialEq)]
struct FileCall {
    read: bool,
    path: PathBuf,
    started: usize,
    completed: Option<usize>,
}

impl FileCalls {
    fn start(&mut self, block: &Value, name: &str, index: usize) {
        let Some(id) = block["id"].as_str().filter(|id| !id.trim().is_empty()) else {
            return;
        };
        let call = block["input"]["file_path"]
            .as_str()
            .filter(|_| matches!(name, "Read" | "Write"))
            .map(|path| FileCall {
                read: name == "Read",
                path: path.into(),
                started: index,
                completed: None,
            });
        self.by_id
            .entry(id.into())
            .and_modify(|entry| *entry = None)
            .or_insert(call);
    }

    fn finish(&mut self, block: &Value, index: usize) {
        let Some(id) = block["tool_use_id"].as_str() else {
            return;
        };
        let entry = self.by_id.entry(id.into()).or_default();
        // Claude may omit is_error on success. In that case require a result payload.
        let success = match block.get("is_error") {
            Some(flag) => flag.as_bool() == Some(false),
            None => {
                block["content"].as_str().is_some_and(|s| !s.is_empty())
                    || block["content"].as_array().is_some_and(|a| !a.is_empty())
            }
        };
        if success
            && block["error"].is_null()
            && block
                .get("status")
                .is_none_or(|s| s == "success" || s == "completed")
            && let Some(call) = entry
            && call.completed.is_none()
        {
            call.completed = Some(index);
        } else {
            *entry = None;
        }
    }

    pub(crate) fn read_then_write(&self, cwd: &Path, source: &Path, target: &Path) -> bool {
        let source = cwd.join(source);
        let target = cwd.join(target);
        let mut calls = self.by_id.values().flatten();
        let Some(read) = calls
            .clone()
            .filter(|call| call.read && cwd.join(&call.path) == source)
            .filter_map(|call| call.completed)
            .min()
        else {
            return false;
        };
        calls.any(|call| {
            !call.read
                && call.started > read
                && call.completed.is_some()
                && cwd.join(&call.path) == target
        })
    }
}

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
    pub file_calls: FileCalls,
    pub event_count: usize,
    pub reported_error: Option<String>,
}

impl ParsedOutput {
    fn message(&mut self, event: &Value, index: usize) {
        let assistant = event["type"] == "assistant";
        let message = &event["message"];
        if assistant {
            take_string(event, "session_id", &mut self.session_id);
            take_string(message, "model", &mut self.model);
        }
        let Some(content) = message["content"].as_array() else {
            return;
        };
        for block in content {
            if assistant
                && block["type"] == "tool_use"
                && let Some(name) = block["name"].as_str()
            {
                self.file_calls.start(block, name, index);
                self.tools_used.push(name.to_owned());
            } else if !assistant && block["type"] == "tool_result" {
                self.file_calls.finish(block, index);
            }
        }
    }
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
    let mut valid_evidence = true;
    let mut last_error: Option<String> = None;
    for (index, line) in stdout.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let event: Value = serde_json::from_str(line)
            .map_err(|e| format!("claude output line {} is not JSON: {e}", index + 1))?;
        parsed.event_count += 1;
        if saw_result
            && matches!(
                event["type"].as_str(),
                Some("assistant" | "user" | "result")
            )
        {
            // Preserve normal answer parsing while rejecting ambiguous probe evidence.
            valid_evidence = false;
        }
        match event.get("type").and_then(Value::as_str) {
            Some("system") => {
                take_string(&event, "model", &mut parsed.model);
                take_string(&event, "session_id", &mut parsed.session_id);
            }
            Some("assistant" | "user") => parsed.message(&event, index),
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
                valid_evidence &= subtype == Some("success")
                    && event
                        .get("is_error")
                        .is_none_or(|flag| flag.as_bool() == Some(false))
                    && event["error"].is_null();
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
                    answer.clone_into(&mut parsed.answer);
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
    if !valid_evidence {
        parsed.file_calls = FileCalls::default();
    }
    Ok(parsed)
}

fn take_string(value: &Value, key: &str, slot: &mut Option<String>) {
    if let Some(found) = value.get(key).and_then(Value::as_str)
        && !found.is_empty()
    {
        *slot = Some(found.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const READ: &str = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","id":"r","input":{"file_path":"/box/attached.txt"}}]}}"#;
    const READ_OK: &str = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"r","content":"marker"}]}}"#;
    const WRITE: &str = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Write","id":"w","input":{"file_path":"probe-result.txt"}}]}}"#;
    const WRITE_OK: &str = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"w","is_error":false,"content":"created"}]}}"#;
    const RESULT: &str =
        r#"{"type":"result","subtype":"success","is_error":false,"result":"Read Write"}"#;

    fn verified(stream: &str) -> bool {
        parse_stream_json(stream, false).is_ok_and(|parsed| {
            parsed.reported_error.is_none()
                && parsed.file_calls.read_then_write(
                    Path::new("/box"),
                    Path::new("attached.txt"),
                    Path::new("probe-result.txt"),
                )
        })
    }

    #[test]
    fn only_matching_successful_file_results_in_order_count() {
        let valid = [READ, READ_OK, WRITE, WRITE_OK, RESULT].join("\n");
        assert!(verified(&valid));
        for invalid in [
            valid.replace(READ_OK, ""),
            valid.replace(WRITE_OK, ""),
            valid.replace(r#""tool_use_id":"r""#, r#""tool_use_id":"other""#),
            valid.replace(r#""tool_use_id":"w""#, r#""tool_use_id":"r""#),
            valid.replace(r#""content":"marker""#, r#""is_error":true"#),
            valid.replace(r#""content":"marker""#, r#""content":null"#),
            valid.replace(
                r#""is_error":false,"content""#,
                r#""is_error":true,"content""#,
            ),
            valid.replace("/box/attached.txt", "/other/attached.txt"),
            valid.replace("probe-result.txt", "sub/probe-result.txt"),
            valid.replace("Read", "mcp__Read"),
            valid.replace(r#""w""#, r#""r""#),
            valid.replace("success", "error_during_execution"),
            [READ, WRITE, READ_OK, WRITE_OK, RESULT].join("\n"),
            [READ_OK, READ, WRITE, WRITE_OK, RESULT].join("\n"),
            [READ, READ_OK, WRITE, WRITE_OK, WRITE_OK, RESULT].join("\n"),
            [RESULT, READ, READ_OK, WRITE, WRITE_OK].join("\n"),
        ] {
            assert!(!verified(&invalid), "{invalid}");
        }
    }
}
