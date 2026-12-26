"""Run a real overlay-only nex-lsp session. Usage: python smoke_lsp.py PATH_TO_NEX_LSP"""

import argparse
import asyncio
import json
import os
from pathlib import Path
import tempfile


def require(ok, message):
    if not ok:
        raise ValueError(message)


async def smoke(executable, root):
    source = root / "small example.py"
    text = "# café\ndef validate(value):\n    return bool(value)\n"
    source.write_bytes(text.encode("utf-8"))
    lock = {"agent_name": "alice", "target_name": "validate", "kind": "Write", "target": [0] * 32}
    (root / ".nex").mkdir()
    (root / ".nex" / "locks.json").write_text(json.dumps([lock]), encoding="utf-8")
    doc = {"uri": source.as_uri()}
    # Leave stderr attached. Only stdout carries framed JSON-RPC.
    proc = await asyncio.create_subprocess_exec(
        str(executable), cwd=str(root), stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE
    )

    async def send(**fields):
        body = json.dumps({"jsonrpc": "2.0", **fields}, ensure_ascii=False).encode("utf-8")
        proc.stdin.write(f"Content-Length: {len(body)}\r\n\r\n".encode("ascii") + body)
        await proc.stdin.drain()

    async def receive(expected):
        while True:
            header = await proc.stdout.readuntil(b"\r\n\r\n")
            fields = dict(line.split(":", 1) for line in header.decode("ascii").strip().split("\r\n"))
            size = int({k.lower(): v for k, v in fields.items()}.get("content-length", 0))
            require(0 < size <= 1_048_576, "Invalid Content-Length")
            msg = json.loads(await proc.stdout.readexactly(size))
            require(msg.get("jsonrpc") == "2.0", "Invalid JSON-RPC version")
            if "method" in msg:
                if "id" in msg:
                    if msg["method"] == "workspace/codeLens/refresh":
                        await send(id=msg["id"], result=None)
                    else:
                        await send(id=msg["id"], error={"code": -32601, "message": "Method not found"})
                elif msg["method"] == expected:
                    return msg["params"]
                continue  # Other notifications, including window/logMessage.
            require(msg.get("id") == expected, f"Unexpected response while waiting for {expected}")
            require("error" not in msg, f"Request {expected} failed: {msg.get('error')}")
            return msg["result"]

    async def session():
        await send(id=1, method="initialize", params={
            "processId": os.getpid(), "rootUri": root.as_uri(), "capabilities": {}
        })
        init = await receive(1)
        info = init["serverInfo"]
        require(info["name"] == "nex-lsp", "Expected nex-lsp in overlay-only mode")
        require("codeLensProvider" in init["capabilities"], "Missing code lens capability")
        await send(method="initialized", params={})
        await send(method="textDocument/didOpen", params={
            "textDocument": {**doc, "languageId": "python", "version": 1, "text": text}
        })
        active = await receive("nex/activeLocks")
        require(active["uri"] == doc["uri"] and len(active["locks"]) == 1, "Expected one local lock")
        item = active["locks"][0]
        require(item["agentName"] == "alice" and item["lockKind"] == "Write"
                and item["unitName"].endswith("validate"), "Wrong active lock")
        await send(id=2, method="textDocument/codeLens", params={"textDocument": doc})
        lenses = await receive(2)
        require(len(lenses) == 1, "Expected one code lens")
        lens = lenses[0]
        require(lens["range"] == item["range"] and lens["range"]["start"] == {"line": 1, "character": 0}
                and lens["range"]["end"]["line"] == 2, "Wrong code lens range")
        command = lens["command"]
        require(command["command"] == "nex.nop" and "alice" in command["title"], "Wrong code lens command")
        # Disk still contains validate. The lens must follow the editor's unsaved buffer.
        await send(method="textDocument/didChange", params={
            "textDocument": {**doc, "version": 2},
            "contentChanges": [{"text": text.replace("validate", "check_value")}]
        })
        await send(id=3, method="textDocument/codeLens", params={"textDocument": doc})
        require(await receive(3) == [], "Stale lens after unsaved rename")
        await send(method="textDocument/didClose", params={"textDocument": doc})
        cleared = await receive("textDocument/publishDiagnostics")
        require(cleared["uri"] == doc["uri"] and cleared["diagnostics"] == [], "Diagnostics not cleared")
        await send(id=4, method="shutdown")
        require(await receive(4) is None, "Expected null shutdown result")
        await send(method="exit")
        proc.stdin.close()
        require(await proc.wait() == 0, f"Server exited with status {proc.returncode}")
        print(f"PASS nex-lsp {info['version']} | {command['title']} | rename cleared lens | closed cleanly")

    try:
        await asyncio.wait_for(session(), timeout=15)
    finally:
        if proc.returncode is None:
            proc.kill()
            await asyncio.wait_for(proc.communicate(), timeout=3)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path, help="Path to a local nex-lsp executable")
    args = parser.parse_args()
    try:
        with tempfile.TemporaryDirectory(prefix="nex lsp ") as tmp:
            asyncio.run(smoke(args.server.absolute(), Path(tmp).resolve()))
    except asyncio.TimeoutError:
        parser.exit(1, "FAIL nex-lsp timed out\n")
    except asyncio.IncompleteReadError:
        parser.exit(1, "FAIL unexpected EOF from nex-lsp\n")
    except (OSError, ValueError, KeyError, TypeError, AttributeError, asyncio.LimitOverrunError) as exc:
        parser.exit(1, f"FAIL {exc}\n")
