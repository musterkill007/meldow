//! `meldow-agent mcp`: lets an AI program such as Claude Code see and operate the Windows
//! computers of the group. It speaks the Model Context Protocol, one JSON message per line,
//! and hands every tool call to the running backend.

use std::io::{BufRead, Write};
use std::path::Path;

use serde_json::{Value, json};

use super::cli::call;

pub fn serve(data_dir: &Path, input: impl BufRead, out: &mut dyn Write) -> anyhow::Result<()> {
    for line in input.lines() {
        let message: Value = serde_json::from_str(&line?)?;
        // Notifications have no id and get no answer.
        let Some(id) = message.get("id") else { continue };
        let params = &message["params"];
        let result = match message["method"].as_str() {
            Some("initialize") => json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "meldow", "version": env!("OINK_RELEASE_VERSION")},
                "instructions": "Use `computer` to see and operate the screen of a Windows computer in the user's Meldow group, and `devices` to list the group's computers and screens.",
            }),
            Some("ping") => json!({}),
            Some("tools/list") => json!({"tools": tools()}),
            Some("tools/call") => match run(data_dir, params) {
                Ok(content) => json!({"content": [content]}),
                Err(error) => json!({"content": [text(format!("{error:#}"))], "isError": true}),
            },
            _ => {
                let error = json!({"code": -32601, "message": "Method not found"});
                writeln!(out, "{}", json!({"jsonrpc": "2.0", "id": id, "error": error}))?;
                continue;
            }
        };
        writeln!(out, "{}", json!({"jsonrpc": "2.0", "id": id, "result": result}))?;
    }
    Ok(())
}

fn text(text: String) -> Value {
    json!({"type": "text", "text": text})
}

fn run(data_dir: &Path, params: &Value) -> anyhow::Result<Value> {
    match params["name"].as_str() {
        Some("devices") => {
            let devices = json!({"group": call(data_dir, "group", None)?, "layout": call(data_dir, "layout", None)?});
            Ok(text(devices.to_string()))
        }
        Some("computer") => {
            let picture = call(data_dir, "computer_use", Some(&params["arguments"].to_string()))?;
            Ok(json!({"type": "image", "data": picture, "mimeType": "image/png"}))
        }
        _ => anyhow::bail!("unknown tool"),
    }
}

fn tools() -> Value {
    let position = |description| json!({"type": "array", "items": {"type": "number"}, "minItems": 2, "maxItems": 2, "description": description});
    json!([
        {
            "name": "devices",
            "description": "Lists the computers of the user's Meldow group (`group.members`) and all their screens with size and arrangement (`layout.geometry.screens`).",
            "inputSchema": {"type": "object"},
        },
        {
            "name": "computer",
            "description": "Performs one action on the screen of a Windows computer in the user's Meldow group and returns a picture of that screen taken afterwards. Begin with `screenshot`. Coordinates are pixels of the full picture, even after `zoom`. Click a field before typing into it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": [
                        "screenshot", "zoom", "mouse_move", "left_click", "right_click", "middle_click",
                        "double_click", "triple_click", "left_click_drag", "scroll", "type", "key",
                    ]},
                    "coordinate": position("[x, y] of a click, move or scroll, or the end of a drag"),
                    "start_coordinate": position("[x, y] where a drag begins"),
                    "region": {
                        "type": "array", "items": {"type": "number"}, "minItems": 4, "maxItems": 4,
                        "description": "Part to look at closely with `zoom`: [left, top, right, bottom]",
                    },
                    "text": {
                        "type": "string",
                        "description": "`type`: the text to type, at most 250 characters at a time. `key`: a key or combination such as Enter, ctrl+s, alt+F4, win+r or ArrowDown. Clicks and `scroll`: keys held down meanwhile, such as ctrl",
                    },
                    "scroll_direction": {"type": "string", "enum": ["up", "down", "left", "right"]},
                    "scroll_amount": {"type": "integer", "minimum": 1, "description": "Steps of the mouse wheel"},
                    "device": {
                        "type": "string",
                        "description": "`device.id` from `devices`. Needed only when several Windows computers are reachable",
                    },
                    "screen": {
                        "type": "string",
                        "description": "`key.display` of a screen from `devices`; the main screen when left out",
                    },
                },
                "required": ["action"],
            },
        },
    ])
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;
    use crate::api::{ApiError, Request};
    use crate::backend::cli::tests::server;

    fn answers(data_dir: &Path, messages: &[Value]) -> Vec<Value> {
        let input: String = messages.iter().map(|message| format!("{message}\n")).collect();
        let mut out = Vec::new();
        serve(data_dir, input.as_bytes(), &mut out).unwrap();
        out.split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).unwrap())
            .collect()
    }

    #[test]
    fn introduces_itself_and_answers_only_requests() {
        let dir = tempfile::tempdir().unwrap();
        let answers = answers(
            dir.path(),
            &[
                json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {}}),
                json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
                json!({"jsonrpc": "2.0", "id": 2, "method": "resources/list"}),
                json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "devices"}}),
            ],
        );
        assert_eq!(answers.len(), 4);
        assert_eq!(answers[0]["result"]["serverInfo"]["name"], "meldow");
        assert_eq!(answers[1]["result"]["tools"][1]["name"], "computer");
        assert_eq!(answers[2]["error"]["code"], -32601);
        // No backend is running here. The AI program reads why instead of losing the server.
        assert_eq!(answers[3]["result"]["isError"], true);
    }

    #[test]
    fn an_action_reaches_the_backend_and_returns_its_picture() {
        let (dir, backend) = server(|request, stream| {
            let Some(Request::ComputerUse(operation)) = request.call else {
                panic!("computer use request");
            };
            assert_eq!(operation.screen.as_deref(), Some("left"));
            stream.write_all(b"{\"ok\":\"cGljdHVyZQ==\"}\n").unwrap();
        });
        let call = json!({"jsonrpc": "2.0", "id": "a", "method": "tools/call", "params": {
            "name": "computer",
            "arguments": {"action": "left_click", "coordinate": [10, 20], "screen": "left"},
        }});
        assert_eq!(
            answers(dir.path(), &[call])[0],
            json!({"jsonrpc": "2.0", "id": "a", "result": {
                "content": [{"type": "image", "data": "cGljdHVyZQ==", "mimeType": "image/png"}],
            }})
        );
        backend.join().unwrap();
    }

    #[test]
    fn a_refusal_reaches_the_ai_program_with_its_reason() {
        let (dir, backend) = server(|_, stream| {
            let message = "sharing is paused there".into();
            writeln!(stream, "{}", json!({"err": ApiError::Unavailable { message }})).unwrap();
        });
        let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
            "name": "computer",
            "arguments": {"action": "screenshot"},
        }});
        let result = &answers(dir.path(), &[call])[0]["result"];
        assert_eq!(result["isError"], true);
        assert_eq!(result["content"][0]["text"], "sharing is paused there");
        backend.join().unwrap();
    }
}
