"""Inspect real CLI tool offers using synthetic accounts and a rejecting model.

On Linux with both CLIs and zstd installed, run
BATONLY_TEST_BOXED_TOOLS=1 cargo test -p batonly-codex-runner -p batonly-claude-runner
"""

import base64
import json
import os
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

agent, *args = sys.argv[1:]
requests = []
paths = []


class Model(BaseHTTPRequestHandler):
    def handle_request(self):
        paths.append(self.path)
        if self.command == "POST" and self.path.split("?")[0] in (
            "/responses",
            "/v1/messages",
        ):
            data = self.rfile.read(int(self.headers["Content-Length"]))
            if self.headers.get("Content-Encoding") == "zstd":
                data = subprocess.check_output(["zstd", "-dc"], input=data)
            requests.append(json.loads(data))
        # Never send a model response or request tool execution.
        self.send_error(400)

    do_GET = do_POST = handle_request


if sys.platform != "linux" or not __debug__:
    raise SystemExit("Run with assertions on Linux, away from system keychains")
with (
    tempfile.TemporaryDirectory() as root,
    ThreadingHTTPServer(("127.0.0.1", 0), Model) as server,
):
    threading.Thread(target=server.serve_forever, daemon=True).start()
    url = f"http://127.0.0.1:{server.server_port}"
    env = {
        "HOME": root,
        "PATH": os.environ["PATH"],
        "HTTPS_PROXY": "http://127.0.0.1:1",
        "HTTP_PROXY": "http://127.0.0.1:1",
        "NO_PROXY": "127.0.0.1",
    }
    expires = int(time.time()) + 86400
    if agent == "codex":
        env.update(CODEX_HOME=root, OPENAI_BASE_URL=url)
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
            "list_agent_models",
            "multi_agent_v1",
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
        allowed = {"Bash", "Edit", "Glob", "Grep", "NotebookEdit", "Read", "Write"}

    result = subprocess.run(
        [agent, *args],
        check=False,
        cwd=root,
        env=env,
        input="hello",
        text=True,
        stdout=subprocess.PIPE,
        timeout=45,
    )
    server.shutdown()
    assert requests, result.stdout
    assert not any(
        "mcp" in path or "plugin" in path or "connector" in path for path in paths
    ), paths
    for request in requests:
        assert "mcp__" not in json.dumps(request)
        names = {tool.get("name") or tool.get("type") for tool in request["tools"]}
        if agent == "claude":
            # Protocol padding for deferred loading, absent from the session inventory.
            names.discard("DeferredToolPlaceholder")
        assert names and names <= allowed, names - allowed
    if agent == "claude":
        init = next(
            event
            for event in map(json.loads, result.stdout.splitlines())
            if event.get("subtype") == "init"
        )
        assert init["mcp_servers"] == [] and set(init["tools"]) == allowed
        assert all(plugin["path"] == "builtin" for plugin in init["plugins"])
