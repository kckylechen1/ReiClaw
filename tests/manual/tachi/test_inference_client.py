#!/usr/bin/env python3
"""Exercise the foreground CLI against a temporary Unix-socket Tachi v1 peer."""
import argparse
import asyncio
import hashlib
import json
import os
import re
import sqlite3
from pathlib import Path
import sys
import tempfile
import uuid


MODEL = "fixture-model"
ALIAS = "openai.default"


def require(ok, message):
    if not ok:
        raise AssertionError(message)


def session_calls(root):
    stores = list(root.rglob("sessions.db"))
    require(len(stores) == 1, f"expected one session database; found {len(stores)}")
    with sqlite3.connect(stores[0].as_uri() + "?mode=ro", uri=True) as conn:
        conn.row_factory = sqlite3.Row
        return {row["id"]: row for row in conn.execute(
            "SELECT id, session_key, conversation, turn, binding, receipt FROM inference_calls"
        )}


class Broker:
    def __init__(self, mode, marker, root):
        self.root = root
        self.mode = mode
        self.marker = marker
        self.epoch = str(uuid.uuid4())
        self.requests = []
        self.bindings = {}
        self.upstream_sends = 0
        self.errors = []

    def handle(self, envelope):
        require(envelope["v"] == 1, "unexpected protocol")
        request = envelope["request"]
        op = request["op"]
        self.requests.append(op)
        if op == "hello":
            return [{"v": 1, "epoch": self.epoch, "tick": 5, "paused": False,
                     "active": 0, "wire": "responses", "alias": ALIAS,
                     "capabilities": ["text", "function_tools", "stream", "cancel", "uncapped_calls"],
                     "limits": {"frame_bytes": 262144, "output_tokens": 8192,
                                "deadline_ms": 60000, "inflight": 4, "ttl_seconds": 300}}]

        correlation = request["id"]
        prefix, tick, nonce = correlation.split(".")
        require(prefix == self.epoch and tick == "5" and uuid.UUID(nonce).version == 4,
                "invocation did not use this broker epoch/tick")
        scope = request["scope"]
        require(scope["agent"] == "default" and scope["purpose"] == "chat", "wrong scope")
        for field in ("conversation", "turn"):
            uuid.UUID(scope[field])

        if op == "admit":
            require(request["alias"] == ALIAS and correlation not in self.bindings,
                    "unexpected alias or duplicate admission")
            call = request["call"]
            require("budget_micros" not in call, "client supplied the retired fee limit")
            require(0 < call["deadline_ms"] <= 60000 and 0 < call["max_output_tokens"] <= 8192,
                    "invalid deadline or output allowance")
            receipt = {"v": 1, "id": correlation, "binding": str(uuid.uuid4()),
                       "alias": ALIAS, "recipient": "api.openai.com", "model": MODEL,
                       "alias_revision": 1, "deployment_revision": 1,
                       "pricing": {"revision": "fixture-price", "context_tokens": 8192,
                                   "prompt_micros_per_mtok": 1, "completion_micros_per_mtok": 1},
                       "state": "admitted", "attempt": None, "usage": None,
                       "detail": None, "retry_after_secs": None, "served_model": None,
                       "provider_state": None, "delivery": None}
            self.bindings[correlation] = (scope, call, receipt)
            return [receipt]
        admitted_scope, call, receipt = self.bindings[correlation]
        require(scope == admitted_scope and request["binding"] == receipt["binding"],
                "scope or binding changed")
        if op == "receipt":
            require(receipt["state"] == "completed", "interrupted call was not settled")
            if self.mode == "unknown":
                return [{"v": 1, "error": "binding_denied"}]
            return [receipt]
        require(op == "invoke" and request["call"] == call and receipt["state"] == "admitted",
                "replayed or mismatched invocation")
        row = session_calls(self.root)[correlation]
        require(row["conversation"] == scope["conversation"] and row["turn"] == scope["turn"]
                and row["binding"] == receipt["binding"] and row["receipt"] is None,
                "invocation started before its admission correlation was durable")
        if self.mode == "locked":
            receipt.update(state="credential_denied")
            return [receipt]

        self.upstream_sends += 1
        if self.mode == "protocol-error":
            receipt.update(attempt=str(uuid.uuid4()), served_model=MODEL, state="protocol_error",
                           provider_state="completed",
                           usage={"input_tokens": 9, "output_tokens": 2, "cost_micros": 11})
            return [receipt]
        if self.mode == "rate-limited":
            receipt.update(attempt=str(uuid.uuid4()), state="outcome_unknown",
                           detail="rate_limited", retry_after_secs=6)
            return [receipt]
        history = call["input"]
        require(any(item.get("role") == "user" for item in history), "no user message")
        if self.mode == "tool" and self.upstream_sends == 1:
            require(any(tool["name"] == "file_read" for tool in call.get("tools", [])),
                    "expected native file_read registration")
            output = [{"type": "function_call", "call_id": "call_fixture_file",
                       "name": "file_read", "arguments": json.dumps({"path": "marker.txt"})}]
        else:
            if self.mode == "tool":
                require(self.upstream_sends == 2, "unexpected extra model call")
                require(any(item.get("type") == "function_call" and
                            item.get("call_id") == "call_fixture_file" for item in history),
                        "missing prior model call")
                require(any(item.get("type") == "function_call_output" and
                            item.get("call_id") == "call_fixture_file" and
                            self.marker in item.get("output", "") for item in history),
                        "missing actual file contents in correlated tool result")
            output = [{"type": "output_text", "text": f"fixture-{self.mode}-ok"}]
        receipt.update(attempt=str(uuid.uuid4()), served_model=MODEL, state="completed",
                       provider_state="completed", delivery="written",
                       usage={"input_tokens": 11, "output_tokens": 5, "cost_micros": 1})
        if self.mode in ("unknown", "lost-output"):
            return []
        frames = [{"output": output}]
        if self.mode != "interrupted":
            frames.append(receipt)
        return frames

    def check_session_receipts(self):
        rows = session_calls(self.root)
        require(rows.keys() == self.bindings.keys(), "session row count or invocation ID mismatch")
        keys = {row["session_key"] for row in rows.values()}
        require(len(keys) == 1 and all(keys), "calls escaped the owning session")
        for correlation, row in rows.items():
            scope, _, terminal = self.bindings[correlation]
            require(row["conversation"] == scope["conversation"] and row["turn"] == scope["turn"]
                    and row["binding"] == terminal["binding"], "session lost scoped correlation")
            if self.mode == "unknown":
                require(row["receipt"] is None, "unavailable outcome was reported as settled")
                continue
            expected = {k: terminal[k] for k in ("attempt", "state", "model", "served_model",
                                                "delivery", "provider_state", "usage")}
            expected.update({k: terminal[k] for k in ("detail", "retry_after_secs")
                             if terminal[k] is not None})
            # Exact equality also rejects prompt text, file contents, tool names/arguments
            # or other payloads accidentally persisted in this accounting projection.
            require(json.loads(row["receipt"]) == expected, "incorrect or overbroad terminal receipt")

    async def connection(self, reader, writer):
        try:
            raw = await asyncio.wait_for(reader.readline(), 5)
            require(raw.endswith(b"\n"), "incomplete request")
            for frame in self.handle(json.loads(raw)):
                writer.write(json.dumps(frame).encode() + b"\n")
            await writer.drain()
        except Exception as error:
            self.errors.append(repr(error))
        finally:
            writer.close()
            await writer.wait_closed()


def write_pilot_config(root, workspace):
    (root / "config.toml").write_text(f'''schema_version = 3
composition = "minimal"
[memory]
backend = "none"
auto_save = false
[providers.models.openai.pilot]
kind = "tachi"
model = "{MODEL}"
max_tokens = 256
timeout_secs = 10
[risk_profiles.pilot]
level = "supervised"
allowed_tools = ["file_read"]
auto_approve = ["file_read"]
[agents.default]
model_provider = "openai.pilot"
risk_profile = "pilot"
[agents.default.workspace]
path = {json.dumps(str(workspace))}
''')


async def run_cli(prefix, args, workspace, env):
    proc = await asyncio.create_subprocess_exec(*prefix, *args, cwd=workspace, env=env,
                                              stdin=asyncio.subprocess.DEVNULL,
                                              stdout=asyncio.subprocess.PIPE,
                                              stderr=asyncio.subprocess.PIPE)
    try:
        stdout, stderr = await asyncio.wait_for(proc.communicate(), 40)
        return proc.returncode, stdout, stderr
    finally:
        if proc.returncode is None:
            proc.kill()
            await proc.wait()


async def gateway_tool_turn(root, workspace, prefix, env, broker):
    # Exercise the shipping CLI websocket client and authenticated /ws/chat handler.
    token = uuid.uuid4().hex
    token_hash = hashlib.sha256(token.encode()).hexdigest()
    with (root / "config.toml").open("a") as config:
        config.write(f'\n[gateway]\nrequire_pairing = true\npaired_tokens = ["{token_hash}"]\n')
    gateway = await asyncio.create_subprocess_exec(
        *prefix, "gateway", "start", "--host", "127.0.0.1", "-p", "0", cwd=workspace,
        env=env, stdin=asyncio.subprocess.DEVNULL, stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.STDOUT)
    try:
        async def ready():
            while line := await gateway.stdout.readline():
                address = re.search(rb"Gateway listening on http://(127\.0\.0\.1:\d+)", line)
                if address:
                    return "ws://" + address[1].decode()
            raise AssertionError(f"gateway exited before listening: {await gateway.wait()}")
        url = await asyncio.wait_for(ready(), 15)
        chat = ["chat", "-a", "default", "-s", "pilot-ws", "--gateway", url,
                "-m", "Read marker.txt using file_read."]
        status, _, stderr = await run_cli(prefix, chat, workspace, {**env, "REI_GATEWAY_TOKEN": "invalid"})
        require(status != 0 and b"401" in stderr and not broker.requests,
                f"unauthenticated client was not refused before inference: {stderr[-600:]!r}")
        return await run_cli(prefix, chat, workspace, {**env, "REI_GATEWAY_TOKEN": token})
    finally:
        if gateway.returncode is None:
            gateway.terminate()
            try:
                await asyncio.wait_for(gateway.wait(), 3)
            except asyncio.TimeoutError:
                gateway.kill()
                await gateway.wait()


async def scenario(binary, root, mode, *, gateway=False):
    workspace = root / "workspace"
    workspace.mkdir()
    marker = str(uuid.uuid4())
    (workspace / "marker.txt").write_text(marker)
    tachi_home = root / "tachi"
    socket = tachi_home / "inference" / "v1.sock"
    socket.parent.mkdir(mode=0o700, parents=True)
    broker = Broker(mode, marker, root)
    direct_connections = []

    async def direct_probe(_reader, writer):
        direct_connections.append(True)
        writer.close()
        await writer.wait_closed()

    server = await asyncio.start_unix_server(broker.connection, path=socket, limit=262145)
    socket.chmod(0o600)
    async with server, await asyncio.start_server(direct_probe, "127.0.0.1", 0) as canary:
        proxy = f"http://127.0.0.1:{canary.sockets[0].getsockname()[1]}"
        write_pilot_config(root, workspace)
        if mode == "protocol-error":
            with (root / "config.toml").open("a") as config:
                config.write("\n[cost]\nenabled = true\n")
        prefix = [str(binary), "--config-dir", str(root)]
        if sys.platform == "darwin":
            policy = ('(version 1)(allow default)(deny network-outbound (remote ip "*:*"))'
                      '(allow network-outbound (remote ip "localhost:*"))')
            prefix = ["/usr/bin/sandbox-exec", "-p", policy, *prefix]
        env = {"HOME": str(root), "PATH": os.defpath, "TACHI_HOME": str(tachi_home),
               "XDG_CONFIG_HOME": str(root / "xdg"), "HTTPS_PROXY": proxy, "HTTP_PROXY": proxy,
               "ALL_PROXY": proxy, "ZEROCLAW_DATA_DIR": str(root / "data")}
        if gateway:
            status, stdout, stderr = await gateway_tool_turn(root, workspace, prefix, env, broker)
        else:
            prompt = "Read marker.txt using file_read." if mode == "tool" else "Reply to this fixture."
            status, stdout, stderr = await run_cli(prefix, ["agent", "-a", "default", "-m", prompt],
                                                   workspace, env)
    require(not broker.errors, f"{mode} socket errors: {broker.errors}")
    require(not direct_connections, f"{mode} attempted direct HTTP")
    report = (stdout + stderr).decode(errors="replace")[-3000:]
    if mode == "locked":
        require(status != 0 and "credential_denied" in report, f"{mode}: {report}")
    elif mode == "protocol-error":
        require(status != 0 and "protocol_error" in report, f"{mode}: {report}")
        ledger, = root.rglob("costs.jsonl")
        rows = [json.loads(line) for line in ledger.read_text().splitlines()]
        invocation, = broker.bindings
        settled = [row["usage"] for row in rows if row.get("id") == f"tachi:{invocation}"]
        require(len(settled) == 1 and settled[0]["total_tokens"] == 11
                and settled[0]["cost_usd"] == 11 / 1_000_000, "lost or duplicate charged error")
    elif mode == "rate-limited":
        require(status != 0 and "outcome_unknown" in report, f"{mode}: {report}")
    elif mode == "unknown":
        require(status != 0 and "unavailable" in report.lower(), f"{mode}: {report}")
    elif mode == "lost-output":
        require(status != 0 and "output" in report.lower(), f"{mode}: {report}")
    else:
        require(status == 0 and stdout.decode().splitlines().count(f"fixture-{mode}-ok") == 1,
                f"{mode}: {report}")
    rounds = 2 if mode == "tool" else 1
    expected = ["hello", "admit", "invoke"] * rounds
    if mode in ("interrupted", "lost-output", "unknown"):
        expected.append("receipt")
    require(broker.requests == expected, f"{mode} unexpected calls: {broker.requests}")
    require(broker.upstream_sends == (0 if mode == "locked" else rounds),
            f"{mode} duplicated or lost send")
    if mode == "tool":
        scopes = [entry[0] for entry in broker.bindings.values()]
        require(scopes[0] == scopes[1], "tool round escaped its foreground turn")
    broker.check_session_receipts()
    if gateway:
        require(stdout.decode().splitlines().count("→ file_read") == 1,
                "gateway did not report exactly one file_read call")
        require({row["session_key"] for row in session_calls(root).values()} == {"gw_pilot-ws"},
                "receipt was not bound to the authenticated gateway session")
    label = "gateway-" + mode if gateway else mode
    print(f"PASS {label}: {' '.join(broker.requests)}; {broker.upstream_sends} simulated sends")


async def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rei", required=True, type=Path, help="ReiClaw candidate executable")
    binary = parser.parse_args().rei.resolve(strict=True)
    # A short temporary path fits macOS sockaddr_un.sun_path.
    with tempfile.TemporaryDirectory(prefix="rei-broker-", dir="/tmp") as directory:
        for mode in ("text", "tool", "locked", "interrupted", "lost-output", "unknown", "rate-limited", "protocol-error"):
            root = Path(directory) / mode
            root.mkdir(mode=0o700)
            await scenario(binary, root, mode)
        root = Path(directory) / "gateway"
        root.mkdir(mode=0o700)
        await scenario(binary, root, "tool", gateway=True)


if __name__ == "__main__":
    asyncio.run(main())
