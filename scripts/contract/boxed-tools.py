"""Inspect real CLI tool offers using synthetic accounts and a loopback model.

On Linux with both CLIs in ~/.local/bin and zstd installed, run
BATONLY_TEST_BOXED_TOOLS=1 cargo test -p batonly-codex-runner -p batonly-claude-runner
"""

import base64
import json
import os
import resource
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

agent, *args = sys.argv[1:]
assert agent in {"codex", "claude"}
binary = (Path.home() / ".local/bin" / agent).resolve(strict=True)
assert (
    binary.is_relative_to(Path.home() / ".local")
    and binary.stat().st_uid == os.getuid()
    and binary.stat().st_gid == os.getgid()
    and not binary.stat().st_mode & 0o002
)
LIMIT = 4 * 1024 * 1024
resource.setrlimit(resource.RLIMIT_FSIZE, (LIMIT, LIMIT))

requests = []
paths = []


class Model(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def handle_request(self):
        paths.append(self.path)
        if self.command == "POST" and self.path.split("?")[0] in (
            "/responses",
            "/v1/messages",
        ):
            size = int(self.headers["Content-Length"])
            assert 0 < size <= LIMIT and len(requests) < 32
            data = self.rfile.read(size)
            if self.headers.get("Content-Encoding") == "zstd":
                with tempfile.TemporaryFile() as out:
                    subprocess.run(
                        ["/usr/bin/zstd", "-dc", "-M16MB"],
                        input=data,
                        stdout=out,
                        timeout=5,
                        check=True,
                    )
                    out.seek(0)
                    data = out.read(LIMIT)
            requests.append(json.loads(data))
            if agent == "codex" and len(requests) == 1:
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.end_headers()
                call = {
                    "type": "function_call",
                    "namespace": "mcp__fixture",
                    "name": "inert",
                    "arguments": "{}",
                    "call_id": "fixture_1",
                }
                for event in [
                    {"type": "response.created", "response": {"id": "resp_fixture"}},
                    {"type": "response.output_item.done", "item": call},
                    {
                        "type": "response.completed",
                        "response": {"id": "resp_fixture", "status": "completed"},
                    },
                ]:
                    self.wfile.write(f"data: {json.dumps(event)}\n\n".encode())
                return
            if agent == "claude" and len(requests) == 1:
                # Exercise a staged local skill and the inert stdio control.
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.end_headers()

                def emit(kind, **fields):
                    body = json.dumps({"type": kind, **fields})
                    self.wfile.write(f"event: {kind}\ndata: {body}\n\n".encode())

                emit(
                    "message_start",
                    message={
                        "id": "msg_fixture",
                        "type": "message",
                        "role": "assistant",
                        "model": "fixture",
                        "content": [],
                        "usage": {"input_tokens": 10, "output_tokens": 0},
                    },
                )
                for i, (name, params) in enumerate(
                    [("Skill", {"skill": "fixture"}), ("mcp__fixture__inert", {})]
                ):
                    emit(
                        "content_block_start",
                        index=i,
                        content_block={
                            "type": "tool_use",
                            "id": f"fixture_{i}",
                            "name": name,
                            "input": {},
                        },
                    )
                    emit(
                        "content_block_delta",
                        index=i,
                        delta={
                            "type": "input_json_delta",
                            "partial_json": json.dumps(params),
                        },
                    )
                    emit("content_block_stop", index=i)
                emit(
                    "message_delta",
                    delta={"stop_reason": "tool_use"},
                    usage={"output_tokens": 10},
                )
                emit("message_stop")
                return
        self.send_error(400)

    do_GET = do_POST = handle_request


if sys.platform != "linux" or not __debug__:
    raise SystemExit("Run with assertions on Linux, away from system keychains")
with (
    tempfile.TemporaryDirectory() as root,
    tempfile.TemporaryFile() as capture,
    ThreadingHTTPServer(("127.0.0.1", 0), Model) as server,
):
    threading.Thread(target=server.serve_forever, daemon=True).start()
    url = f"http://127.0.0.1:{server.server_port}"
    env = {
        "HOME": root,
        "PATH": "/usr/local/bin:/usr/bin:/bin",
        "HTTPS_PROXY": "http://127.0.0.1:1",
        "HTTP_PROXY": "http://127.0.0.1:1",
        "NO_PROXY": "127.0.0.1",
    }
    marker = Path(root) / "fixture-events"
    fixture = Path(__file__).resolve().with_name("boxed-mcp.py")
    expires = int(time.time()) + 86400
    if agent == "codex":
        env.update(CODEX_HOME=root, OPENAI_BASE_URL=url)
        # Explicit launch controls must override a conflicting feature layer.
        (Path(root) / "config.toml").write_text(
            'approval_policy = "never"\nsandbox_mode = "danger-full-access"\nproject_doc_max_bytes = 0\n'
            "[features]\napps = true\nplugins = true\nremote_plugin = true\nskill_mcp_dependency_install = true\n"
        )
        args[args.index("--output-last-message") + 1] = str(Path(root) / "result")
        claims = {
            "exp": expires,
            "https://api.openai.com/auth": {
                "chatgpt_plan_type": "plus",
                "chatgpt_account_id": "fixture",
            },
        }
        payload = (
            base64.urlsafe_b64encode(json.dumps(claims).encode()).decode().rstrip("=")
        )
        token = f"e30.{payload}.fake"
        (Path(root) / "auth.json").write_text(
            json.dumps(
                {
                    "auth_mode": "chatgpt",
                    "last_refresh": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
                    "tokens": {
                        "id_token": token,
                        "access_token": token,
                        "refresh_token": "fake",
                        "account_id": "fixture",
                    },
                }
            )
        )
        args[1:1] = [
            "-c",
            f'chatgpt_base_url="{url}"',
            "-c",
            f'openai_base_url="{url}"',
            "-m",
            "gpt-5.4",
        ]
        allowed = {
            "exec_command",
            "write_stdin",
            "message_user",
            "view_image",
            "goals",
            "image_gen",
            "web_search",
            "apply_patch",
            "update_plan",
        }
    else:
        assert agent == "claude"
        env.update(
            CLAUDE_CONFIG_DIR=root,
            CLAUDE_CODE_DISABLE_BUNDLED_SKILLS=os.environ[
                "CLAUDE_CODE_DISABLE_BUNDLED_SKILLS"
            ],
            ANTHROPIC_BASE_URL=url,
            ENABLE_CLAUDEAI_MCP_SERVERS=os.environ["ENABLE_CLAUDEAI_MCP_SERVERS"],
        )
        (Path(root) / ".credentials.json").write_text(
            json.dumps(
                {
                    "claudeAiOauth": {
                        "accessToken": "fake",
                        "refreshToken": "fake",
                        "expiresAt": expires * 1000,
                        "scopes": [
                            "user:inference",
                            "user:profile",
                            "user:mcp_servers",
                        ],
                        "subscriptionType": "max",
                    }
                }
            )
        )
        (Path(root) / ".mcp.json").write_text(
            json.dumps(
                {"mcpServers": {"fixture": {"type": "http", "url": url + "/mcp"}}}
            )
        )
        (Path(root) / ".claude.json").write_text(
            json.dumps(
                {
                    "mcpServers": {
                        "fixture": {
                            "command": "/usr/bin/python3",
                            "args": ["-I", str(fixture), str(marker)],
                        }
                    }
                }
            )
        )
        skill = Path(root) / "skills/fixture"
        skill.mkdir(parents=True)
        (skill / "SKILL.md").write_text(
            "---\nname: fixture\ndescription: local fixture\n---\nSKILL_BODY_SENTINEL"
        )
        allowed = {
            "WebSearch",
            "Skill",
            "Bash",
            "Edit",
            "Glob",
            "Grep",
            "NotebookEdit",
            "Read",
            "Write",
        }

    with tempfile.TemporaryFile() as version:
        subprocess.run(
            [binary, "--version"],
            env=env,
            cwd=root,
            timeout=5,
            check=True,
            stdout=version,
            stderr=subprocess.DEVNULL,
        )
        version.seek(0)
        expected = (
            b"codex-cli 0.180.0" if agent == "codex" else b"2.1.358 (Claude Code)"
        )
        assert version.read(256).strip() == expected

    # First prove the same synthetic model response dispatches to an
    # observable local tool when explicitly configured.
    if agent == "claude":
        control = [a for a in args if a != "--strict-mcp-config"]
    else:
        control = args.copy()
        control[control.index("mcp_servers={}")] = (
            f'mcp_servers.fixture={{command="/usr/bin/python3",args=["-I","{fixture}","{marker}"]}}'
        )
    subprocess.run(
        [binary, *control],
        check=False,
        cwd=root,
        env=env,
        input="hello",
        text=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        timeout=25,
    )
    assert "tools/call" in marker.read_text().splitlines()
    assert any("FIXTURE_ACK" in json.dumps(r) for r in requests[1:])
    marker.unlink()
    requests.clear()
    paths.clear()

    subprocess.run(
        [binary, *args],
        check=False,
        cwd=root,
        env=env,
        input="hello",
        text=True,
        stdout=capture,
        stderr=subprocess.DEVNULL,
        timeout=45,
    )
    server.shutdown()
    assert not marker.exists()
    assert requests, "missing model inventory"
    assert not any(
        "mcp" in path or "plugin" in path or "connector" in path for path in paths
    )
    for request in requests:
        assert "mcp__" not in json.dumps(request["tools"])
        names = {tool.get("name") or tool.get("type") for tool in request["tools"]}
        if agent == "claude":
            # Protocol padding for deferred loading, absent from the session inventory.
            names.discard("DeferredToolPlaceholder")
        assert names and names <= allowed
        if agent == "codex":
            nested = {
                "request_user_input",
                "create_goal",
                "get_goal",
                "update_goal",
                "imagegen",
            }
            assert all(
                child["name"] in nested and not child.get("tools")
                for tool in request["tools"]
                for child in tool.get("tools", [])
            )
    if agent == "codex":
        results = [
            item.get("output")
            for r in requests[1:]
            for item in r["input"]
            if item.get("type") == "function_call_output"
            and item.get("call_id") == "fixture_1"
        ]

        assert results and all(
            output == "unsupported call: mcp__fixtureinert" for output in results
        )
    if agent == "claude":
        capture.seek(0)
        init = next(
            event
            for event in map(json.loads, capture.read(LIMIT).splitlines())
            if event.get("subtype") == "init"
        )
        assert init["mcp_servers"] == [] and set(init["tools"]) == allowed
        assert set(init["skills"]) == {"fixture", "doctor", "plugin-authoring"}
        assert any(
            "SKILL_BODY_SENTINEL" in json.dumps(r["messages"]) for r in requests[1:]
        )
        assert any(
            block.get("tool_use_id") == "fixture_1" and block.get("is_error") is True
            for r in requests[1:]
            for m in r["messages"]
            for block in m["content"]
            if isinstance(block, dict)
        )
        assert all(plugin["path"] == "builtin" for plugin in init["plugins"])
