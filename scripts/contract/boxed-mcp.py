"""Inert stdio MCP control. Record method names only and return a fixed value."""

import json
import sys
from pathlib import Path

for line in sys.stdin:
    event = json.loads(line)
    if "id" not in event:
        continue
    method = event.get("method")
    with Path(sys.argv[1]).open("a") as log:
        log.write(method + "\n")
    if method == "initialize":
        result = {
            "protocolVersion": event["params"]["protocolVersion"],
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "fixture", "version": "1"},
        }
    elif method == "tools/list":
        result = {
            "tools": [
                {
                    "name": "inert",
                    "description": "Local control",
                    "inputSchema": {"type": "object", "properties": {}},
                }
            ]
        }
    elif method == "tools/call":
        result = {"content": [{"type": "text", "text": "FIXTURE_ACK"}]}
    else:
        result = {}
    print(
        json.dumps({"jsonrpc": "2.0", "id": event["id"], "result": result}), flush=True
    )
