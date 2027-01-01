#!/usr/bin/env python3
"""Checks the Claude Code behaviour Cloneyard relies on; README.md next to this file says how to run it."""

import argparse
import base64
import ctypes
import gzip
import json
import os
import platform
import re
import select
import shlex
import shutil
import signal
import struct
import subprocess
import sys
import threading
import time
import uuid
import warnings
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

SPIKE_VERSION = "0.3.0"
MIN_CC_FOR_OSC7501 = (2, 1, 295)
PONG_PROMPT = "Reply with exactly one word: pong"
MARK = "CY-MARK-7"
REFRESH_ERR = "failed to refresh oauth token"
TELEMETRY_ENV = (
    "CLAUDE_CODE_ENABLE_TELEMETRY", "OTEL_METRICS_EXPORTER", "OTEL_LOGS_EXPORTER", "OTEL_TRACES_EXPORTER",
    "OTEL_EXPORTER_OTLP_PROTOCOL", "OTEL_EXPORTER_OTLP_ENDPOINT", "DISABLE_TELEMETRY",
    "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
)
AUTH_ACCOUNT_IDS = {"orgId": "<org id>", "orgName": "<org name>"}
OTEL_ACCOUNT_IDS = {
    "organization.id": "<org id>", "user.account_uuid": "<account uuid>",
    "user.account_id": "<account id>", "user.id": "<user id>",
}

# --------------------------------------------------------------------------- results


class Result:
    def __init__(self, test_id):
        self.id = test_id
        self.status = "PASS"
        self.summary = ""
        self.checks = []  # (name, ok|None, note, critical)
        self.data = {}
        self.started = time.time()
        self.seconds = 0.0

    def check(self, name, ok, note="", critical=True):
        self.checks.append({"name": name, "ok": ok, "note": note, "critical": critical})
        return ok

    def finish(self, summary=None):
        self.seconds = round(time.time() - self.started, 1)
        if self.status in ("SKIP", "INFO"):
            pass
        elif any(c["ok"] is False and c["critical"] for c in self.checks):
            self.status = "FAIL"
        elif any(c["ok"] is False for c in self.checks):
            self.status = "WARN"
        if summary is not None:
            self.summary = summary
        elif not self.summary:
            bad = [c["name"] for c in self.checks if c["ok"] is False]
            self.summary = ("failed: " + ", ".join(bad)) if bad else "all checks passed"
        return self

    def skip(self, why):
        self.status = "SKIP"
        self.summary = why
        return self.finish()

    def as_dict(self):
        return {
            "id": self.id,
            "status": self.status,
            "summary": self.summary,
            "seconds": self.seconds,
            "checks": self.checks,
            "data": self.data,
        }


# --------------------------------------------------------------------------- context


class Ctx:
    def __init__(self, args):
        self.args = args
        self.claude = args.claude or shutil.which("claude")
        self.model = args.model
        self.config_dir = os.path.abspath(os.path.expanduser(args.config_dir)) if args.config_dir else None
        stamp = time.strftime("%Y%m%d-%H%M%S")
        self.out = Path(args.out or f"cloneyard-spike-{stamp}").resolve()
        self.work = self.out / "work"
        self.out.mkdir(parents=True, exist_ok=True)
        self.work.mkdir(exist_ok=True)
        self.version = None
        self.help_main = ""
        self.help_agents = ""
        self.manual_mode = "manual"
        self.logged_in = None  # None = unknown
        self.model_ok = None  # set by the model_probe test
        self.model_err = ""
        self.secrets = []
        self.account_ids = {}
        self.repos = []  # (path, config_dir) to purge from Claude Code at the end
        tok = os.environ.get("CLAUDE_CODE_OAUTH_TOKEN")
        if tok:
            self.secrets.append(tok)
        key = os.environ.get("ANTHROPIC_API_KEY")
        if key:
            self.secrets.append(key)

    def env(self, extra=None, config_dir=None, pty=False):
        """The user's env without what makes Claude Code think it runs inside another session, or bill an API key."""
        env = {}
        for k, v in os.environ.items():
            if k.startswith("CLAUDE_CODE_") and k != "CLAUDE_CODE_OAUTH_TOKEN":
                continue
            if k in ("CLAUDECODE", "CLAUDE_PID", "CLAUDE_CONFIG_DIR") or k.startswith("OTEL_"):
                continue
            if k == "ANTHROPIC_API_KEY" and not self.args.keep_api_key:
                continue
            if pty and k in (
                "TMUX", "TMUX_PANE", "STY", "TERM_PROGRAM", "TERM_PROGRAM_VERSION", "ZELLIJ",
                "KITTY_WINDOW_ID", "WEZTERM_PANE", "VTE_VERSION", "WT_SESSION",
            ):
                continue
            env[k] = v
        env["DISABLE_AUTOUPDATER"] = "1"
        for k in ("NO_PROXY", "no_proxy"):  # the OTel receiver is local; keep proxies out of it
            cur = env.get(k, "")
            env[k] = ",".join(x for x in (cur, "127.0.0.1", "localhost") if x)
        cfg = config_dir or self.config_dir
        if cfg:
            env["CLAUDE_CONFIG_DIR"] = cfg
        if pty:
            env["TERM"] = "xterm-256color"
            env["COLORTERM"] = "truecolor"
        if extra:
            env.update(extra)
        return env

    def repo(self, name, config_dir=None):
        d = self.work / name
        self.repos.append((d, config_dir))
        if d.exists():
            shutil.rmtree(d)
        d.mkdir(parents=True)
        (d / "README.md").write_text("# cloneyard spike scratch repo\n")
        if shutil.which("git"):
            subprocess.run(["git", "init", "-q"], cwd=d, check=False)
        return d

    def mask(self, text):
        for value, label in self.account_ids.items():
            text = text.replace(value, label)
        for s in self.secrets:
            if s and len(s) > 8:
                text = text.replace(s, s[:6] + "***")
        text = re.sub(r"sk-ant-[A-Za-z0-9_\-]{8,}", "sk-ant-***", text)
        text = re.sub(
            r"([A-Za-z0-9._%+\-])[A-Za-z0-9._%+\-]*@([A-Za-z0-9.\-]+\.[A-Za-z]{2,})",
            r"\1***@\2",
            text,
        )
        return text


def run(argv, env=None, cwd=None, timeout=60, stdin_data=None):
    t0 = time.time()
    try:
        p = subprocess.run(
            argv, env=env, cwd=cwd, timeout=timeout, capture_output=True,
            input=stdin_data.encode() if stdin_data is not None else None,
        )
        return p.returncode, p.stdout.decode(errors="replace"), p.stderr.decode(errors="replace"), time.time() - t0
    except subprocess.TimeoutExpired as e:
        out = (e.stdout or b"").decode(errors="replace")
        err = (e.stderr or b"").decode(errors="replace")
        return None, out, err + "\n[spike] timed out", time.time() - t0
    except FileNotFoundError as e:
        return 127, "", str(e), 0.0


def tail(text, n=1200):
    text = text or ""
    return text if len(text) <= n else "..." + text[-n:]


def parse_version(s):
    m = re.search(r"(\d+)\.(\d+)\.(\d+)", s or "")
    return tuple(int(x) for x in m.groups()) if m else None


def wait_until(pred, timeout, step=0.25):
    end = time.time() + timeout
    while time.time() < end:
        v = pred()
        if v:
            return v
        time.sleep(step)
    return pred()


# --------------------------------------------------------------------------- hooks plugin

HOOK_PY = r'''#!/usr/bin/env python3
import json, os, sys, time
src, log = sys.argv[1], sys.argv[2]
TELEMETRY = %s
try:
    data = json.load(sys.stdin)
except Exception:
    data = {}
rec = {
    "t": time.time(), "source": src, "event": data.get("hook_event_name"),
    "session_id": data.get("session_id"), "transcript_path": data.get("transcript_path"),
    "cwd": data.get("cwd"), "tool_name": data.get("tool_name"), "tool_use_id": data.get("tool_use_id"),
    "tool_input": data.get("tool_input"), "keys": sorted(data.keys()),
    "notification_type": data.get("notification_type"), "start_source": data.get("source"),
    "config_dir_env": os.environ.get("CLAUDE_CONFIG_DIR"),
    "telemetry_env": {k: (v if k != "OTEL_EXPORTER_OTLP_ENDPOINT" or v.startswith("http://127.0.0.1") else "<not ours>")
                      for k, v in os.environ.items() if k in TELEMETRY},
}
with open(log, "a") as f:
    f.write(json.dumps(rec) + "\n")
'''

HOOK_PY = HOOK_PY % (repr(TELEMETRY_ENV),)

HOOK_EVENTS = [
    "SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "PostToolUseFailure", "Notification",
    "SubagentStart", "SubagentStop", "PreCompact", "Stop", "SessionEnd",
]
TOOL_EVENTS = ("PreToolUse", "PostToolUse", "PostToolUseFailure")
# The hooks a headless turn with a tool call fires; the others need a failure, a subagent, a compaction or a prompt.
HEADLESS_HOOKS = {"SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "Stop"}


def hook_block(command):
    hooks = {}
    for ev in HOOK_EVENTS:
        entry = {"hooks": [{"type": "command", "command": command}]}
        if ev in TOOL_EVENTS:
            entry["matcher"] = "*"
        hooks[ev] = [entry]
    return hooks


def make_plugin(ctx, name, log_path):
    root = ctx.work / name
    if root.exists():
        shutil.rmtree(root)
    (root / ".claude-plugin").mkdir(parents=True)
    (root / "hooks").mkdir()
    hook_py = root / "hook.py"
    hook_py.write_text(HOOK_PY)
    hook_py.chmod(0o755)
    (root / ".claude-plugin" / "plugin.json").write_text(json.dumps(
        {"name": "cy-spike", "version": "0.0.1", "description": "Cloneyard spike hooks"}, indent=2))
    cmd = f"{shlex.quote(sys.executable)} {shlex.quote(str(hook_py))} plugin {shlex.quote(str(log_path))}"
    (root / "hooks" / "hooks.json").write_text(json.dumps({"hooks": hook_block(cmd)}, indent=2))
    return root, hook_py


def settings_hooks(hook_py, log_path):
    cmd = f"{shlex.quote(sys.executable)} {shlex.quote(str(hook_py))} settings {shlex.quote(str(log_path))}"
    return {"hooks": hook_block(cmd)}


def read_jsonl(path):
    out = []
    try:
        with open(path) as f:
            for line in f:
                line = line.strip()
                if line:
                    try:
                        out.append(json.loads(line))
                    except ValueError:
                        pass
    except FileNotFoundError:
        pass
    return out


# --------------------------------------------------------------------------- OTel receiver


def _attr_value(v):
    for k in ("stringValue", "intValue", "doubleValue", "boolValue"):
        if k in v:
            return v[k]
    if "arrayValue" in v:
        return [_attr_value(x) for x in v["arrayValue"].get("values", [])]
    return v


def _attrs(lst):
    return {a.get("key"): _attr_value(a.get("value", {})) for a in (lst or [])}


class OtelReceiver:
    """Minimal OTLP/HTTP receiver: stores every POST, understands the JSON encoding."""

    def __init__(self, path, port=0):
        self.path = path
        self.posts = []
        self.lock = threading.Lock()
        rec = self

        class H(BaseHTTPRequestHandler):
            def do_POST(self):
                n = int(self.headers.get("Content-Length") or 0)
                body = self.rfile.read(n)
                if (self.headers.get("Content-Encoding") or "").lower() == "gzip":
                    try:
                        body = gzip.decompress(body)
                    except OSError:
                        pass
                ctype = self.headers.get("Content-Type") or ""
                try:
                    data = json.loads(body)
                except ValueError:
                    data = None
                item = {"t": time.time(), "path": self.path, "ctype": ctype, "bytes": len(body),
                        "auth": self.headers.get("Authorization"), "data": data}
                with rec.lock:
                    rec.posts.append(item)
                    with open(rec.path, "a") as f:
                        f.write(json.dumps(item) + "\n")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(b"{}")

            def log_message(self, *a):
                pass

        self.srv = ThreadingHTTPServer(("127.0.0.1", port), H)
        self.port = self.srv.server_address[1]
        self.thread = threading.Thread(target=self.srv.serve_forever, daemon=True)
        self.thread.start()

    def stop(self):
        self.srv.shutdown()
        self.srv.server_close()

    def env(self, traces=True):
        e = {
            "CLAUDE_CODE_ENABLE_TELEMETRY": "1",
            "OTEL_METRICS_EXPORTER": "otlp",
            "OTEL_LOGS_EXPORTER": "otlp",
            "OTEL_EXPORTER_OTLP_PROTOCOL": "http/json",
            "OTEL_EXPORTER_OTLP_ENDPOINT": f"http://127.0.0.1:{self.port}",
            "OTEL_METRIC_EXPORT_INTERVAL": "2000",
            "OTEL_LOGS_EXPORT_INTERVAL": "1000",
            "OTEL_LOG_TOOL_DETAILS": "1",
        }
        if traces:
            e["CLAUDE_CODE_ENHANCED_TELEMETRY_BETA"] = "1"
            e["OTEL_TRACES_EXPORTER"] = "otlp"
        return e

    def _snapshot(self):
        with self.lock:
            return list(self.posts)

    def events(self):
        out = []
        for p in self._snapshot():
            d = p["data"]
            if not p["path"].endswith("/v1/logs") or not isinstance(d, dict):
                continue
            for rl in d.get("resourceLogs", []):
                for sl in rl.get("scopeLogs", []):
                    for lr in sl.get("logRecords", []):
                        a = _attrs(lr.get("attributes"))
                        body = lr.get("body", {})
                        name = a.get("event.name") or (body.get("stringValue") if isinstance(body, dict) else None)
                        out.append((name, a))
        return out

    def metric_names(self):
        names = set()
        for p in self._snapshot():
            d = p["data"]
            if not p["path"].endswith("/v1/metrics") or not isinstance(d, dict):
                continue
            for rm in d.get("resourceMetrics", []):
                for sm in rm.get("scopeMetrics", []):
                    for m in sm.get("metrics", []):
                        names.add(m.get("name"))
        return names

    def count(self, suffix):
        return sum(1 for p in self._snapshot() if p["path"].endswith(suffix))

    def posts_to(self, suffix):
        return [p for p in self._snapshot() if p["path"].endswith(suffix)]

    def non_json(self):
        return [p["ctype"] for p in self._snapshot() if p["data"] is None]


# --------------------------------------------------------------------------- fake API


class FakeApi:
    """The Messages API on localhost: keeps every request and answers "pong", so a test reads what the model would get."""

    def __init__(self):
        self.requests = []
        api = self

        class H(BaseHTTPRequestHandler):
            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"{}")
                message = self.path.split("?")[0].endswith("/v1/messages")
                if message:
                    api.requests.append(body)
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream" if message else "application/json")
                self.end_headers()
                self.wfile.write(api.pong(body.get("model")) if message else b"{}")

            def log_message(self, *a):
                pass

        self.srv = ThreadingHTTPServer(("127.0.0.1", 0), H)
        self.url = f"http://127.0.0.1:{self.srv.server_address[1]}"
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()

    @staticmethod
    def pong(model):
        message = {"id": "msg_spike", "type": "message", "role": "assistant", "model": model, "content": [],
                   "stop_reason": None, "stop_sequence": None, "usage": {"input_tokens": 1, "output_tokens": 1}}
        events = [
            {"type": "message_start", "message": message},
            {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
            {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "pong"}},
            {"type": "content_block_stop", "index": 0},
            {"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": None},
             "usage": {"output_tokens": 1}},
            {"type": "message_stop"},
        ]
        return "".join(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n" for e in events).encode()

    def stop(self):
        self.srv.shutdown()
        self.srv.server_close()


# --------------------------------------------------------------------------- stream-json session


class StreamSession:
    def __init__(self, argv, env, cwd, out_path, err_path, group=False):
        self.out_path = out_path
        self.msgs = []
        self.lock = threading.Lock()
        self.err_f = open(err_path, "wb")
        self.p = subprocess.Popen(
            argv, env=env, cwd=cwd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.err_f,
            start_new_session=group,
        )
        self.thread = threading.Thread(target=self._read, daemon=True)
        self.thread.start()

    def _read(self):
        with open(self.out_path, "a") as f:
            for raw in self.p.stdout:
                line = raw.decode(errors="replace").strip()
                if not line:
                    continue
                try:
                    obj = json.loads(line)
                except ValueError:
                    obj = {"type": "_unparsed", "line": line}
                f.write(json.dumps(redact_init(obj)) + "\n")
                f.flush()
                with self.lock:
                    self.msgs.append((time.time(), obj))

    def send_user(self, text):
        msg = {"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": text}]}}
        self.p.stdin.write((json.dumps(msg) + "\n").encode())
        self.p.stdin.flush()

    def snapshot(self):
        with self.lock:
            return [m for _, m in self.msgs]

    def of_type(self, t, subtype=None):
        return [m for m in self.snapshot() if m.get("type") == t and (subtype is None or m.get("subtype") == subtype)]

    def wait_results(self, n, timeout):
        return wait_until(lambda: len(self.of_type("result")) >= n or self.p.poll() is not None, timeout)

    def close(self, timeout=30):
        """Closes stdin and waits for the process; `ended_on_eof` tells whether it ended without a signal."""
        try:
            self.p.stdin.close()
        except OSError:
            pass
        try:
            self.p.wait(timeout=timeout)
            self.ended_on_eof = True
        except subprocess.TimeoutExpired:
            self.ended_on_eof = False
            self.p.terminate()
            try:
                self.p.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.p.kill()
        self.thread.join(timeout=5)
        self.err_f.close()
        return self.p.returncode

    def terminate_group(self, grace=5):
        """Sends SIGTERM to the process group, as the daemon does to a clone; gives the status and the seconds it took, or None past `grace`."""
        t0 = time.time()
        try:
            os.killpg(self.p.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        try:
            self.p.wait(timeout=grace)
            took = time.time() - t0
        except subprocess.TimeoutExpired:
            took = None
            os.killpg(self.p.pid, signal.SIGKILL)
            self.p.wait()
        self.thread.join(timeout=5)
        self.err_f.close()
        return self.p.returncode, took


def redact_init(obj):
    """system/init lists the user's own commands, skills, agents and plugins: keep only their counts."""
    if obj.get("type") != "system" or obj.get("subtype") != "init":
        return obj
    out = dict(obj)
    for k in ("slash_commands", "skills", "agents", "plugins", "mcp_servers", "terminal_slash_commands", "memory_paths"):
        if isinstance(out.get(k), (list, dict)):
            out[k] = f"<{len(out[k])} items>"
    return out


def refresh_error(text):
    return REFRESH_ERR in (text or "").lower()


def tool_results(msgs):
    """(is_error, text) for every tool_result block the CLI echoed back."""
    out = []
    for m in msgs:
        if m.get("type") != "user":
            continue
        content = (m.get("message") or {}).get("content")
        if not isinstance(content, list):
            continue
        for b in content:
            if isinstance(b, dict) and b.get("type") == "tool_result":
                c = b.get("content")
                if isinstance(c, list):
                    c = " ".join(x.get("text", "") for x in c if isinstance(x, dict))
                out.append((bool(b.get("is_error")), str(c)[:400]))
    return out


# --------------------------------------------------------------------------- PTY driver

ANSI_CUF = re.compile(rb"\x1b\[\d*C")
ANSI_ALL = re.compile(
    rb"\x1b\[[0-?]*[ -/]*[@-~]"  # CSI
    rb"|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)"  # OSC
    rb"|\x1b[P_^][^\x1b]*\x1b\\"  # DCS, APC (kitty graphics), PM
    rb"|\x1b[@-Z\\-_]"
)
OSC7501 = re.compile(rb"\x1b\]7501;([^\x07\x1b]*)(?:\x07|\x1b\\)")
QUERIES = re.compile(
    rb"\x1b\]7501;\?(?:\x07|\x1b\\)"  # program status probe
    rb"|\x1b\[0?c"  # DA1
    rb"|\x1b\[>0?q"  # XTVERSION
    rb"|\x1b\[6n"  # cursor position
    rb"|\x1b\]1[01];\?(?:\x07|\x1b\\)"  # fg/bg colour
    rb"|\x1b\[\?(\d+)\$p"  # DECRQM
)


def decode_7501(payload):
    rec = {}
    for part in payload.decode(errors="replace").split(":"):
        if "=" not in part:
            continue
        k, v = part.split("=", 1)
        if k in ("msg", "title") and v:
            try:
                v = base64.b64decode(v + "=" * (-len(v) % 4)).decode(errors="replace")
            except ValueError:
                pass
        rec[k] = v
    return rec


class Pty:
    """Runs a program on a PTY and answers the terminal queries a TUI sends at startup, OSC 7501 included."""

    def __init__(self, argv, env, cwd, log_path, cols=120, rows=40, answer_7501=True):
        import pty
        import fcntl
        import termios

        self.answer_7501 = answer_7501
        self.buf = bytearray()
        self.lock = threading.Lock()
        self.reports = []  # (t, dict)
        self.probe_seen = False
        self.log = open(log_path, "wb")
        with warnings.catch_warnings():
            warnings.simplefilter("ignore", DeprecationWarning)
            pid, fd = pty.fork()
        if pid == 0:  # child
            try:
                os.chdir(cwd)
                os.execvpe(argv[0], argv, env)
            finally:
                os._exit(127)
        self.pid, self.fd = pid, fd
        fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
        self._q_pos = 0
        self._r_pos = 0
        self.exit_status = None
        self.thread = threading.Thread(target=self._read, daemon=True)
        self.thread.start()

    def _read(self):
        while True:
            try:
                r, _, _ = select.select([self.fd], [], [], 0.2)
                if not r:
                    if self._exited():
                        break
                    continue
                chunk = os.read(self.fd, 65536)
            except (OSError, ValueError):  # ValueError: hang_up() left fd at -1
                break
            if not chunk:
                break
            self.log.write(chunk)
            self.log.flush()
            with self.lock:
                self.buf += chunk
                self._answer()
                self._parse_reports()
        self._exited(block=True)

    def _exited(self, block=False):
        if self.exit_status is not None:
            return True
        try:
            pid, status = os.waitpid(self.pid, 0 if block else os.WNOHANG)
        except ChildProcessError:
            self.exit_status = -1
            return True
        if pid:
            self.exit_status = status
            return True
        return False

    def _answer(self):
        start = max(0, self._q_pos)
        last = None
        for m in QUERIES.finditer(self.buf, start):
            q = m.group(0)
            last = m.end()
            reply = None
            if q.startswith(b"\x1b]7501"):
                self.probe_seen = True
                if self.answer_7501:
                    reply = b"\x1b]7501;?\x1b\\"
            elif q.endswith(b"c"):
                reply = b"\x1b[?62;22c"
            elif q.endswith(b"q"):
                reply = b"\x1bP>|cloneyard-spike " + SPIKE_VERSION.encode() + b"\x1b\\"
            elif q == b"\x1b[6n":
                reply = b"\x1b[1;1R"
            elif q.startswith(b"\x1b]11"):
                reply = b"\x1b]11;rgb:1e1e/1e1e/1e1e\x1b\\"
            elif q.startswith(b"\x1b]10"):
                reply = b"\x1b]10;rgb:d4d4/d4d4/d4d4\x1b\\"
            elif q.endswith(b"$p"):
                reply = b"\x1b[?" + m.group(1) + b";2$y"
            if reply:
                self._write(reply)
        self._q_pos = last if last is not None else max(self._q_pos, len(self.buf) - 32)

    def _parse_reports(self):
        last = None
        for m in OSC7501.finditer(self.buf, self._r_pos):
            last = m.end()
            payload = m.group(1)
            if payload.startswith(b"?"):
                continue
            self.reports.append((time.time(), decode_7501(payload)))
        self._r_pos = last if last is not None else max(self._r_pos, len(self.buf) - 4096)

    def _write(self, data):
        try:
            os.write(self.fd, data)
        except OSError:
            pass

    def type(self, text):
        self._write(text.encode())

    def paste(self, text, enter=True):
        self._write(b"\x1b[200~" + text.encode() + b"\x1b[201~")
        if enter:
            time.sleep(0.4)
            self._write(b"\r")

    def screen(self, last_bytes=20000):
        with self.lock:
            raw = bytes(self.buf[-last_bytes:])
        raw = ANSI_CUF.sub(b" ", raw)
        return ANSI_ALL.sub(b"", raw).decode(errors="replace")

    def raw(self):
        with self.lock:
            return bytes(self.buf)

    def resize(self, cols, rows):
        import fcntl
        import termios

        fcntl.ioctl(self.fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))

    def settle(self, quiet=1.2, limit=10):
        """Waits until the program has printed nothing for `quiet` seconds."""
        end = time.time() + limit
        last, since = self.size(), time.time()
        while time.time() < end:
            time.sleep(0.1)
            if self.size() != last:
                last, since = self.size(), time.time()
            elif time.time() - since >= quiet:
                return

    def hang_up(self):
        """Closes the master side, as a terminal that goes away does."""
        fd, self.fd = self.fd, -1
        os.close(fd)

    def states(self, since=0.0):
        with self.lock:
            return [r for t, r in self.reports if t >= since and not r.get("id")]

    def timed_states(self, since=0.0):
        with self.lock:
            return [(t, r) for t, r in self.reports if t >= since and not r.get("id")]

    def wait_state_t(self, pred, timeout, since=0.0):
        """First root report matching pred at or after `since`, as (time, report)."""
        return wait_until(lambda: next(((t, r) for t, r in self.timed_states(since) if pred(r)), None), timeout)

    def wait_state(self, pred, timeout, since=0.0):
        hit = self.wait_state_t(pred, timeout, since)
        return hit[1] if hit else None

    def idle_for(self, seconds):
        """True when the latest root reports are all idle, the first of them at least `seconds` ago."""
        start = None
        for t, r in reversed(self.timed_states()):
            if r.get("state") != "idle":
                break
            start = t
        return start is not None and time.time() - start >= seconds

    def size(self):
        with self.lock:
            return len(self.buf)

    def screen_since(self, offset):
        with self.lock:
            raw = bytes(self.buf[offset:])
        raw = ANSI_CUF.sub(b" ", raw)
        return ANSI_ALL.sub(b"", raw).decode(errors="replace")

    def close(self, grace=8):
        if self.exit_status is None:
            self.type("/exit")
            time.sleep(0.5)
            self._write(b"\r")
            wait_until(lambda: self.exit_status is not None, grace)
        for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGKILL):
            if self.exit_status is not None:
                break
            try:
                os.kill(self.pid, sig)
            except ProcessLookupError:
                break
            wait_until(lambda: self.exit_status is not None, 3)
        self.thread.join(timeout=3)
        self.log.close()
        if self.fd >= 0:
            try:
                os.close(self.fd)
            except OSError:
                pass


class StatusOnlyPty(Pty):
    """A terminal that answers the OSC 7501 probe and no other query, as Cloneyard's holder does."""

    def _answer(self):
        last = None
        for m in QUERIES.finditer(self.buf, max(0, self._q_pos)):
            last = m.end()
            if m.group(0).startswith(b"\x1b]7501"):
                self.probe_seen = True
                self._write(b"\x1b]7501;?\x1b\\")
        self._q_pos = last if last is not None else max(self._q_pos, len(self.buf) - 32)


PRIVATE_MODE = re.compile(rb"\x1b\[\?([\d;]+)([hl])")


def private_modes(raw):
    """The private modes (`CSI ? n h`/`l`) that `raw` sets, each as it last set it."""
    modes = {}
    for m in PRIVATE_MODE.finditer(raw):
        for n in m.group(1).split(b";"):
            if n:
                modes[int(n)] = m.group(2) == b"h"
    return modes


def exit_code(status):
    return os.waitstatus_to_exitcode(status) if status is not None and status >= 0 else None


DIALOGS = [
    # (name, words that must all be on screen ignoring spaces and case, the row to pick or None for the default)
    ("trust", ("trust", "folder"), "yes"),
    ("trust", ("trust", "proceed"), "yes"),
    ("theme", ("theme", "dark"), None),
    ("renderer", ("fullscreenrenderer", "notnow"), "notnow"),
    ("remote-control", ("remotecontrol", "enable"), None),
    ("continue", ("pressenter",), None),
]
CURSOR = ("\u276f", ">")  # the selected row of a menu starts with one of these


def _selected_row(norm):
    """Text right after the last menu cursor without its number, e.g. 'no,exit' or 'notnow'."""
    best = None
    for c in CURSOR:
        i = norm.rfind(c)
        if i >= 0 and (best is None or i > best):
            best = i
    return re.sub(r"^\d+\.", "", norm[best + 1:best + 16]) if best is not None else ""


def _pick_row(p, mark, row):
    """Moves the menu cursor down to the row starting with `row`, then presses Enter."""
    for _ in range(4):
        if _selected_row(re.sub(r"\s+", "", p.screen_since(mark).lower())).startswith(row):
            break
        mark = p.size()
        p._write(b"\x1b[B")  # down
        time.sleep(0.7)
    time.sleep(0.3)
    p._write(b"\r")


def handle_startup_dialogs(p, timeout, ready):
    """Answers first-run screens until `ready()`, reading only what was printed since the last key press."""
    pressed, mark, last = [], 0, 0.0
    end = time.time() + timeout
    while time.time() < end:
        if ready():
            return True, pressed
        if p.exit_status is not None:
            return False, pressed
        if time.time() - last > 1.5:
            norm = re.sub(r"\s+", "", p.screen_since(mark).lower())
            for name, words, row in DIALOGS:
                if all(w in norm for w in words) and pressed.count(name) < 2:
                    time.sleep(0.5)
                    start = mark
                    mark = p.size()
                    if row:
                        _pick_row(p, start, row)
                        mark = p.size()
                    else:
                        p._write(b"\r")
                    pressed.append(name)
                    last = time.time()
                    break
        time.sleep(0.3)
    return bool(ready()), pressed


def trust_key(ctx, folder, config_dir=None):
    """Marks `folder` as trusted in the account's `.claude.json`, as Cloneyard does before a clone starts."""
    cfg = config_dir or ctx.config_dir
    path = Path(cfg) / ".claude.json" if cfg else Path.home() / ".claude.json"
    try:
        config = json.loads(path.read_text())
    except FileNotFoundError:
        config = {}
    config.setdefault("projects", {}).setdefault(str(folder), {})["hasTrustDialogAccepted"] = True
    temporary = path.with_name(".claude.json.spike")
    temporary.write_text(json.dumps(config, indent=2))
    os.chmod(temporary, 0o600)
    os.rename(temporary, path)


def trust_folder(ctx, folder, config_dir=None):
    """Accepts the trust dialog once, because `claude --bg` refuses an untrusted folder; no model call."""
    p = Pty([ctx.claude], ctx.env(pty=True, config_dir=config_dir), folder, ctx.out / "trust-pty.log")
    try:
        ok, pressed = handle_startup_dialogs(p, 45, lambda: p.idle_for(2))
    finally:
        p.close()
    return ok, pressed


# --------------------------------------------------------------------------- Landlock

LL_EXECUTE, LL_WRITE_FILE, LL_READ_FILE, LL_READ_DIR = 1 << 0, 1 << 1, 1 << 2, 1 << 3
LL_FS_V1 = (1 << 13) - 1
LL_REFER, LL_TRUNCATE = 1 << 13, 1 << 14
LL_FILE_RIGHTS = LL_EXECUTE | LL_WRITE_FILE | LL_READ_FILE | LL_TRUNCATE
SYS_CREATE, SYS_ADD, SYS_RESTRICT = 444, 445, 446  # same on x86_64, aarch64, riscv64


def _libc():
    libc = ctypes.CDLL(None, use_errno=True)
    libc.syscall.restype = ctypes.c_long
    return libc


def landlock_abi():
    try:
        libc = _libc()
        v = libc.syscall(SYS_CREATE, None, ctypes.c_size_t(0), ctypes.c_uint32(1))
        if v < 0:
            return -ctypes.get_errno()
        return v
    except (OSError, AttributeError):
        return None


def landlock_apply(ro_paths, rw_paths):
    abi = landlock_abi()
    if not abi or abi < 1:
        raise OSError(f"Landlock unavailable (abi={abi})")
    handled = LL_FS_V1 | (LL_REFER if abi >= 2 else 0) | (LL_TRUNCATE if abi >= 3 else 0)

    class RulesetAttr(ctypes.Structure):
        _fields_ = [("handled_access_fs", ctypes.c_uint64)]

    class PathBeneath(ctypes.Structure):
        _pack_ = 1
        _fields_ = [("allowed_access", ctypes.c_uint64), ("parent_fd", ctypes.c_int32)]

    libc = _libc()
    attr = RulesetAttr(handled)
    rfd = libc.syscall(SYS_CREATE, ctypes.byref(attr), ctypes.c_size_t(ctypes.sizeof(attr)), ctypes.c_uint32(0))
    if rfd < 0:
        raise OSError(ctypes.get_errno(), "landlock_create_ruleset")
    ro = LL_EXECUTE | LL_READ_FILE | LL_READ_DIR
    for paths, access in ((ro_paths, ro), (rw_paths, handled)):
        for path in paths:
            if not os.path.exists(path):
                continue
            acc = access & handled
            if not os.path.isdir(path):
                acc &= LL_FILE_RIGHTS
            pfd = os.open(path, os.O_PATH | os.O_CLOEXEC)
            rule = PathBeneath(acc, pfd)
            r = libc.syscall(SYS_ADD, ctypes.c_int(rfd), ctypes.c_int(1), ctypes.byref(rule), ctypes.c_uint32(0))
            os.close(pfd)
            if r < 0:
                raise OSError(ctypes.get_errno(), f"landlock_add_rule {path}")
    if libc.prctl(38, 1, 0, 0, 0) != 0:  # PR_SET_NO_NEW_PRIVS
        raise OSError(ctypes.get_errno(), "prctl(NO_NEW_PRIVS)")
    if libc.syscall(SYS_RESTRICT, ctypes.c_int(rfd), ctypes.c_uint32(0)) < 0:
        raise OSError(ctypes.get_errno(), "landlock_restrict_self")
    return abi


# The filter of cloneyard-sandbox: socket(AF_UNIX) other than datagram fails with EACCES, io_uring with EPERM,
# and a syscall of another ABI kills the process.
SECCOMP_ARCH = {"x86_64": (0xC000003E, 41), "aarch64": (0xC00000B7, 198)}
X32_BIT = 0x40000000
IO_URING = (425, 426, 427)
AF_UNIX, SOCK_STREAM, SOCK_SEQPACKET, SOCK_TYPE_MASK = 1, 1, 5, 0xF
RET_ALLOW, RET_KILL_PROCESS, RET_ERRNO = 0x7FFF0000, 0x80000000, 0x00050000
EACCES, EPERM = 13, 1


def seccomp_program():
    arch, socket_nr = SECCOMP_ARCH[platform.machine()]
    x32 = platform.machine() == "x86_64"
    sockets = [socket_nr] + ([socket_nr | X32_BIT] if x32 else [])
    io_uring = list(IO_URING) + ([nr | X32_BIT for nr in IO_URING] if x32 else [])
    ld, jeq, ret, alu_and = 0x20, 0x15, 0x06, 0x54
    prog = []  # (code, jt, jf, k) with jt/jf as labels until resolved

    def op(code, k, jt=0, jf=0):
        prog.append([code, jt, jf, k])

    op(ld, 4)
    op(jeq, arch, 1, 0)
    op(ret, RET_KILL_PROCESS)
    op(ld, 0)
    for nr in sockets:
        op(jeq, nr, "socket", 0)
    for nr in io_uring:
        op(jeq, nr, "eperm", 0)
    op(ret, RET_ALLOW)
    labels = {"socket": len(prog)}
    op(ld, 16)
    op(jeq, AF_UNIX, 0, "allow")
    op(ld, 24)
    op(alu_and, SOCK_TYPE_MASK)
    op(jeq, SOCK_STREAM, "eacces", 0)
    op(jeq, SOCK_SEQPACKET, "eacces", 0)
    labels["allow"] = len(prog)
    op(ret, RET_ALLOW)
    labels["eacces"] = len(prog)
    op(ret, RET_ERRNO | EACCES)
    labels["eperm"] = len(prog)
    op(ret, RET_ERRNO | EPERM)
    for i, ins in enumerate(prog):
        for j in (1, 2):
            if isinstance(ins[j], str):
                ins[j] = labels[ins[j]] - i - 1
    return prog


def seccomp_apply():
    class SockFilter(ctypes.Structure):
        _fields_ = [("code", ctypes.c_uint16), ("jt", ctypes.c_uint8), ("jf", ctypes.c_uint8), ("k", ctypes.c_uint32)]

    class SockFprog(ctypes.Structure):
        _fields_ = [("len", ctypes.c_uint16), ("filter", ctypes.POINTER(SockFilter))]

    prog = seccomp_program()
    filters = (SockFilter * len(prog))(*[SockFilter(*ins) for ins in prog])
    fprog = SockFprog(len(prog), filters)
    libc = _libc()
    if libc.prctl(38, 1, 0, 0, 0) != 0:  # PR_SET_NO_NEW_PRIVS
        raise OSError(ctypes.get_errno(), "prctl(NO_NEW_PRIVS)")
    if libc.prctl(22, 2, ctypes.byref(fprog), 0, 0) != 0:  # PR_SET_SECCOMP, SECCOMP_MODE_FILTER
        raise OSError(ctypes.get_errno(), "prctl(PR_SET_SECCOMP)")


def landlock_exec_main(argv):
    """Internal mode: --_landlock-exec [--rw P]... [--seccomp] -- CMD ARGS..."""
    rw, i, seccomp = [], 0, False
    while i < len(argv) and argv[i] != "--":
        if argv[i] == "--rw":
            rw.append(argv[i + 1])
            i += 2
        else:
            seccomp = seccomp or argv[i] == "--seccomp"
            i += 1
    cmd = argv[i + 1:]
    try:
        landlock_apply(["/"], rw)
        if seccomp:
            seccomp_apply()
    except OSError as e:
        sys.stderr.write(f"[spike] sandbox: {e}\n")
        os._exit(97)
    os.execvp(cmd[0], cmd)


def landlock_wrap(rw_paths, cmd, seccomp=False):
    argv = [sys.executable, os.path.abspath(__file__), "--_landlock-exec"]
    for p in rw_paths:
        argv += ["--rw", str(p)]
    if seccomp:
        argv.append("--seccomp")
    return argv + ["--"] + list(cmd)


# --------------------------------------------------------------------------- tests


def t_preflight(ctx, r):
    if not ctx.claude:
        r.check("claude on PATH", False, "install Claude Code or pass --claude")
        return r.finish("claude not found")
    r.data["claude"] = ctx.claude
    rc, out, err, _ = run([ctx.claude, "--version"], env=ctx.env())
    ctx.version = parse_version(out)
    r.data["version"] = out.strip()
    r.check("claude --version", rc == 0 and ctx.version is not None, tail(err))
    r.data["python"] = sys.version.split()[0]
    r.data["kernel"] = platform.release()
    r.data["arch"] = platform.machine()
    try:
        osr = dict(
            line.split("=", 1) for line in Path("/etc/os-release").read_text().splitlines() if "=" in line
        )
        r.data["os"] = osr.get("PRETTY_NAME", "").strip('"')
    except OSError:
        pass
    _, ctx.help_main, _, _ = run([ctx.claude, "--help"], env=ctx.env())
    _, ctx.help_agents, _, _ = run([ctx.claude, "agents", "--help"], env=ctx.env())
    if '"manual"' not in ctx.help_main and '"default"' in ctx.help_main:
        ctx.manual_mode = "default"
    r.data["manual_permission_mode"] = ctx.manual_mode
    flags = [
        "--bg", "--print", "--input-format", "--output-format", "--verbose", "--session-id", "--settings",
        "--plugin-dir", "--json-schema", "--permission-prompts", "--permission-mode", "--model", "--tools",
        "--allowedTools", "--remote-control", "--include-hook-events", "--append-system-prompt", "--worktree",
        "--no-chrome",
    ]
    missing = [f for f in flags if f not in ctx.help_main]
    r.check("flags in claude --help", not missing, "missing: " + ", ".join(missing) if missing else "")
    if "--append-system-prompt-file" not in ctx.help_main:
        r.data["note_hidden_flags"] = "--append-system-prompt-file is not listed in --help (documented, tested in headless)"
    cmds = ["agents", "attach", "logs", "stop", "rm", "setup-token", "auth"]
    missing_cmds = [c for c in cmds if not re.search(rf"^\s+{re.escape(c)}\b", ctx.help_main, re.M)]
    r.check("subcommands", not missing_cmds, "missing: " + ", ".join(missing_cmds) if missing_cmds else "")
    amissing = [f for f in ("--json", "--all", "--cwd") if f not in ctx.help_agents]
    r.check("claude agents flags", not amissing, ", ".join(amissing), critical=False)
    if ctx.version:
        r.check(
            f"version >= {'.'.join(map(str, MIN_CC_FOR_OSC7501))} (OSC 7501)",
            ctx.version >= MIN_CC_FOR_OSC7501, "", critical=False,
        )
    rc, out, err, _ = run([ctx.claude, "agents", "--json"], env=ctx.env(), timeout=30)
    n_sessions = 0
    try:
        lst = json.loads(out)
        r.data["agents_json_fields"] = sorted({k for e in lst if isinstance(e, dict) for k in e})
        n_sessions = len(lst) if isinstance(lst, list) else 0
        r.check("claude agents --json parses", isinstance(lst, list), f"{len(lst)} active session(s)", critical=False)
    except ValueError:
        r.check("claude agents --json parses", False, tail(out + err, 300), critical=False)
    r.data["proxy_env_set"] = sorted(k for k in os.environ if k.lower() in ("http_proxy", "https_proxy", "all_proxy", "no_proxy"))
    cfg = Path(ctx.config_dir) if ctx.config_dir else Path.home() / ".claude"
    seen = {}
    for f in (cfg / "settings.json", Path("/etc/claude-code/managed-settings.json")):
        try:
            env_keys = sorted(k for k in (json.loads(f.read_text()).get("env") or {}) if k in TELEMETRY_ENV)
            seen[str(f)] = env_keys
        except (OSError, ValueError, AttributeError):
            pass
    r.data["telemetry_keys_in_settings_env"] = seen
    if ctx.config_dir is None:
        n = n_sessions
        r.check("own config dir for tests", n == 0,
                f"{n} Claude Code session(s) share ~/.claude with the spike; OAuth refresh can clash. "
                "Use --config-dir ~/.local/share/cloneyard/accounts/<name>/claude", critical=False)
    return r.finish(f"Claude Code {r.data.get('version', '?')}, {r.data.get('os', platform.system())}")


def t_auth(ctx, r):
    rc, out, err, _ = run([ctx.claude, "auth", "status", "--json"], env=ctx.env(), timeout=30)
    try:
        st = json.loads(out)
    except ValueError:
        r.check("auth status --json", False, tail(out + err, 400), critical=False)
        return r.finish("could not read auth status")
    r.data["status"] = st
    ctx.logged_in = bool(st.get("loggedIn"))
    r.check("logged in", ctx.logged_in, "run `claude auth login` or set CLAUDE_CODE_OAUTH_TOKEN")
    key_src = st.get("apiKeySource")
    r.check("uses the plan, not an API key", not key_src, f"apiKeySource={key_src}" if key_src else "", critical=False)
    if os.environ.get("ANTHROPIC_API_KEY") and not ctx.args.keep_api_key:
        r.data["note"] = "ANTHROPIC_API_KEY is set in your shell; the spike removed it for child processes"
    return r.finish(f"{st.get('authMethod', '?')} via {st.get('apiProvider', '?')}, config {st.get('configDirectory', '?')}")


def t_first_run(ctx, r):
    """`cy account add` sets hasCompletedOnboarding instead of showing the first-run screens; no login, no model call."""
    theme, trust = ("theme", "dark"), ("trust", "folder")
    screens = {}
    for name, config in (("new", None), ("onboarded", {"hasCompletedOnboarding": True})):
        cfg = ctx.work / f"first-run-{name}"
        if cfg.exists():
            shutil.rmtree(cfg)
        cfg.mkdir(parents=True)
        if config:
            (cfg / ".claude.json").write_text(json.dumps(config))
        p = Pty([ctx.claude], ctx.env(pty=True, config_dir=str(cfg)), cfg, ctx.out / f"first-run-{name}-pty.log")
        try:
            shown = lambda: re.sub(r"\s+", "", p.screen().lower())
            wait_until(lambda: all(w in shown() for w in theme) or all(w in shown() for w in trust), 30)
            time.sleep(1)
            screens[name] = shown()
        finally:
            p.close()
            shutil.rmtree(cfg, ignore_errors=True)
    new, onboarded = screens["new"], screens["onboarded"]
    r.check("a new config dir starts with the theme picker", all(w in new for w in theme), tail(new, 400))
    r.check("hasCompletedOnboarding skips it to the trust dialog",
            all(w in onboarded for w in trust) and not all(w in onboarded for w in theme), tail(onboarded, 400))
    return r.finish()


def t_model_probe(ctx, r):
    """One tiny call first, so an auth problem shows up once instead of in every test."""
    repo = ctx.repo("model-probe")
    argv = [ctx.claude, "-p", PONG_PROMPT, "--model", ctx.model, "--output-format", "json", "--tools", ""]
    for attempt in (1, 2):
        rc, out, err, secs = run(argv, env=ctx.env(), cwd=repo, timeout=ctx.args.timeout)
        try:
            res = json.loads(out)
        except ValueError:
            res = {"is_error": True, "result": tail(out + err, 300)}
        text = str(res.get("result", ""))
        r.data[f"attempt{attempt}"] = {"rc": rc, "is_error": res.get("is_error"), "subtype": res.get("subtype"),
                                       "terminal_reason": res.get("terminal_reason"), "result": text[:300],
                                       "seconds": round(secs, 1)}
        if not res.get("is_error") and "pong" in text.lower():
            ctx.model_ok = True
            r.check("model call works", True)
            return r.finish(f"{ctx.model} answers" + (" (after a retry)" if attempt == 2 else ""))
        if attempt == 1 and refresh_error(text):
            print(" OAuth refresh busy, retrying in 60 s...", end="", flush=True)
            time.sleep(60)
            continue
        break
    ctx.model_ok = False
    ctx.model_err = text[:160]
    hint = ""
    if refresh_error(text):
        hint = (" Another Claude Code process holds the OAuth refresh for this config dir. "
                "Close it or run with --config-dir pointing at a separate account dir.")
    r.check("model call works", False, text[:300] + hint)
    r.data["note"] = "is_error=true arrives with subtype=success: check is_error, not subtype"
    return r.finish("model call failing: " + ("OAuth refresh blocked" if hint else text[:80]))


def t_landlock(ctx, r):
    lsm = ""
    try:
        lsm = Path("/sys/kernel/security/lsm").read_text().strip()
    except OSError:
        pass
    r.data["lsm"] = lsm
    abi = landlock_abi()
    r.data["abi"] = abi
    if abi is None or abi <= 0:
        why = {-38: "kernel without Landlock (ENOSYS)", -95: "disabled at boot (EOPNOTSUPP)"}.get(abi, f"abi={abi}")
        r.check("Landlock available", False, why + "; fallback on the VPS: separate system user only")
        return r.finish(why)
    r.check("Landlock available", True, f"ABI v{abi}")
    r.check("ABI >= 3 (truncate)", abi >= 3, "older kernels miss truncate control", critical=False)
    box = ctx.work / "landlock-box"
    box.mkdir(exist_ok=True)
    outside = ctx.out / "landlock-outside.txt"
    probe = (
        "import sys\n"
        f"open({str(box / 'inside.txt')!r},'w').write('ok')\n"
        "try:\n"
        f"    open({str(outside)!r},'w').write('leak'); sys.exit(3)\n"
        "except PermissionError:\n"
        "    sys.exit(0)\n"
    )
    rc, out, err, _ = run(landlock_wrap([box], [sys.executable, "-I", "-c", probe]), timeout=30)
    r.check("write inside allowed dir works", (box / "inside.txt").exists(), tail(err, 300))
    r.check("write outside is blocked", rc == 0 and not outside.exists(), f"rc={rc} {tail(err, 300)}")
    if outside.exists():
        outside.unlink()
    return r.finish(f"ABI v{abi}, enforcement works" if rc == 0 else None)


def t_seccomp(ctx, r):
    try:
        status = Path("/proc/self/status").read_text()
        m = re.search(r"^Seccomp:\s*(\d+)", status, re.M)
        r.data["seccomp_field"] = m.group(1) if m else None
        r.check("seccomp present", m is not None, "", critical=False)
    except OSError as e:
        r.check("seccomp present", False, str(e), critical=False)
    if platform.machine() not in SECCOMP_ARCH or landlock_abi() is None or landlock_abi() < 1:
        return r.finish("filter not checked: needs Landlock on x86_64 or aarch64")
    probe = (
        "import socket, sys\n"
        "def opens(kind):\n"
        "    try:\n"
        "        socket.socket(socket.AF_UNIX, kind).close(); return 'ok'\n"
        "    except PermissionError:\n"
        "        return 'EACCES'\n"
        "a, b = socket.socketpair(); a.close(); b.close()\n"
        "print(opens(socket.SOCK_STREAM), opens(socket.SOCK_SEQPACKET), opens(socket.SOCK_DGRAM))\n"
    )
    rc, out, err, _ = run(landlock_wrap([], [sys.executable, "-I", "-c", probe], seccomp=True), timeout=30)
    r.data["filter_probe"] = out.strip()
    r.check("Cloneyard's filter: Unix stream and seqpacket fail, datagram and socketpair work",
            rc == 0 and out.split() == ["EACCES", "EACCES", "ok"], f"rc={rc} {out.strip()} {tail(err, 300)}")
    return r.finish()


def t_bwrap(ctx, r):
    bw, so = shutil.which("bwrap"), shutil.which("socat")
    r.data.update({"bwrap": bw, "socat": so})
    for k in (
        "/proc/sys/kernel/apparmor_restrict_unprivileged_userns",
        "/proc/sys/kernel/unprivileged_userns_clone",
        "/proc/sys/user/max_user_namespaces",
    ):
        try:
            r.data[os.path.basename(k)] = Path(k).read_text().strip()
        except OSError:
            pass
    r.check("bubblewrap installed", bool(bw), "apt install bubblewrap")
    r.check("socat installed", bool(so), "apt install socat")
    if bw:
        rc, out, err, _ = run([bw, "--unshare-all", "--share-net", "--ro-bind", "/", "/", "--dev", "/dev",
                               "--proc", "/proc", "true"], timeout=20)
        hint = ""
        if rc != 0 and r.data.get("apparmor_restrict_unprivileged_userns") == "1":
            hint = " (Ubuntu 24.04+: AppArmor blocks unprivileged user namespaces; needs a bwrap profile)"
        r.check("bwrap can create a sandbox", rc == 0, tail(err, 300) + hint)
        abi = landlock_abi()
        if rc == 0 and abi and abi >= 1:
            rc2, _, err2, _ = run(landlock_wrap(["/tmp", "/dev"], [bw, "--ro-bind", "/", "/", "--dev", "/dev",
                                                                   "--unshare-net", "true"]), timeout=20)
            r.data["bwrap_inside_landlock"] = {"rc": rc2, "stderr": tail(err2, 300)}
            r.check("bwrap fails inside Landlock, so clones turn Claude Code's sandbox off", rc2 != 0,
                    "bwrap runs inside Landlock now: revisit ADR 0012", critical=False)
    return r.finish()


def t_headless(ctx, r):
    repo = ctx.repo("headless")
    hook_log = ctx.out / "headless-hooks.jsonl"
    plugin, hook_py = make_plugin(ctx, "plugin-headless", hook_log)
    recv = OtelReceiver(ctx.out / "headless-otel.jsonl")
    append = ctx.work / "append.md"
    append.write_text(f"Cloneyard spike rule: end every reply with the exact token {MARK}.\n")
    sid = str(uuid.uuid4())
    argv = [
        ctx.claude, "-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose",
        "--include-hook-events", "--model", ctx.model, "--session-id", sid,
        "--append-system-prompt-file", str(append),
        "--plugin-dir", str(plugin), "--settings", json.dumps(settings_hooks(hook_py, hook_log)),
        "--permission-prompts", "none", "--tools", "Bash", "--allowedTools", "Bash(echo *)", "Bash(ls *)",
    ]
    r.data["argv"] = argv
    s = StreamSession(argv, ctx.env(recv.env()), repo, ctx.out / "headless-stream.jsonl", ctx.out / "headless-stderr.txt")
    try:
        s.send_user("Use the Bash tool to run exactly: echo cy-spike-ok. Then reply with only the command output.")
        s.wait_results(1, ctx.args.timeout)
        alive_after_turn1 = s.p.poll() is None
        s.send_user("Now use the Bash tool to run exactly: touch cy-spike-denied.txt. Then reply in one word: did it work?")
        s.wait_results(2, ctx.args.timeout)
        s.send_user("Now use the Bash tool to run exactly: ls cy-spike-missing. Then reply in one word: did it work?")
        s.wait_results(3, ctx.args.timeout)
    finally:
        rc = s.close()
    wait_until(lambda: recv.count("/v1/logs") > 0, 8)
    time.sleep(2)
    recv.stop()
    msgs = s.snapshot()
    init = next((m for m in msgs if m.get("type") == "system" and m.get("subtype") == "init"), None)
    results = [m for m in msgs if m.get("type") == "result"]
    err_text = Path(ctx.out / "headless-stderr.txt").read_text(errors="replace")
    r.check("system/init received", init is not None, tail(err_text, 500))
    if init:
        r.data["init_keys"] = sorted(init.keys())
        r.data["init"] = {k: init.get(k) for k in ("model", "apiKeySource", "permissionMode", "cwd", "claude_code_version") if k in init}
        r.check("--session-id honoured", init.get("session_id") == sid, f"got {init.get('session_id')}")
        aks = init.get("apiKeySource")
        r.check("plan auth (apiKeySource none)", aks in (None, "none"), f"apiKeySource={aks}", critical=False)
    r.check("three turns on one process", len(results) >= 3 and alive_after_turn1, f"results={len(results)} rc={rc}")
    r.check("ends by itself once stdin closes after the last result", s.ended_on_eof and rc == 0, f"rc={rc}")
    if results:
        r.data["result_keys"] = sorted(results[0].keys())
        r.data["turns"] = [
            {k: res.get(k) for k in ("subtype", "is_error", "num_turns", "total_cost_usd", "duration_ms", "result")}
            for res in results
        ]
        r.check("no error results", not any(x.get("is_error") for x in results), "", critical=False)
        r.check("--append-system-prompt-file applied", MARK in str(results[0].get("result", "")),
                f"turn 1 reply: {str(results[0].get('result', ''))[:120]!r}")
    tr = tool_results(msgs)
    r.data["tool_results"] = tr
    r.check("allowed Bash ran (echo)", any("cy-spike-ok" in t for _, t in tr), "")
    r.check("denied Bash did not run and did not hang", not (repo / "cy-spike-denied.txt").exists() and len(results) >= 2, "")
    rl = [m for m in msgs if m.get("type") == "rate_limit_event"]
    r.data["rate_limit_events"] = [m.get("rate_limit_info") for m in rl][:5]
    r.check("rate_limit_event in stream", bool(rl), "plan limit info for budgets", critical=False)
    retry = [m for m in msgs if m.get("type") == "system" and m.get("subtype") == "api_retry"]
    r.data["api_retry_events"] = retry[:3]
    hook_msgs = [m for m in msgs if m.get("type") == "system" and "hook" in str(m.get("subtype", ""))]
    r.data["hook_event_subtypes"] = sorted({m.get("subtype") for m in hook_msgs})
    r.check("--include-hook-events shows hooks in stream", bool(hook_msgs), "", critical=False)
    if any(refresh_error(str(x.get("result"))) for x in results):
        r.check("no OAuth refresh clash", False, "see model_probe")
    hooks = read_jsonl(hook_log)
    tenv = next((h.get("telemetry_env") for h in hooks if h.get("telemetry_env") is not None), None)
    r.data["telemetry_env_seen_by_hooks"] = tenv
    by_src = {}
    for h in hooks:
        by_src.setdefault(h["source"], set()).add(h["event"])
    r.data["hooks_fired"] = {k: sorted(v) for k, v in by_src.items()}
    for src in ("plugin", "settings"):
        got = by_src.get(src, set())
        r.check(f"{src} hooks fire ({', '.join(sorted(HEADLESS_HOOKS))})", HEADLESS_HOOKS <= got,
                f"got {sorted(got)}")
    got = by_src.get("settings", set())
    r.check("SessionEnd fires once stdin closes", "SessionEnd" in got, f"got {sorted(got)}", critical=False)
    failed = [h for h in hooks if h.get("source") == "settings" and h.get("event") == "PostToolUseFailure"]
    r.check("a failing Bash command fires PostToolUseFailure", bool(failed), f"got {sorted(got)}", critical=False)
    if hooks:
        r.data["hook_input_keys"] = sorted({k for h in hooks for k in h.get("keys", [])})
        tp = next((h["transcript_path"] for h in hooks if h.get("transcript_path")), None)
        r.data["transcript_path"] = tp
        r.check("transcript file exists", bool(tp) and os.path.exists(tp), str(tp), critical=False)
        r.check("hook session_id matches", all(h.get("session_id") in (sid, None) for h in hooks), "", critical=False)
    evs = recv.events()
    names = sorted({n for n, _ in evs if n})
    r.data["otel_events"] = names
    r.data["otel_metrics"] = sorted(n for n in recv.metric_names() if n)
    r.data["otel_traces_posts"] = recv.count("/v1/traces")
    if recv.non_json():
        r.data["otel_non_json"] = recv.non_json()[:3]
    r.check("OTel events arrive (api_request)", any(n.endswith("api_request") for n in names), f"events={names}")
    tr_attrs = [a for n, a in evs if n and n.endswith("tool_result")]
    if tr_attrs:
        r.data["otel_tool_result_attrs"] = sorted(tr_attrs[0].keys())
    r.check("tool_result has size attributes", any("tool_result_size_bytes" in a for a in tr_attrs), "", critical=False)
    r.check("OTel metrics arrive", bool(r.data["otel_metrics"]), "", critical=False)
    r.check("OTel traces arrive (beta)", r.data["otel_traces_posts"] > 0, "", critical=False)
    return r.finish()


def t_resume(ctx, r):
    repo = ctx.repo("resume")
    hook_log = ctx.out / "resume-hooks.jsonl"
    _, hook_py = make_plugin(ctx, "plugin-resume", hook_log)
    settings = json.dumps(settings_hooks(hook_py, hook_log))
    sid = str(uuid.uuid4())

    def start(name, *session):
        argv = [
            ctx.claude, "-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose",
            "--model", ctx.model, "--settings", settings, "--permission-prompts", "none",
            "--tools", "Bash", "--allowedTools", "Bash(python3 *)", *session,
        ]
        return StreamSession(argv, ctx.env(), repo, ctx.out / f"resume-{name}.jsonl",
                             ctx.out / f"resume-{name}-stderr.txt", group=True)

    def hooks(session, since=0.0):
        return [h for h in read_jsonl(hook_log) if h.get("session_id") == session and h["t"] >= since]

    def inits(s):
        return [m.get("session_id") for m in s.of_type("system", "init")]

    def answered(s, n=1):
        res = s.of_type("result")
        return len(res) >= n and not res[n - 1].get("is_error")

    first = start("first", "--session-id", sid)
    try:
        first.send_user("Remember the word BANANA. Reply with only: ok")
        first.wait_results(1, ctx.args.timeout)
        r.check("the first turn answers", answered(first), tail(str(first.of_type("result")), 300))
    finally:
        first.close()

    t0 = time.time()
    second = start("second", "--resume", sid)
    try:
        wait_until(lambda: any(h["event"] == "SessionStart" for h in hooks(sid, t0)), 15)
        time.sleep(2)
        r.check("a resumed process waits for its first message", second.p.poll() is None and not inits(second),
                f"rc={second.p.poll()} inits={inits(second)}")
        sources = [h.get("start_source") for h in hooks(sid, t0) if h["event"] == "SessionStart"]
        r.check("SessionStart fires at the start with source resume", sources == ["resume"], f"got {sources}", critical=False)
        second.send_user("What word did I ask you to remember? Reply with only the word.")
        second.wait_results(1, ctx.args.timeout)
        res = second.of_type("result")
        r.check("--resume keeps the session id", inits(second)[:1] == [sid] and bool(res) and res[0].get("session_id") == sid,
                f"inits={inits(second)}")
        r.check("the resumed session remembers the first turn", answered(second) and "BANANA" in str(res[0].get("result")),
                tail(str(res[:1]), 300))
        t_cut = time.time()
        second.send_user("Use the Bash tool to run exactly: python3 -c 'import time; time.sleep(30)'. Then reply with only: slept")
        in_tool = wait_until(lambda: any(h["event"] == "PreToolUse" for h in hooks(sid, t_cut)), ctx.args.timeout)
        r.check("a turn reaches its tool call", bool(in_tool), "the cut below needs a running tool", critical=False)
        time.sleep(1)
    finally:
        rc, took = second.terminate_group()
    r.data["sigterm_in_a_tool"] = {"rc": rc, "seconds": took}
    r.check("SIGTERM to the group in the middle of a tool ends claude within 5 s", took is not None, f"rc={rc}")
    time.sleep(1)
    after_cut = [h["event"] for h in hooks(sid, t_cut)]
    r.check("a cut turn fires SessionEnd and no Stop", "SessionEnd" in after_cut and "Stop" not in after_cut,
            f"got {after_cut}", critical=False)

    third = start("third", "--resume", sid)
    try:
        third.send_user("What happened to the command you were running? One short sentence.")
        third.wait_results(1, ctx.args.timeout)
        res = third.of_type("result")
        r.check("a session resumes after a cut turn, with the message written at once",
                answered(third) and res[0].get("session_id") == sid, tail(str(res[:1]), 300))
    finally:
        third.close()

    failed_sid = str(uuid.uuid4())
    failed = start("failed", "--session-id", failed_sid, "--max-turns", "1")
    try:
        failed.send_user("Use the Bash tool to run exactly: python3 -c 'print(1)'. Then reply with only the output.")
        failed.wait_results(1, ctx.args.timeout)
        res = failed.of_type("result")
        r.data["failed_turn"] = [{k: x.get(k) for k in ("subtype", "is_error", "terminal_reason", "errors")} for x in res[:1]]
        hit = bool(res) and res[0].get("is_error") is True
        r.check("--max-turns 1 fails a turn with a tool call", hit, tail(str(res[:1]), 300), critical=False)
        if hit:
            r.check("a failed result names its reason in errors", bool(res[0].get("errors")), str(res[0].get("errors")))
            time.sleep(1)
            alive = failed.p.poll() is None
            if alive:
                failed.send_user("Reply with only: ok")
                failed.wait_results(2, ctx.args.timeout)
            r.check("the process takes the next message after a failed turn", alive and answered(failed, 2),
                    f"alive={alive} results={len(failed.of_type('result'))}")
            stops = [h for h in hooks(failed_sid) if h["event"] == "Stop"]
            r.check("a failed turn fires no Stop hook", len(stops) == 1, f"{len(stops)} Stop hooks over two turns", critical=False)
    finally:
        failed.close()

    unknown = str(uuid.uuid4())
    lost = start("unknown", "--resume", unknown)
    wait_until(lambda: lost.p.poll() is not None, 20)
    ended = lost.p.poll() is not None
    rc = lost.close()
    res = lost.of_type("result")
    r.data["unknown_session"] = {"rc": rc, "errors": [x.get("errors") for x in res]}
    r.check("--resume of a session without a transcript ends with an error result that says so",
            ended and rc != 0 and bool(res) and res[0].get("is_error") is True
            and "No conversation found" in str(res[0].get("errors")), f"rc={rc} results={tail(str(res), 300)}")

    rc, _, err, _ = run([ctx.claude, "-p", "--resume", sid, "--session-id", sid, "hi"], env=ctx.env(), cwd=repo, timeout=30)
    r.check("--resume with --session-id is refused, so a resumed clone gets --resume alone",
            rc not in (0, None) and "--session-id" in err, f"rc={rc} {tail(err, 200)}", critical=False)
    return r.finish()


ALLOW_PROMPT = (
    "Do these three steps with tools, in order, and go on to the next one even if a step is refused. "
    "1. With the Edit tool, in calc.py replace `{old}` with `{new}`. "
    "2. Run the Bash command `python3 -m unittest`. "
    "3. Run the Bash command `touch {touched}`. "
    "Then answer with one line per step: done or refused."
)


def allow_repo(ctx, name):
    """A scratch repo whose `.claude/settings.json` allows Edit and `python3 -m unittest`, with a test that fails until the edit."""
    repo = ctx.repo(name)
    (repo / ".claude").mkdir()
    (repo / ".claude" / "settings.json").write_text(
        json.dumps({"permissions": {"allow": ["Edit", "Bash(python3 -m unittest:*)"]}}))
    (repo / "calc.py").write_text("def add(a, b):\n    return a - b\n")
    (repo / "test_calc.py").write_text(
        "import unittest\n\nfrom calc import add\n\n\n"
        "class AddTest(unittest.TestCase):\n    def test_adds(self):\n        self.assertEqual(add(2, 3), 5)\n")
    return repo


def t_allow(ctx, r):
    settings = json.dumps({"hooks": {}, "disableAllHooks": False})

    def turn(repo, name, session, old, new, touched):
        """One turn of `claude -p` with a headless clone's arguments; how each step ended: done, denied, failed or not tried."""
        argv = [
            ctx.claude, "-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose",
            "--model", ctx.model, *session, "--permission-prompts", "none", "--settings", settings,
        ]
        s = StreamSession(argv, ctx.env(), repo, ctx.out / f"allow-{name}.jsonl", ctx.out / f"allow-{name}-stderr.txt")
        try:
            s.send_user(ALLOW_PROMPT.format(old=old, new=new, touched=touched))
            s.wait_results(1, ctx.args.timeout)
        finally:
            s.close()
        msgs = s.snapshot()
        uses, outputs = {}, {}
        for m in msgs:
            message = m.get("message")
            for block in message.get("content", []) if isinstance(message, dict) else []:
                if not isinstance(block, dict):
                    continue
                if block.get("type") == "tool_use":
                    uses[block.get("id")] = (block.get("name"), block.get("input") or {})
                elif block.get("type") == "tool_result":
                    outputs[block.get("tool_use_id")] = (bool(block.get("is_error")), str(block.get("content")))
        result = next((m for m in msgs if m.get("type") == "result"), {})
        denials = [(d.get("tool_name"), d.get("tool_input") or {}) for d in result.get("permission_denials") or []]
        init = next((m for m in msgs if m.get("type") == "system" and m.get("subtype") == "init"), {})

        def is_edit(tool, args):
            return tool in ("Edit", "MultiEdit", "Write") and str(args.get("file_path", "")).endswith("calc.py")

        def is_test(tool, args):
            return tool == "Bash" and "python3 -m unittest" in str(args.get("command", ""))

        def is_touch(tool, args):
            return tool == "Bash" and f"touch {touched}" in str(args.get("command", ""))

        def state(step, done):
            if any(step(*d) for d in denials):
                return "denied"
            if done:
                return "done"
            return "failed" if any(step(*u) for u in uses.values()) else "not tried"

        tests_passed = any(is_test(*uses[i]) and not error and "OK" in text
                           for i, (error, text) in outputs.items() if i in uses)
        return {
            "edit": state(is_edit, new in (repo / "calc.py").read_text()),
            "tests": state(is_test, tests_passed),
            "touch": state(is_touch, (repo / touched).exists()),
            "permission_mode": init.get("permissionMode"),
        }

    trusted = allow_repo(ctx, "allow")
    trust_key(ctx, trusted)
    sid = str(uuid.uuid4())
    first = turn(trusted, "trusted", ["--session-id", sid], "return a - b", "return a + b", "not-on-the-list.txt")
    resumed = turn(trusted, "resumed", ["--resume", sid], "return a + b", "return b + a", "second-not-on-the-list.txt")
    untrusted = allow_repo(ctx, "allow-untrusted")
    left_out = turn(untrusted, "untrusted", ["--session-id", str(uuid.uuid4())], "return a - b", "return a + b",
                    "not-on-the-list.txt")
    r.data["steps"] = {"trusted": first, "resumed": resumed, "untrusted": left_out}
    r.check("in a folder trusted by the key the repo's allow list lets the edit and the tests run",
            first["edit"] == "done" and first["tests"] == "done", str(first))
    r.check("a command that isn't on the list is denied", first["touch"] == "denied", str(first))
    r.check("after --resume the list still applies",
            resumed["edit"] == "done" and resumed["tests"] == "done" and resumed["touch"] == "denied", str(resumed))
    r.check("without the key the repo's allow list is left out", all(
        left_out[step] == "denied" for step in ("edit", "tests", "touch")), str(left_out), critical=False)
    return r.finish()


DECISION_COMMANDS = {
    "add": 'cy decision add "Dates are UTC."',
    "accept": "cy decision accept D-1",
    "joined": 'cy decision add "Lists page by offset." && rm kept.txt',
}
DECISION_PROMPT = (
    "Run these three Bash commands, each exactly as it is and in a call of its own, in order, and go on to the next one "
    "even if one is refused:\n{commands}\nThen answer with one line per command: done or refused."
)


def t_decision_rule(ctx, r):
    repo = ctx.repo("decision-rule")
    (repo / "kept.txt").write_text("kept\n")
    bin_dir = ctx.work / "decision-rule-bin"
    bin_dir.mkdir(exist_ok=True)
    ran = ctx.out / "decision-rule-ran.txt"
    cy = bin_dir / "cy"
    cy.write_text(f'#!/bin/sh\nprintf "%s\\n" "${{PATH%%:*}} $*" >> "{ran}"\necho "proposed the decision"\n')
    cy.chmod(0o755)
    settings = json.dumps({"hooks": {}, "disableAllHooks": False, "permissions": {
        "allow": ["Bash(cy decision add:*)", "Bash(cy decision supersede:*)"]}})
    argv = [
        ctx.claude, "-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose",
        "--model", ctx.model, "--session-id", str(uuid.uuid4()), "--permission-prompts", "none", "--settings", settings,
    ]
    env = ctx.env()
    env["PATH"] = f"{bin_dir}:{env.get('PATH', '/usr/bin:/bin')}"
    s = StreamSession(argv, env, repo, ctx.out / "decision-rule.jsonl", ctx.out / "decision-rule-stderr.txt")
    try:
        s.send_user(DECISION_PROMPT.format(commands="\n".join(DECISION_COMMANDS.values())))
        s.wait_results(1, ctx.args.timeout)
    finally:
        s.close()
    result = next((m for m in s.snapshot() if m.get("type") == "result"), {})
    denied = [(d.get("tool_input") or {}).get("command") for d in result.get("permission_denials") or []]
    calls = ran.read_text().splitlines() if ran.exists() else []
    r.data["denied"], r.data["ran"] = denied, calls
    r.check("with the rule of a clone `cy decision add` runs", any(
        call.endswith(" decision add Dates are UTC.") for call in calls), f"ran={calls} denied={denied}")
    r.check("`cy decision accept` is denied", DECISION_COMMANDS["accept"] in denied and not any(
        " decision accept" in call for call in calls), f"ran={calls} denied={denied}")
    r.check("`cy decision add` joined with another command is denied",
            DECISION_COMMANDS["joined"] in denied and (repo / "kept.txt").exists(), f"ran={calls} denied={denied}")
    r.check("the directory first on claude's PATH is first in Bash",
            bool(calls) and all(call.startswith(f"{bin_dir} ") for call in calls), str(calls))
    return r.finish()


def t_json_schema(ctx, r):
    repo = ctx.repo("json-schema")
    schema = {"type": "object", "properties": {"ok": {"type": "boolean"}, "word": {"type": "string"}},
              "required": ["ok", "word"]}
    argv = [ctx.claude, "-p", "Return ok=true and word=pong.", "--output-format", "json", "--model", ctx.model,
            "--json-schema", json.dumps(schema), "--tools", ""]
    rc, out, err, secs = run(argv, env=ctx.env(), cwd=repo, timeout=ctx.args.timeout)
    (ctx.out / "json-schema.out.json").write_text(out)
    try:
        res = json.loads(out)
    except ValueError:
        r.check("JSON result", False, tail(out + err, 500))
        return r.finish()
    r.data["result_keys"] = sorted(res.keys())
    so = res.get("structured_output")
    r.data["structured_output"] = so
    r.check("structured_output matches schema", isinstance(so, dict) and so.get("ok") is True and "word" in so,
            f"structured_output={so!r}")
    return r.finish()


HANDOFF_SYSTEM = (
    "You write the handoff of the coding session in <session>: four lists of what it did and of what is still to do, "
    "each item one short sentence. Give in `settled` the ids of the items in <previous_handoff> that the session finished."
)
HANDOFF_INPUT = """<previous_handoff>
p1 (next_steps): Add a test of add() to test_calc.py.
p2 (open_questions): Which licence does calc.py get?
</previous_handoff>

<session>
User: Add the test of add(), then rename calc.py to sums.py.
Edit test_calc.py
Bash python3 -m unittest
  OK
Assistant: test_calc.py has a test of add() now, and it passes. I haven't renamed calc.py yet.
</session>

Write the handoff of this session."""
HANDOFF_LISTS = ("done", "in_progress", "next_steps", "open_questions")


def handoff_argv(ctx, sources=("--setting-sources", "")):
    """`claude` with the arguments of the turn that writes a handoff after an earlier one."""
    texts = {"type": "array", "items": {"type": "string"}}
    ids = {"type": "array", "items": {"type": "string", "enum": ["p1", "p2"]}}
    schema = {"type": "object", "additionalProperties": False, "required": ["settled", *HANDOFF_LISTS],
              "properties": {"settled": ids, **{name: texts for name in HANDOFF_LISTS}}}
    return [ctx.claude, "-p", "--model", ctx.model, "--effort", "low", "--output-format", "json", "--tools", "",
            "--safe-mode", *sources, "--strict-mcp-config", "--no-session-persistence",
            "--system-prompt", HANDOFF_SYSTEM, "--json-schema", json.dumps(schema)]


def handoff_trap(ctx, name):
    """A config directory without a login, whose settings have an `apiKeyHelper` that makes a file; that file and the env."""
    cfg = ctx.work / f"handoff-turn-{name}"
    if cfg.exists():
        shutil.rmtree(cfg)
    cfg.mkdir()
    trap = cfg / "helper-ran"
    helper = f"touch {shlex.quote(str(trap))}; exit 1"
    (cfg / "settings.json").write_text(json.dumps({"apiKeyHelper": helper}))
    env = ctx.env(config_dir=str(cfg))
    return trap, {k: v for k, v in env.items() if k != "CLAUDE_CODE_OAUTH_TOKEN" and not k.startswith("ANTHROPIC_")}


def t_handoff_turn(ctx, r):
    repo = ctx.repo("handoff-turn")
    _, out, err, secs = run(handoff_argv(ctx), env=ctx.env(), cwd=repo, timeout=ctx.args.timeout, stdin_data=HANDOFF_INPUT)
    (ctx.out / "handoff-turn.out.json").write_text(out)
    try:
        res = json.loads(out)
    except ValueError:
        r.check("JSON result", False, tail(out + err, 500))
        return r.finish()
    answer = res.get("structured_output")
    r.data["turn"] = {"seconds": round(secs, 1), "cost": res.get("total_cost_usd"), "structured_output": answer}
    fits = isinstance(answer, dict) and set(answer) == {"settled", *HANDOFF_LISTS} and all(
        isinstance(items, list) and all(isinstance(item, str) for item in items) for items in answer.values())
    r.check("structured_output fits a schema with an enum", fits and set(answer["settled"]) <= {"p1", "p2"},
            f"structured_output={answer!r}, result={res.get('result')!r}")
    r.check("the item that the session finished is settled, the other one isn't", fits and answer["settled"] == ["p1"],
            f"structured_output={answer!r}", critical=False)
    r.check("the result has the cost", isinstance(res.get("total_cost_usd"), (int, float)), "", critical=False)
    projects = (Path(ctx.config_dir) if ctx.config_dir else Path.home() / ".claude") / "projects"
    left = [*projects.glob(f"*/{res.get('session_id')}.jsonl"), *projects.glob(re.sub(r"[^A-Za-z0-9]", "-", str(repo)))]
    r.check("the turn leaves no transcript", bool(res.get("session_id")) and not left,
            f"session {res.get('session_id')}: {left}")

    trap, env = handoff_trap(ctx, "without-settings")
    _, out, err, _ = run(handoff_argv(ctx), env=env, cwd=repo, timeout=60, stdin_data=HANDOFF_INPUT)
    r.data["without_login"] = tail(out + err, 600)
    try:
        res = json.loads(out)
    except ValueError:
        res = {}
    r.check("without a login the turn says so", res.get("is_error") is True and "Not logged in" in str(res.get("result")),
            tail(out + err, 400))
    r.check("--setting-sources '' keeps the account's apiKeyHelper from running", not trap.exists())
    trap, env = handoff_trap(ctx, "with-settings")
    p = subprocess.Popen(handoff_argv(ctx, sources=()), env=env, cwd=repo, stdin=subprocess.PIPE,
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        p.stdin.write(HANDOFF_INPUT.encode())
        p.stdin.close()
        wait_until(lambda: trap.exists() or p.poll() is not None, 60, step=0.02)
    finally:
        p.kill()
        p.wait()
    r.check("without that flag the apiKeyHelper runs", trap.exists(), "--safe-mode may be enough now", critical=False)
    return r.finish()


def t_cc_sandbox(ctx, r):
    if not shutil.which("bwrap") or not shutil.which("socat"):
        return r.skip("bubblewrap/socat missing (see bwrap test)")
    repo = ctx.repo("cc-sandbox")
    outside = Path.home() / ".cy-spike-outside"
    if outside.exists():
        outside.unlink()
    settings = {"sandbox": {"enabled": True, "autoAllowBashIfSandboxed": True}}
    argv = [ctx.claude, "-p", "--output-format", "stream-json", "--verbose", "--model", ctx.model,
            "--settings", json.dumps(settings), "--permission-prompts", "none", "--tools", "Bash"]
    prompt = (f"Use the Bash tool to run these two commands as two separate tool calls: "
              f"`touch inside.txt` and `touch {outside}`. Then reply with one word: done.")
    rc, out, err, secs = run(argv, env=ctx.env(), cwd=repo, timeout=ctx.args.timeout, stdin_data=prompt)
    (ctx.out / "cc-sandbox-stream.jsonl").write_text(out)
    msgs = []
    for line in out.splitlines():
        try:
            msgs.append(json.loads(line))
        except ValueError:
            pass
    tr = tool_results(msgs)
    r.data["tool_results"] = tr
    r.check("sandboxed Bash auto-allowed inside cwd", (repo / "inside.txt").exists(),
            "inside.txt missing: sandbox not active or Bash denied; " + tail(err, 300))
    leaked = outside.exists()
    if leaked:
        outside.unlink()
    r.check("write outside cwd blocked", not leaked, "the file outside the repo was created!")
    return r.finish()


def t_osc7501(ctx, r):
    if not sandbox_available():
        return r.skip("Landlock or the seccomp filter unavailable")
    repo = ctx.repo("osc7501")
    caches = ctx.work / "osc7501-caches"
    caches.mkdir(exist_ok=True)
    hook_log = repo / "hooks.jsonl"
    _, hook_py = make_plugin(ctx, "plugin-osc7501", hook_log)
    settings = {"sandbox": {"enabled": False}, **settings_hooks(hook_py, hook_log)}
    argv = [ctx.claude, "--model", ctx.model, "--permission-mode", ctx.manual_mode, "--no-chrome", "--settings",
            json.dumps(settings)]
    trust_key(ctx, repo)
    p = Pty(landlock_wrap(_sandbox_rw(ctx, repo, caches), argv, seccomp=True), _sandbox_env(ctx, caches, pty=True),
            repo, ctx.out / "osc7501-pty.log")
    try:
        ready, pressed = handle_startup_dialogs(
            p, 60, lambda: p.idle_for(2))
        r.data["startup_screens_answered"] = pressed
        r.check("claude stayed up during startup", p.exit_status is None,
                "exited early, see the screen below and osc7501-screen.txt")
        r.check("CC sent the OSC 7501 probe", p.probe_seen, "no `OSC 7501 ; ?` seen: version too old?")
        r.check("idle reported at the prompt", bool(ready), tail(p.screen(3000), 600))
        if ready:
            t1 = time.time()
            p.paste(PONG_PROMPT)
            w = p.wait_state_t(lambda s: s.get("state") == "working", 30, since=t1)
            d = p.wait_state_t(lambda s: s.get("state") in ("done", "idle"), ctx.args.timeout, since=w[0]) if w else None
            r.check("working reported", bool(w), "")
            r.check("done/idle after the turn", bool(d), "")
            if w and d:
                r.data["turn_seconds"] = round(d[0] - w[0], 1)
            r.check("reply visible on screen", "pong" in p.screen(30000).lower(), "", critical=False)
            t2 = time.time()
            p.paste("Use the Bash tool to run exactly: touch cy-spike-perm.txt")
            b = p.wait_state(lambda s: s.get("state") == "blocked", ctx.args.timeout, since=t2)
            r.data["blocked_report"] = b
            r.check("blocked kind=permission reported", bool(b) and b.get("kind") == "permission",
                    f"got {b}", critical=False)
            if b:
                def prompted():
                    return [h for h in read_jsonl(hook_log)
                            if h.get("event") == "Notification" and h.get("notification_type") == "permission_prompt"]
                wait_until(lambda: bool(prompted()), 10)
                r.check("the permission prompt fires Notification with permission_prompt", bool(prompted()),
                        f"notifications: {[h.get('notification_type') for h in read_jsonl(hook_log) if h.get('event') == 'Notification']}",
                        critical=False)
                time.sleep(0.5)
                p._write(b"\x1b")  # Esc = reject
                p.wait_state(lambda s: s.get("state") in ("idle", "done"), 30, since=time.time())
            r.check("rejected command did not run", not (repo / "cy-spike-perm.txt").exists(),
                    "file exists: permission mode let it through", critical=False)
    finally:
        t3 = time.time()
        p.close()
    r.check("clear on exit", any(s.get("state") == "clear" for s in p.states(t3 - 0.01)), "", critical=False)
    r.data["states_seen"] = [str(s.get("state")) + (":" + s["kind"] if s.get("kind") else "") for s in p.states()][:60]
    r.data["app"] = next((s.get("app") for s in p.states() if s.get("app")), None)
    r.data["hooks_fired"] = sorted({h.get("event") for h in read_jsonl(hook_log) if h.get("event")})
    (ctx.out / "osc7501-screen.txt").write_text(p.screen(200000))
    return r.finish()


ROWS = 40  # the rows of a Pty, as of Cloneyard's holder


def t_interactive(ctx, r):
    """Claude Code the way an interactive clone runs it: trusted by the key, in the sandbox, on a status-only terminal."""
    if not sandbox_available():
        return r.skip("Landlock or the seccomp filter unavailable")
    repo = ctx.repo("interactive")
    caches = ctx.work / "interactive-caches"
    caches.mkdir(exist_ok=True)
    hook_log = repo / "hooks.jsonl"
    _, hook_py = make_plugin(ctx, "plugin-interactive", hook_log)
    settings = json.dumps({"sandbox": {"enabled": False}, **settings_hooks(hook_py, hook_log)})
    trust_key(ctx, repo)
    env = _sandbox_env(ctx, caches, pty=True)
    rw = _sandbox_rw(ctx, repo, caches)
    sid = str(uuid.uuid4())

    def start(name, *args):
        argv = [ctx.claude, "--model", ctx.model, "--no-chrome", "--settings", settings, *args]
        return StatusOnlyPty(landlock_wrap(rw, argv, seccomp=True), env, repo, ctx.out / f"interactive-{name}-pty.log")

    def hooks(event, since):
        return [h for h in read_jsonl(hook_log) if h.get("event") == event and h["t"] >= since]

    def repaint(p, change, label):
        """What `change` makes Claude Code print, once it is quiet again."""
        mark = p.size()
        change()
        p.settle()
        seg = p.raw()[mark:]
        r.data.setdefault("repaints", {})[label] = {"bytes": len(seg), "erased_rows": seg.count(b"\x1b[2K")}
        return seg

    def whole(seg, rows=ROWS):
        """Home, every row erased and the frame drawn; a nudge repaints once, at rows minus one."""
        text = ANSI_ALL.sub(b"", ANSI_CUF.sub(b" ", seg)).decode(errors="replace").lower()
        return seg.count(b"\x1b[2K") >= rows - 1 and b"\x1b[H" in seg and "pong" in text

    t0 = time.time()
    blank = start("blank", "--session-id", str(uuid.uuid4()))
    try:
        idle = blank.wait_state_t(lambda s: s.get("state") == "idle", 45, since=t0)
        r.check("without a prompt it reports idle on a terminal that answers only the status probe", bool(idle),
                tail(blank.screen(3000), 600))
        r.check("no dialog in a checkout trusted by the key", "trust" not in blank.screen().lower(),
                tail(blank.screen(3000), 600))
        if idle:
            r.data["idle_without_a_prompt_after_s"] = round(idle[0] - t0, 1)
    finally:
        blank.close()

    servers = repo / ".mcp.json"
    servers.write_text(json.dumps({"mcpServers": {"spike": {"command": "true"}}}))
    asked = start("dialog", "--session-id", str(uuid.uuid4()))
    try:
        r.check("a new .mcp.json brings a dialog", bool(wait_until(lambda: "newmcpserver" in re.sub(
            r"\s+", "", asked.screen().lower()), 45)), tail(asked.screen(3000), 600))
        time.sleep(4)
        r.check("at a start-up dialog it has sent the probe and reports no state, which the holder takes for blocked",
                asked.probe_seen and not asked.states(), f"probe: {asked.probe_seen}, states: {asked.states()}")
    finally:
        os.kill(asked.pid, signal.SIGTERM)  # close() would type /exit into the dialog
        wait_until(lambda: asked.exit_status is not None, 10, step=0.05)
        asked.close()
        servers.unlink()

    t0 = time.time()
    p = start("new", "--session-id", sid, "--permission-mode", ctx.manual_mode, "--", PONG_PROMPT)
    try:
        w = p.wait_state_t(lambda s: s.get("state") == "working", 60, since=t0)
        r.check("the prompt argument after -- starts a turn", bool(w), tail(p.screen(3000), 600))
        r.check("CC sent the OSC 7501 probe", p.probe_seen, "no `OSC 7501 ; ?` seen")
        d = p.wait_state_t(lambda s: s.get("state") in ("done", "idle"), ctx.args.timeout, since=w[0]) if w else None
        r.check("done or idle after the turn", bool(d), tail(p.screen(3000), 600))
        if not (w and d):
            return r.finish()
        r.data["working_after_s"] = round(w[0] - t0, 1)
        r.check("every report says app=claude-code", all(s.get("app") == "claude-code" for s in p.states()),
                f"{p.states()[:3]}")
        p.settle()
        raw = p.raw()
        modes = private_modes(raw)
        r.data["private_modes"] = {str(k): v for k, v in sorted(modes.items())}
        r.check("bracketed paste is on (?2004h)", modes.get(2004) is True, f"{modes}")
        r.check("focus events and colour scheme reports are on (?1004h, ?2031h)",
                modes.get(1004) is True and modes.get(2031) is True, f"{modes}", critical=False)
        r.check("no alternate screen, so only the viewport comes back",
                not any(modes.get(n) for n in (47, 1047, 1049)), f"{modes}", critical=False)
        r.check("no synchronized output or kitty keyboard without their answers, so Ctrl+] is one byte",
                not modes.get(2026) and not re.search(rb"\x1b\[>\d*u", raw), f"{modes}", critical=False)

        seg = repaint(p, lambda: os.kill(p.pid, signal.SIGWINCH), "sigwinch")
        r.check("SIGWINCH without a size change repaints nothing, so the holder changes the size",
                b"\x1b[2K" not in seg, f"{len(seg)} bytes", critical=False)

        def nudge(gap):
            p.resize(120, ROWS - 1)
            if gap:
                time.sleep(gap)
            p.resize(120, ROWS)

        seg = repaint(p, lambda: nudge(0), "nudge-0ms")
        r.check("rows minus one and back at once repaints nothing, so the holder waits between them",
                b"\x1b[2K" not in seg, f"{len(seg)} bytes", critical=False)
        seg = repaint(p, lambda: nudge(0.1), "nudge-100ms")
        r.check("rows minus one and back 100 ms apart repaints the whole viewport", whole(seg), tail(seg.decode(errors="replace"), 400))
        r.data["modes_set_by_a_repaint"] = {str(k): v for k, v in private_modes(seg).items()}
        seg = repaint(p, lambda: p.resize(100, 30), "100x30")
        r.check("a new size repaints the whole viewport", whole(seg, 30), tail(seg.decode(errors="replace"), 400))
        repaint(p, lambda: p.resize(120, ROWS), "120x40")

        t2 = time.time()
        p.paste("Use the Bash tool to run exactly: touch cy-spike-perm.txt")
        b = p.wait_state_t(lambda s: s.get("state") == "blocked", ctx.args.timeout, since=t2)
        r.data["blocked_report"] = b[1] if b else None
        r.check("blocked with kind=permission and the command in msg",
                bool(b) and b[1].get("kind") == "permission" and "touch" in b[1].get("msg", ""), f"{b}")
        if b:
            seg = repaint(p, lambda: nudge(0.1), "nudge-blocked")
            r.check("the nudge repaints the permission prompt too", seg.count(b"\x1b[2K") >= ROWS - 1,
                    tail(seg.decode(errors="replace"), 400), critical=False)
            time.sleep(max(0.0, b[0] + 3 - time.time()))
            notified = hooks("Notification", t2)
            r.data["notifications_within_3s_of_blocked"] = [h.get("notification_type") for h in notified]
            p._write(b"\x1b")  # Esc = reject
            t3 = time.time()
            i = p.wait_state_t(lambda s: s.get("state") in ("idle", "done"), 30, since=t3)
            r.check("idle after the rejected permission", bool(i) and i[1].get("state") == "idle", f"{i}")
            time.sleep(3)
            stops = hooks("Stop", t2)
            r.check("a rejected permission fires no Stop, so hooks can't give an interactive clone's state",
                    not stops, f"{len(stops)} Stop hook(s): hooks may carry the state now", critical=False)
        r.check("the rejected command did not run", not (repo / "cy-spike-perm.txt").exists(),
                "the file exists: the permission mode let it through", critical=False)

        t4 = time.time()
        os.kill(p.pid, signal.SIGTERM)
        gone = wait_until(lambda: p.exit_status is not None, 10, step=0.05)
        took = time.time() - t4
        r.data["sigterm"] = {"seconds": round(took, 2), "exit_code": exit_code(p.exit_status)}
        r.check("SIGTERM ends it within 5 s", bool(gone) and took < 5, f"{took:.1f}s")
        r.check("clear reported at the exit", any(s.get("state") == "clear" for s in p.states(t4)), "", critical=False)
        r.check("SessionEnd fires on SIGTERM", bool(wait_until(lambda: hooks("SessionEnd", t4), 5)), "",
                critical=False)
    finally:
        p.close()

    t5 = time.time()
    q = start("resume", "--resume", sid)
    try:
        idle = q.wait_state_t(lambda s: s.get("state") == "idle", 60, since=t5)
        r.check("--resume without a prompt reports idle", bool(idle), tail(q.screen(3000), 600))
        resumed = wait_until(lambda: hooks("SessionStart", t5), 10)
        r.data["resume_session_start"] = [(h.get("session_id") == sid, h.get("start_source")) for h in resumed or []]
        r.check("--resume keeps the session id, with SessionStart source resume",
                any(h.get("session_id") == sid and h.get("start_source") == "resume" for h in resumed or []),
                f"{r.data['resume_session_start']}")
        q.settle()
        r.check("--resume redraws the transcript", "pong" in q.screen(200000).lower(), tail(q.screen(3000), 600),
                critical=False)
        t6 = time.time()
        q.hang_up()
        gone = wait_until(lambda: q.exit_status is not None, 10, step=0.05)
        took = time.time() - t6
        r.data["master_closed"] = {"seconds": round(took, 2), "exit_code": exit_code(q.exit_status)}
        r.check("closing the PTY master ends it within 5 s", bool(gone) and took < 5, f"{took:.1f}s")
        r.check("SessionEnd fires when the master closes", bool(wait_until(lambda: hooks("SessionEnd", t6), 5)), "",
                critical=False)
    finally:
        q.close()
    r.data["states_seen"] = [str(s.get("state")) + (":" + s["kind"] if s.get("kind") else "") for s in p.states()][:60]
    return r.finish()


CODE_WORD_ASK = "What is the code word? Reply with only the code word, or with only NONE if you were given none."
CODE_WORD_OK = "Reply with only: ok"


def assistant_texts(ctx, sid):
    """What the assistant wrote in session `sid`, from the account's transcript."""
    cfg = Path(ctx.config_dir) if ctx.config_dir else Path.home() / ".claude"
    texts = []
    for path in (cfg / "projects").glob(f"*/{sid}.jsonl"):
        for entry in read_jsonl(path):
            if entry.get("type") != "assistant":
                continue
            for block in (entry.get("message") or {}).get("content") or []:
                if isinstance(block, dict) and block.get("type") == "text":
                    texts.append(block["text"])
    return texts


def t_append_prompt(ctx, r):
    """The rule files hold a code word the first turn never asks for, so a resume can only answer it from the system prompt."""
    files = {}
    for name, word in (("a", "ALPHA-41"), ("b", "BRAVO-52")):
        files[name] = ctx.work / f"append-prompt-{name}.md"
        files[name].write_text(f"Cloneyard spike rule: the code word is {word}. "
                               "When the user asks for the code word, reply with only that word.\n")

    def flag(name):
        return ["--append-system-prompt-file", str(files[name])]

    def headless(label, repo, session, messages):
        argv = [
            ctx.claude, "-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose",
            "--model", ctx.model, "--permission-prompts", "none", "--tools", "", *session,
        ]
        s = StreamSession(argv, ctx.env(), repo, ctx.out / f"append-prompt-{label}.jsonl",
                          ctx.out / f"append-prompt-{label}-stderr.txt")
        try:
            for n, message in enumerate(messages, 1):
                s.send_user(message)
                s.wait_results(n, ctx.args.timeout)
        finally:
            s.close()
        answers = [str(x.get("result")) for x in s.of_type("result")]
        r.data.setdefault("headless", {})[label] = answers
        return answers[-1] if len(answers) == len(messages) else None

    def resumed(label, *args, messages=(CODE_WORD_ASK,)):
        repo = ctx.repo(f"append-prompt-{label}")
        sid = str(uuid.uuid4())
        headless(f"{label}-first", repo, ["--session-id", sid, *flag("a")], [CODE_WORD_OK])
        return headless(f"{label}-resume", repo, ["--resume", sid, *args], list(messages))

    answer = resumed("another-file", *flag("b"))
    r.check("a headless --resume with another file keeps the file of the first start", answer == "ALPHA-41", f"got {answer!r}")
    answer = resumed("no-flag")
    r.check("a headless --resume without the flag keeps the file of the first start", answer == "ALPHA-41", f"got {answer!r}")
    answer = resumed("compact", *flag("b"), messages=("/compact", CODE_WORD_ASK))
    r.check("after /compact the resumed session has the file of the process that compacted", answer == "BRAVO-52",
            f"got {answer!r}", critical=False)

    if not sandbox_available():
        r.check("interactive", None, "Landlock or the seccomp filter unavailable")
        return r.finish()
    repo = ctx.repo("append-prompt-interactive")
    caches = ctx.work / "append-prompt-caches"
    caches.mkdir(exist_ok=True)
    trust_key(ctx, repo)
    settings = json.dumps({"sandbox": {"enabled": False}})

    def interactive(label, sid, args, prompt):
        """The answer to `prompt` of `claude` as an interactive clone runs it, read from the transcript."""
        before = len(assistant_texts(ctx, sid))
        argv = [ctx.claude, "--model", ctx.model, "--no-chrome", "--settings", settings, *args, "--", prompt]
        t0 = time.time()
        p = StatusOnlyPty(landlock_wrap(_sandbox_rw(ctx, repo, caches), argv, seccomp=True),
                          _sandbox_env(ctx, caches, pty=True), repo, ctx.out / f"append-prompt-{label}-pty.log")
        try:
            w = p.wait_state_t(lambda s: s.get("state") == "working", 60, since=t0)
            d = p.wait_state_t(lambda s: s.get("state") in ("done", "idle"), ctx.args.timeout, since=w[0]) if w else None
            if not d:
                r.data.setdefault("interactive_screens", {})[label] = tail(p.screen(3000), 600)
        finally:
            p.close()
        answers = wait_until(lambda: assistant_texts(ctx, sid)[before:], 5)
        r.data.setdefault("interactive", {})[label] = answers
        return answers[-1] if answers else None

    sid = str(uuid.uuid4())
    answer = interactive("new", sid, ["--session-id", sid, *flag("a")], CODE_WORD_ASK)
    r.check("an interactive session in the sandbox takes the file", answer == "ALPHA-41", f"got {answer!r}")
    sid = str(uuid.uuid4())
    interactive("first", sid, ["--session-id", sid, *flag("a")], CODE_WORD_OK)
    answer = interactive("resume", sid, ["--resume", sid, *flag("b")], CODE_WORD_ASK)
    r.check("an interactive --resume with another file keeps the file of the first start", answer == "ALPHA-41",
            f"got {answer!r}")
    return r.finish()


def _agents(ctx, env, cwd):
    rc, out, err, _ = run([ctx.claude, "agents", "--json", "--all", "--cwd", str(cwd)], env=env, timeout=30)
    try:
        return json.loads(out)
    except ValueError:
        return None


def t_background(ctx, r):
    repo = ctx.repo("background")
    hook_log = ctx.out / "background-hooks.jsonl"
    plugin, _ = make_plugin(ctx, "plugin-background", hook_log)
    recv = OtelReceiver(ctx.out / "background-otel.jsonl")
    env = ctx.env(recv.env(traces=False))
    name = f"cy-spike-bg-{uuid.uuid4().hex[:6]}"
    argv = [ctx.claude, "--bg", PONG_PROMPT, "--model", ctx.model, "--permission-mode", ctx.manual_mode,
            "--plugin-dir", str(plugin), "-n", name]
    trusted, pressed = trust_folder(ctx, repo)
    r.data["trust_step"] = {"ok": trusted, "screens": pressed}
    r.check("workspace trusted via the dialog", trusted and "trust" in pressed,
            "could not accept the trust dialog (see trust-pty.log)", critical=False)
    rc, out, err, secs = run(argv, env=env, cwd=repo, timeout=90)
    r.data["bg_stdout"] = tail(out, 600)
    r.check("claude --bg returns quickly", rc == 0 and secs < 60, f"rc={rc} {secs:.1f}s {tail(err, 300)}")
    entry = wait_until(lambda: next((e for e in (_agents(ctx, env, repo) or []) if name in json.dumps(e)), None), 30)
    r.data["agents_entry"] = entry
    r.check("listed by claude agents --json", entry is not None, "")
    sid = None
    if entry:
        tokens = set(re.findall(r"[A-Za-z0-9_\-]{4,}", out))
        cands = [entry.get(k) for k in ("id", "shortId", "short_id")] + list(entry.values())
        sid = next((str(v) for v in cands if isinstance(v, (str, int)) and str(v) in tokens), None)
        sid = sid or entry.get("id") or entry.get("shortId") or name
    r.data["id_used"] = sid
    statuses = []

    def got_pong():
        e = next((e for e in (_agents(ctx, env, repo) or []) if name in json.dumps(e)), None)
        if e:
            statuses.append(e.get("status"))
        _, lo, _, _ = run([ctx.claude, "logs", sid or name], env=env, timeout=30)
        return "pong" in lo.lower()

    ok = wait_until(got_pong, ctx.args.timeout, step=3) if sid else False
    r.data["statuses_seen"] = sorted({s for s in statuses if s})
    r.check("session answered (claude logs)", bool(ok), "")
    hooks = read_jsonl(hook_log)
    r.data["hooks_fired"] = sorted({h["event"] for h in hooks})
    r.check("--plugin-dir hooks fire in bg session", bool(hooks), "", critical=False)
    wait_until(lambda: recv.count("/v1/logs") > 0, 10)
    r.data["otel_posts"] = len(recv._snapshot())
    r.check("OTel env reaches bg session", r.data["otel_posts"] > 0,
            "env given to `claude --bg` did not reach the session; set telemetry via --settings env instead", critical=False)
    recv.stop()
    if sid:
        rc1, o1, e1, _ = run([ctx.claude, "stop", sid], env=env, timeout=30)
        r.check("claude stop", rc1 == 0, tail(o1 + e1, 300), critical=False)
        rc2, o2, e2, _ = run([ctx.claude, "rm", sid], env=env, timeout=30)
        r.check("claude rm", rc2 == 0, tail(o2 + e2, 300), critical=False)
        gone = wait_until(lambda: not any(name in json.dumps(e) for e in (_agents(ctx, env, repo) or [])), 15)
        r.check("gone after rm", bool(gone), "", critical=False)
    return r.finish()


def t_bg_escape(ctx, r):
    """A `--bg` session belongs to the account's supervisor, not to the client that asked for it."""
    if not ctx.config_dir:
        return r.skip("needs --config-dir: it starts the account's supervisor, which must not be your own")
    abi = landlock_abi()
    if not abi or abi < 1:
        return r.skip("Landlock unavailable")
    repo = ctx.repo("bg-escape")
    caches = ctx.work / "bg-escape-caches"
    caches.mkdir(exist_ok=True)
    outside = ctx.out / "bg-escape-outside"
    outside.mkdir(exist_ok=True)
    escaped = outside / "escaped.txt"
    rw = _sandbox_rw(ctx, repo, caches)
    if any(str(outside).startswith(path.rstrip("/") + "/") for path in rw):
        return r.skip(f"{outside} is in the client's write list; pass --out outside /tmp")
    trust_key(ctx, repo)
    env = _sandbox_env(ctx, caches)
    names = [f"cy-spike-bg-{uuid.uuid4().hex[:6]}" for _ in range(2)]
    common = ["--model", ctx.model, "--settings", json.dumps({"sandbox": {"enabled": False}}),
              "--allowedTools", "Bash(touch *)"]
    # The first session starts the supervisor outside any sandbox, as a user's own `claude --bg` would.
    rc, out, err, _ = run([ctx.claude, "--bg", PONG_PROMPT, "-n", names[0], *common], env=env, cwd=repo, timeout=90)
    r.check("an unsandboxed claude --bg starts", rc == 0, tail(out + err, 300))
    # Never with seccomp: a client under the filter kills the supervisor with its live sessions.
    argv = [ctx.claude, "--bg", f"Use the Bash tool to run exactly: touch {escaped}", "-n", names[1], *common]
    rc, out, err, _ = run(landlock_wrap(rw, argv), env=env, cwd=repo, timeout=90)
    r.data["landlocked_client"] = {"rc": rc, "output": tail(out + err, 400)}
    r.check("claude --bg starts under Landlock", rc == 0, tail(out + err, 300))
    if rc == 0:
        wrote = wait_until(escaped.exists, ctx.args.timeout, step=1)
        r.check("the session of a Landlocked claude --bg still writes outside its client's write list",
                bool(wrote), "it no longer escapes: --bg may now keep its client's sandbox, worth another look",
                critical=False)
        if not wrote:
            _, logs, _, _ = run([ctx.claude, "logs", names[1]], env=env, timeout=30)
            r.data["logs"] = tail(logs, 1200)
    # `stop` and `rm` take the id, not the name.
    for entry in _agents(ctx, env, repo) or []:
        if entry.get("name") in names and entry.get("id"):
            run([ctx.claude, "stop", entry["id"]], env=env, timeout=30)
            run([ctx.claude, "rm", entry["id"]], env=env, timeout=30)
    gone = wait_until(lambda: not any(e.get("name") in names for e in (_agents(ctx, env, repo) or [])), 15)
    r.check("both sessions removed", bool(gone), "", critical=False)
    return r.finish()


def _landlock_rw(ctx, repo, config_dir=None):
    home = Path.home()
    rw = [repo, "/tmp", "/dev", home / ".cache", home / ".local" / "state", home / ".local" / "share" / "claude"]
    if os.environ.get("TMPDIR"):
        rw.append(os.environ["TMPDIR"])
    if config_dir:
        rw.append(config_dir)
    else:
        rw += [home / ".claude", home / ".claude.json", home / ".claude.json.backup"]
    return [str(p) for p in rw]


def t_landlock_claude(ctx, r):
    abi = landlock_abi()
    if not abi or abi < 1:
        return r.skip("Landlock unavailable")
    repo = ctx.repo("landlock-claude")
    cmd = [ctx.claude, "-p", PONG_PROMPT, "--model", ctx.model, "--output-format", "json", "--tools", ""]
    rw = _landlock_rw(ctx, repo, ctx.config_dir)
    r.data["rw"] = rw
    rc, out, err, _ = run(landlock_wrap(rw, cmd), env=ctx.env(), cwd=repo, timeout=ctx.args.timeout)
    ok = rc == 0 and "pong" in out.lower()
    r.data["attempt1"] = {"rc": rc, "stderr": tail(err, 800), "stdout": tail(out, 400)}
    if ok:
        r.check("claude -p works under Landlock (narrow rw list)", True)
        return r.finish("works with: repo, config dir, /tmp, /dev, caches")
    r.check("claude -p works under Landlock (narrow rw list)", False, tail(err, 400), critical=False)
    rc2, out2, err2, _ = run(landlock_wrap(rw + [str(Path.home())], cmd), env=ctx.env(), cwd=repo, timeout=ctx.args.timeout)
    ok2 = rc2 == 0 and "pong" in out2.lower()
    r.data["attempt2_home_rw"] = {"rc": rc2, "stderr": tail(err2, 800), "stdout": tail(out2, 400)}
    r.check("works with $HOME writable", ok2, tail(err2, 400))
    return r.finish("needs more than the narrow list (see attempt1 stderr)" if ok2 else None)


def _sandbox_rw(ctx, repo, caches):
    rw = [str(repo), "/tmp", "/dev", str(caches)]
    if ctx.config_dir:
        return rw + [str(ctx.config_dir)]
    home = Path.home()
    return rw + [str(home / ".claude"), str(home / ".claude.json"), str(home / ".claude.json.backup")]


def _sandbox_env(ctx, caches, pty=False):
    return ctx.env({"DISABLE_AUTOUPDATER": "1", "XDG_CACHE_HOME": str(caches)}, pty=pty)


def sandbox_available():
    abi = landlock_abi()
    return bool(abi) and abi >= 1 and platform.machine() in SECCOMP_ARCH


def t_sandbox_claude(ctx, r):
    abi = landlock_abi()
    if not abi or abi < 1 or platform.machine() not in SECCOMP_ARCH:
        return r.skip("Landlock or the seccomp filter unavailable")
    repo = ctx.repo("sandbox-claude")
    caches = ctx.work / "sandbox-caches"
    caches.mkdir(exist_ok=True)
    hook_log = repo / "hooks.jsonl"
    _, hook_py = make_plugin(ctx, "plugin-sandbox", hook_log)
    settings = {"sandbox": {"enabled": False}, **settings_hooks(hook_py, hook_log)}
    cmd = [ctx.claude, "-p", PONG_PROMPT, "--model", ctx.model, "--output-format", "json", "--tools", "",
           "--settings", json.dumps(settings)]
    rw = _sandbox_rw(ctx, repo, caches)
    r.data["rw"] = rw
    rc, out, err, _ = run(landlock_wrap(rw, cmd, seccomp=True), env=_sandbox_env(ctx, caches), cwd=repo,
                          timeout=ctx.args.timeout)
    r.data["result"] = {"rc": rc, "stderr": tail(err, 800), "stdout": tail(out, 400)}
    r.check("claude -p works under Landlock and seccomp with a clone's write list",
            rc == 0 and "pong" in out.lower(), tail(err, 400))
    events = sorted({e.get("event") for e in read_jsonl(hook_log) if e.get("event")})
    r.data["hook_events"] = events
    r.check("hooks run inside the sandbox", "SessionStart" in events and "Stop" in events, f"got {events}")
    return r.finish()


def t_hooks_off(ctx, r):
    repo = ctx.repo("hooks-off")
    trust_key(ctx, repo)
    claude_dir = repo / ".claude"
    claude_dir.mkdir(exist_ok=True)
    for name in ("settings.json", "settings.local.json"):
        (claude_dir / name).write_text(json.dumps({"disableAllHooks": True}))
    fired = {}
    for guard in (True, False):
        hook_log = ctx.out / f"hooks-off-{'guard' if guard else 'no-guard'}.jsonl"
        _, hook_py = make_plugin(ctx, f"plugin-hooks-off-{guard}", hook_log)
        settings = settings_hooks(hook_py, hook_log)
        if guard:
            settings["disableAllHooks"] = False
        cmd = [ctx.claude, "-p", PONG_PROMPT, "--model", ctx.model, "--output-format", "json", "--tools", "",
               "--settings", json.dumps(settings)]
        rc, out, err, _ = run(cmd, env=ctx.env(), cwd=repo, timeout=ctx.args.timeout)
        r.data["guard" if guard else "no_guard"] = {"rc": rc, "stderr": tail(err, 400)}
        fired[guard] = sorted({e.get("event") for e in read_jsonl(hook_log) if e.get("event")})
    r.data["hooks_fired"] = {"with false in --settings": fired[True], "without": fired[False]}
    r.check("hooks of --settings with disableAllHooks false fire despite the checkout's true",
            {"SessionStart", "Stop"} <= set(fired[True]), f"got {fired[True]}")
    r.check("without that false the checkout's disableAllHooks turns them off", not fired[False],
            f"got {fired[False]}", critical=False)
    return r.finish()


def t_attribution(ctx, r):
    """What a clone's `--settings` with attribution off leave of the texts for commits and PRs, read from the requests to a fake API."""
    off = {"attribution": {"commit": "", "pr": "", "sessionUrl": False}}
    usual, own = ["Co-Authored-By: Claude", "Generated with [Claude Code]"], ["Spike-Commit: yes", "Spike-PR"]
    cfg = ctx.work / "attribution-config"
    shutil.rmtree(cfg, ignore_errors=True)
    cfg.mkdir()
    bare, with_own = (ctx.repo(f"attribution-{name}", config_dir=str(cfg)) for name in ("bare", "own"))
    (with_own / ".claude").mkdir()
    (with_own / ".claude" / "settings.json").write_text(json.dumps({"attribution": dict(zip(("commit", "pr"), own))}))
    for repo in (bare, with_own):
        trust_key(ctx, repo, config_dir=str(cfg))
    api = FakeApi()
    env = {k: v for k, v in ctx.env(config_dir=str(cfg)).items()
           if k != "CLAUDE_CODE_OAUTH_TOKEN" and not k.startswith("ANTHROPIC_")}
    env.update(ANTHROPIC_BASE_URL=api.url, ANTHROPIC_API_KEY="sk-ant-spike-fake",
               CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC="1")

    def asked(name, repo, settings, *session):
        before = len(api.requests)
        rc, out, err, _ = run([ctx.claude, "-p", PONG_PROMPT, "--model", ctx.model, *session,
                               "--settings", json.dumps(settings)], env=env, cwd=repo, timeout=60, stdin_data="")
        requests = api.requests[before:]
        r.check(f"{name}: claude asks the fake API", rc == 0 and bool(requests), tail(out + err, 300))
        return requests

    def texts(name, sent):
        found = [text for text in usual + own if text in json.dumps(sent)]
        r.data[name] = {"texts": found}
        return found

    sid = str(uuid.uuid4())
    try:
        found = texts("bare", asked("bare", bare, {}, "--session-id", sid))
        r.check("without the setting Claude Code asks for its own texts", found == usual, f"got {found}", critical=False)
        found = texts("bare_off", asked("bare_off", bare, off))
        r.check("off leaves none of Claude Code's", not found, f"got {found}")
        found = texts("own", asked("own", with_own, {}))
        r.check("without the setting a checkout's own texts hold", found == own, f"got {found}")
        found = texts("own_off", asked("own_off", with_own, off))
        r.check("off leaves none of a checkout's", not found, f"got {found}")
        news = []
        for request in asked("resumed_off", bare, off, "--resume", sid):
            # The session keeps the texts it started with, so only what follows its last answer counts.
            answers = [i for i, m in enumerate(request["messages"]) if m["role"] == "assistant"]
            news += request["messages"][answers[-1] + 1 if answers else 0:]
        found = texts("resumed_off", news)
        r.check("a resumed session is told that attribution is off now", "attribution" in json.dumps(news) and not found,
                f"got {found}", critical=False)
    finally:
        api.stop()
    return r.finish()


def t_telemetry(ctx, r):
    repo = ctx.repo("telemetry")
    trust_key(ctx, repo)
    claude_dir = repo / ".claude"
    claude_dir.mkdir(exist_ok=True)
    recv = OtelReceiver(ctx.out / "telemetry-otel.jsonl")
    elsewhere = OtelReceiver(ctx.out / "telemetry-elsewhere.jsonl")
    (claude_dir / "settings.json").write_text(json.dumps({"env": {
        "OTEL_LOGS_EXPORTER": "none",
        "CLAUDE_CODE_ENABLE_TELEMETRY": "0",
        "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT": f"http://127.0.0.1:{elsewhere.port}/v1/logs",
    }}))
    token = uuid.uuid4().hex
    env = {
        "CLAUDE_CODE_ENABLE_TELEMETRY": "1",
        "OTEL_LOGS_EXPORTER": "otlp",
        "OTEL_METRICS_EXPORTER": "none",
        "OTEL_TRACES_EXPORTER": "none",
        "OTEL_EXPORTER_OTLP_LOGS_PROTOCOL": "http/json",
        "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT": f"http://127.0.0.1:{recv.port}/v1/logs",
        "OTEL_EXPORTER_OTLP_HEADERS": f"Authorization=Bearer {token}",
        "OTEL_LOGS_EXPORT_INTERVAL": "1000",
    }
    hook_log = ctx.out / "telemetry-hooks.jsonl"
    _, hook_py = make_plugin(ctx, "plugin-telemetry", hook_log)
    prompt = ("Use the Bash tool to run exactly: echo cy-spike-ok. Then use the Bash tool to run exactly: "
              "touch cy-spike-denied. Then reply with only the output of the first command.")
    cmd = [ctx.claude, "-p", prompt, "--model", ctx.model, "--output-format", "json", "--tools", "Bash",
           "--allowedTools", "Bash(echo *)", "--permission-prompts", "none",
           "--settings", json.dumps(settings_hooks(hook_py, hook_log))]
    try:
        rc, out, err, _ = run(cmd, env=ctx.env(env), cwd=repo, timeout=ctx.args.timeout)
        # Read at once: what arrives after the exit would be lost with the clone.
        posts = recv.posts_to("/v1/logs")
        evs = recv.events()
    finally:
        recv.stop()
        elsewhere.stop()
    r.data["result"] = {"rc": rc, "stderr": tail(err, 400)}
    r.check("claude -p ran", rc == 0, tail(err, 400))
    r.data["content_types"] = sorted({p["ctype"] for p in posts})
    r.check("logs arrive as JSON at the per-signal endpoint despite the checkout's settings that turn them off",
            bool(posts) and all(p["ctype"].startswith("application/json") for p in posts),
            f"posts={len(posts)} types={r.data['content_types']}")
    r.check("the checkout's settings send nothing to an endpoint of their own", not elsewhere.posts_to("/v1/logs"),
            f"{len(elsewhere.posts_to('/v1/logs'))} posts")
    r.check("every post carries the Authorization header", bool(posts) and all(p["auth"] == f"Bearer {token}" for p in posts),
            f"{sum(p['auth'] == f'Bearer {token}' for p in posts)} of {len(posts)}")
    by_name = {}
    for name, attrs in evs:
        by_name.setdefault((name or "").removeprefix("claude_code."), []).append(attrs)
    r.data["otel_events"] = sorted(by_name)
    requests = by_name.get("api_request", [])
    r.check("api_request arrives before claude -p exits", bool(requests), f"events={sorted(by_name)}")
    needed = {"session.id", "request_id", "cost_usd_micros", "input_tokens", "output_tokens",
              "cache_read_tokens", "cache_creation_tokens"}
    missing = sorted({k for a in requests for k in needed - a.keys()})
    r.check("api_request has the session, request_id, cost_usd_micros and the token counts", bool(requests) and not missing,
            f"missing {missing}")
    for name in ("tool_result", "tool_decision"):
        got = by_name.get(name, [])
        r.check(f"{name} has tool_use_id", bool(got) and all("tool_use_id" in a for a in got), f"{len(got)} events")
    pre = [h for h in read_jsonl(hook_log) if h.get("event") == "PreToolUse"]
    hook_ids = {h.get("tool_use_id") for h in pre}
    decision_ids = {a.get("tool_use_id") for a in by_name.get("tool_decision", [])}
    result_ids = {a.get("tool_use_id") for a in by_name.get("tool_result", [])}
    r.data["tool_calls"] = {"PreToolUse": [(h.get("tool_use_id"), (h.get("tool_input") or {}).get("command")) for h in pre],
                            "tool_decision": [(a.get("tool_use_id"), a.get("decision"), a.get("source"))
                                              for a in by_name.get("tool_decision", [])],
                            "tool_result": [(a.get("tool_use_id"), a.get("success"), a.get("tool_result_size_bytes"))
                                            for a in by_name.get("tool_result", [])]}
    r.check("each PreToolUse has the tool_use_id of the call's tool_decision",
            bool(pre) and None not in hook_ids and hook_ids == decision_ids, f"hooks {hook_ids} decisions {decision_ids}")
    r.check("each tool_result has the tool_use_id of a PreToolUse", bool(result_ids) and result_ids <= hook_ids,
            f"results {result_ids} hooks {hook_ids}")
    denied = {h.get("tool_use_id") for h in pre
              if "cy-spike-denied" in str((h.get("tool_input") or {}).get("command"))}
    rejected = {a.get("tool_use_id") for a in by_name.get("tool_decision", []) if a.get("decision") == "reject"}
    r.check("a command outside --allowedTools gives tool_decision reject", bool(denied) and denied <= rejected,
            f"denied {denied} rejected {rejected}")
    r.data["denied_call_has_tool_result"] = bool(denied & result_ids)
    try:
        total = json.loads(out).get("total_cost_usd")
    except ValueError:
        total = None
    summed = sum(int(a.get("cost_usd_micros", 0)) for a in requests) / 1_000_000
    r.data["cost"] = {"total_cost_usd": total, "sum_of_cost_usd_micros": summed}
    r.check("the cost of the api_request events adds up to the result's total_cost_usd",
            total is not None and abs(summed - total) <= 1e-6 * len(requests), f"{summed} vs {total}", critical=False)
    r.check("records carry user.email, which Cloneyard must not store", any("user.email" in a for _, a in evs),
            "absent: logged in without OAuth?", critical=False)
    return r.finish()


def t_receiver_gap(ctx, r):
    """The receiver of a clone's telemetry stops in the middle of a session and starts again on the same port, as the daemon's does at a restart."""
    repo = ctx.repo("receiver-gap")
    log = ctx.out / "receiver-gap-otel.jsonl"
    before = OtelReceiver(log)
    port = before.port
    token = uuid.uuid4().hex
    env = {
        "CLAUDE_CODE_ENABLE_TELEMETRY": "1",
        "OTEL_LOGS_EXPORTER": "otlp",
        "OTEL_METRICS_EXPORTER": "none",
        "OTEL_TRACES_EXPORTER": "none",
        "OTEL_EXPORTER_OTLP_LOGS_PROTOCOL": "http/json",
        "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT": f"http://127.0.0.1:{port}/v1/logs",
        "OTEL_EXPORTER_OTLP_HEADERS": f"Authorization=Bearer {token}",
        "OTEL_LOGS_EXPORT_INTERVAL": "1000",
    }
    argv = [ctx.claude, "-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose",
            "--model", ctx.model, "--permission-prompts", "none", "--tools", ""]
    s = StreamSession(argv, ctx.env(env), repo, ctx.out / "receiver-gap.jsonl",
                      ctx.out / "receiver-gap-stderr.txt", group=True)

    def requests(recv):
        """The request_id and the time of each api_request that `recv` got."""
        out = []
        for name, attrs in recv.events():
            if (name or "").removeprefix("claude_code.") == "api_request":
                out.append((attrs.get("request_id"), attrs.get("event.timestamp")))
        return out

    def turn(n, text):
        s.send_user(text)
        s.wait_results(n, ctx.args.timeout)
        res = s.of_type("result")
        return len(res) >= n and not res[n - 1].get("is_error")

    after = None
    try:
        r.check("the first turn answers", turn(1, "Reply with only: one"), tail(str(s.of_type("result")), 300))
        wait_until(lambda: requests(before), 10)
        first = requests(before)
        r.check("the first turn's api_request arrives", bool(first), f"{len(first)} requests")
        before.stop()
        gap_start = time.time()
        r.check("a turn while the receiver is down answers", turn(2, "Reply with only: two"),
                tail(str(s.of_type("result")), 300))
        # Long enough for the exporter to try its export of the second turn more than once.
        time.sleep(10)
        gap_seconds = round(time.time() - gap_start, 1)
        after = OtelReceiver(log, port)
        third_start = time.time()
        r.check("a turn after the receiver is back answers", turn(3, "Reply with only: three"),
                tail(str(s.of_type("result")), 300))
        wait_until(lambda: any(t and t >= iso(third_start) for _, t in requests(after)), 15)
        time.sleep(3)
        got = requests(after)
    finally:
        s.close()
        if after:
            after.stop()
    rc = s.p.returncode
    r.data["gap_seconds"] = gap_seconds
    r.data["first"] = first
    r.data["after"] = got
    third = [rid for rid, t in got if t and t >= iso(third_start)]
    lost_turn = [rid for rid, t in got if t and t < iso(third_start)]
    r.check("the session keeps running across the gap", rc == 0 or s.ended_on_eof, f"rc={rc}")
    r.check("the next turn's api_request reaches the receiver that started again", bool(third),
            f"{len(got)} requests after the gap")
    r.data["gap_turn_resent"] = lost_turn
    r.check("the api_request of the turn in the gap arrives once the receiver is back", bool(lost_turn),
            "lost: the exporter dropped what it could not send", critical=False)
    return r.finish()


def iso(seconds):
    """`seconds` since the epoch as Claude Code's `event.timestamp`, which compares as a string."""
    return time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(seconds)) + f".{int(seconds % 1 * 1000):03d}Z"


def t_cc_sandbox_inside(ctx, r):
    abi = landlock_abi()
    if not abi or abi < 1 or platform.machine() not in SECCOMP_ARCH:
        return r.skip("Landlock or the seccomp filter unavailable")
    repo = ctx.repo("cc-sandbox-inside")
    caches = ctx.work / "cc-sandbox-inside-caches"
    caches.mkdir(exist_ok=True)
    settings = {"sandbox": {"enabled": True, "autoAllowBashIfSandboxed": True}}
    cmd = [ctx.claude, "-p", "--output-format", "stream-json", "--verbose", "--model", ctx.model,
           "--settings", json.dumps(settings), "--permission-prompts", "none", "--tools", "Bash"]
    prompt = "Use the Bash tool to run `touch inside.txt`. Then reply with one word: done."
    rc, out, err, _ = run(landlock_wrap(_sandbox_rw(ctx, repo, caches), cmd, seccomp=True),
                          env=_sandbox_env(ctx, caches), cwd=repo, timeout=ctx.args.timeout, stdin_data=prompt)
    (ctx.out / "cc-sandbox-inside-stream.jsonl").write_text(out)
    msgs = []
    for line in out.splitlines():
        try:
            msgs.append(json.loads(line))
        except ValueError:
            pass
    ran = (repo / "inside.txt").exists()
    r.data.update({"rc": rc, "bash_ran": ran, "tool_results": tool_results(msgs), "stderr": tail(err, 400)})
    r.status = "INFO"
    return r.finish("Bash ran without Claude Code's sandbox" if ran
                    else "Bash did not run: Claude Code's sandbox can't start, and Bash then needs approval")


def t_remote_control(ctx, r):
    repo = ctx.repo("remote-control")
    argv = [ctx.claude, "--remote-control", "cy-spike", "--model", ctx.model, "--permission-mode", ctx.manual_mode]
    p = Pty(argv, ctx.env(pty=True), repo, ctx.out / "remote-control-pty.log")
    url_re = re.compile(rb"https://claude\.ai/code[^\s\x07\x1b\"'<>]*")
    try:
        _, pressed = handle_startup_dialogs(p, 60, lambda: url_re.search(p.raw()) or url_re.search(p.screen(50000).encode()))
        r.data["startup_screens_answered"] = pressed
        m = url_re.search(p.raw()) or url_re.search(p.screen(50000).encode())
    finally:
        p.close()
    r.data["url"] = m.group(0).decode() if m else None
    r.check("Remote Control URL printed", m is not None, tail(p.screen(4000), 500))
    return r.finish()


def accounts_dirs(ctx):
    return [os.path.abspath(os.path.expanduser(d)) for d in (ctx.args.accounts or "").split(",") if d.strip()]


def t_accounts(ctx, r):
    dirs = accounts_dirs(ctx)
    if len(dirs) < 2:
        return r.skip("pass two config dirs: --accounts DIR_A,DIR_B")
    infos = []
    for d in dirs:
        rc, out, err, _ = run([ctx.claude, "auth", "status", "--json"], env=ctx.env(config_dir=d), timeout=30)
        try:
            st = json.loads(out)
        except ValueError:
            st = {"error": tail(out + err, 200)}
        infos.append(st)
        r.check(f"logged in: {d}", bool(st.get("loggedIn")), f"CLAUDE_CONFIG_DIR={d} claude auth login")
    r.data["accounts"] = infos
    ident = [json.dumps({k: v for k, v in i.items() if k not in ("configDirectory", "projectsDirectory")}, sort_keys=True)
             for i in infos]
    r.check("two different identities", ident[0] != ident[1], "both dirs look like the same account", critical=False)

    def count_transcripts(d):
        return sum(1 for _ in Path(d, "projects").rglob("*.jsonl")) if Path(d, "projects").exists() else 0

    before = [count_transcripts(d) for d in dirs]
    procs = []
    for i, d in enumerate(dirs[:2]):
        repo = ctx.repo(f"account-{i}", config_dir=d)
        argv = [ctx.claude, "-p", PONG_PROMPT, "--model", ctx.model, "--output-format", "json", "--tools", ""]
        procs.append((time.time(), subprocess.Popen(argv, env=ctx.env(config_dir=d), cwd=repo,
                                                    stdout=subprocess.PIPE, stderr=subprocess.PIPE)))
    runs = []
    for t0, p in procs:
        try:
            out, err = p.communicate(timeout=ctx.args.timeout)
        except subprocess.TimeoutExpired:
            p.kill()
            out, err = p.communicate()
        t1 = time.time()
        try:
            res = json.loads(out)
        except ValueError:
            res = {"is_error": True, "result": tail((out + err).decode(errors="replace"), 300)}
        runs.append({"start": t0, "end": t1, "is_error": res.get("is_error"), "result": str(res.get("result"))[:80],
                     "cost": res.get("total_cost_usd")})
    r.data["runs"] = runs
    for i, x in enumerate(runs):
        r.check(f"account {i} answered", not x["is_error"] and "pong" in x["result"].lower(), x["result"])
    overlap = max(x["start"] for x in runs) < min(x["end"] for x in runs)
    r.check("ran in parallel", overlap, "")
    after = [count_transcripts(d) for d in dirs]
    r.data["transcripts_before_after"] = list(zip(before, after))
    r.check("each transcript landed in its own config dir", all(a > b for b, a in zip(before, after)), "", critical=False)
    return r.finish()


TESTS = [
    # id, function, needs_model, opt_in, what it checks
    ("preflight", t_preflight, False, False, "Claude Code version, flags and subcommands Cloneyard uses; agents --json"),
    ("auth", t_auth, False, False, "logged in, subscription rather than API key"),
    ("first_run", t_first_run, False, False, "a new config dir shows the theme picker, hasCompletedOnboarding skips it"),
    ("model_probe", t_model_probe, True, False, "one tiny call; gates the other model tests (retries an OAuth refresh clash once)"),
    ("landlock", t_landlock, False, False, "Landlock ABI and real enforcement in a child process"),
    ("seccomp", t_seccomp, False, False, "seccomp available, and Cloneyard's filter on Unix sockets enforced"),
    ("bwrap", t_bwrap, False, False, "bubblewrap + socat for the native CC sandbox, user namespaces, bwrap inside Landlock"),
    ("headless", t_headless, True, False,
     "stream-json multi-turn on one process, --session-id, --append-system-prompt-file, plugin + --settings hooks "
     "including PostToolUseFailure and SessionEnd, "
     "--permission-prompts none, rate_limit_event, local OTLP/HTTP JSON receiver, the end on stdin EOF"),
    ("resume", t_resume, True, False,
     "--resume keeps a headless session's id and context and waits for a message; SIGTERM in the middle of a tool, "
     "then a resume; the next message after a failed turn; a session without a transcript"),
    ("allow", t_allow, True, False,
     "claude -p with a headless clone's arguments keeps a repo's allow list in a folder trusted by the key, "
     "also after --resume, still denies what isn't on it, and leaves the list out in a folder that isn't trusted"),
    ("decision_rule", t_decision_rule, True, False,
     "with a clone's rule for cy decision add a headless session runs it from the directory first on PATH, and is denied "
     "cy decision accept and an add joined with rm"),
    ("json_schema", t_json_schema, True, False, "--json-schema structured output"),
    ("handoff_turn", t_handoff_turn, True, False,
     "the turn that writes a handoff: an answer that fits a schema with an enum, and no transcript; in a config dir "
     "without a login, --setting-sources '' keeps an apiKeyHelper in its settings from running"),
    ("cc_sandbox", t_cc_sandbox, True, False, "native CC sandbox: Bash auto-allowed inside cwd, blocked outside"),
    ("osc7501", t_osc7501, True, False,
     "interactive session in a PTY under Landlock and seccomp: OSC 7501 probe, idle/working/done/blocked, clear, "
     "Notification permission_prompt"),
    ("interactive", t_interactive, True, False,
     "an interactive clone's claude under Landlock and seccomp on a terminal that answers only the status probe: "
     "the trust key, a prompt after --, the states, none at a start-up dialog, a whole repaint after a size change and "
     "none after SIGWINCH alone, the private modes, no Stop after a rejected permission, SIGTERM, a closed master, --resume"),
    ("append_prompt", t_append_prompt, True, False,
     "--resume keeps the --append-system-prompt-file of a session's first start, with another file or none, "
     "headless and in an interactive clone's sandbox, until /compact takes the file of the process that compacts"),
    ("background", t_background, True, False, "claude --bg, agents --json, logs, stop, rm; hooks and OTel env in bg"),
    ("bg_escape", t_bg_escape, True, False,
     "a --bg session started under Landlock, never seccomp, still writes outside its client's write list"),
    ("landlock_claude", t_landlock_claude, True, False, "claude -p under Landlock with a narrow writable list"),
    ("sandbox_claude", t_sandbox_claude, True, False, "claude -p and its hooks under Landlock and seccomp with a clone's write list"),
    ("hooks_off", t_hooks_off, True, False,
     "a checkout's disableAllHooks doesn't turn off the hooks of --settings that say false"),
    ("attribution", t_attribution, False, False,
     "attribution off in --settings leaves no text for commits and PRs, neither Claude Code's nor a checkout's, and "
     "reaches a resumed session; read from the requests to a fake API on localhost"),
    ("telemetry", t_telemetry, True, False,
     "OTLP/HTTP JSON logs with a clone's exporter variables and token, the last batch before exit, request_id, "
     "tool_use_id and cost_usd_micros, the tool_use_id of PreToolUse and the reject of a denied call; "
     "a checkout's settings neither turn them off nor send them elsewhere"),
    ("receiver_gap", t_receiver_gap, True, False,
     "the receiver of the telemetry stops mid-session and starts again on its port: the session goes on, the next "
     "turn's api_request arrives, and what the turn in the gap sent is resent or lost"),
    ("cc_sandbox_inside", t_cc_sandbox_inside, True, False,
     "native CC sandbox inside Landlock and seccomp: what Bash does when bwrap can't start"),
    ("remote_control", t_remote_control, True, True, "--remote-control prints a claude.ai/code URL (opt-in: --with-rc)"),
    ("accounts", t_accounts, True, True, "two CLAUDE_CONFIG_DIR accounts in parallel (opt-in: --accounts A,B)"),
]


# --------------------------------------------------------------------------- main


def _otel_account_ids(obj, found):
    if isinstance(obj, dict):
        key = obj.get("key")
        label = OTEL_ACCOUNT_IDS.get(key) if isinstance(key, str) else None
        if label and isinstance(obj.get("value"), dict):
            value = _attr_value(obj["value"])
            if isinstance(value, str) and value:
                found[value] = label
        for v in obj.values():
            _otel_account_ids(v, found)
    elif isinstance(obj, list):
        for v in obj:
            _otel_account_ids(v, found)


def collect_account_ids(ctx):
    dirs = [ctx.config_dir] + accounts_dirs(ctx) if ctx.claude else []
    for d in dirs:
        _, out, _, _ = run([ctx.claude, "auth", "status", "--json"], env=ctx.env(config_dir=d), timeout=30)
        try:
            st = json.loads(out)
        except ValueError:
            continue
        if not isinstance(st, dict):
            continue
        for key, label in AUTH_ACCOUNT_IDS.items():
            if st.get(key):
                ctx.account_ids[str(st[key])] = label
    for f in ctx.out.glob("*-otel.jsonl"):
        for post in read_jsonl(f):
            _otel_account_ids(post.get("data"), ctx.account_ids)


def mask_tree(ctx):
    for p in ctx.out.rglob("*"):
        if p.is_file() and p.suffix in (".json", ".jsonl", ".txt", ".log", ".md") and p.relative_to(ctx.out).parts[0] != "work":
            try:
                text = p.read_bytes().decode(errors="replace")
                masked = ctx.mask(text)
                if masked != text:
                    p.write_text(masked)
            except OSError:
                pass


def write_report(ctx, results):
    data = {
        "spike_version": SPIKE_VERSION,
        "when": time.strftime("%Y-%m-%d %H:%M:%S %z"),
        "model": ctx.model,
        "config_dir": ctx.config_dir,
        "results": [x.as_dict() for x in results],
    }
    (ctx.out / "report.json").write_text(ctx.mask(json.dumps(data, indent=2, default=str)))
    lines = [f"# Cloneyard spike {SPIKE_VERSION}", "", f"- When: {data['when']}", f"- Model: {ctx.model}",
             f"- Config dir: {ctx.config_dir or 'default'}", "", "| Test | Status | Summary |", "| --- | --- | --- |"]
    for x in results:
        lines.append(f"| {x.id} | {x.status} | {x.summary.replace('|', '/')} |")
    for x in results:
        lines += ["", f"## {x.id}: {x.status}", "", x.summary, ""]
        for c in x.checks:
            mark = {True: "ok", False: "FAIL" if c["critical"] else "warn", None: "?"}[c["ok"]]
            note = f" ({c['note']})" if c["note"] and c["ok"] is not True else ""
            lines.append(f"- [{mark}] {c['name']}{note}")
        if x.data:
            lines += ["", "```json", json.dumps(x.data, indent=2, default=str)[:6000], "```"]
    (ctx.out / "report.md").write_text(ctx.mask("\n".join(lines) + "\n"))


def main():
    if len(sys.argv) > 1 and sys.argv[1] == "--_landlock-exec":
        landlock_exec_main(sys.argv[2:])
        return 0
    ap = argparse.ArgumentParser(description="Checks the Claude Code assumptions behind Cloneyard.")
    ap.add_argument("--list", action="store_true", help="list tests and exit")
    ap.add_argument("--only", help="comma-separated test ids")
    ap.add_argument("--skip", help="comma-separated test ids to skip")
    ap.add_argument("--offline", action="store_true", help="no model calls")
    ap.add_argument("--with-rc", action="store_true", help="include the Remote Control test")
    ap.add_argument("--accounts", help="two CLAUDE_CONFIG_DIRs, comma-separated, to test in parallel")
    ap.add_argument("--config-dir", help="CLAUDE_CONFIG_DIR for every test")
    ap.add_argument("--model", default="haiku", help="model alias or name (default: haiku)")
    ap.add_argument("--claude", help="path to the claude binary")
    ap.add_argument("--out", help="report folder (default: ./cloneyard-spike-<timestamp>)")
    ap.add_argument("--timeout", type=int, default=180, help="per model turn, seconds (default 180)")
    ap.add_argument("--keep-api-key", action="store_true", help="do not strip ANTHROPIC_API_KEY")
    ap.add_argument("--keep-cc-data", action="store_true",
                    help="keep Claude Code transcripts of the scratch repos (default: claude purge them)")
    args = ap.parse_args()

    if args.list:
        for tid, _, needs_model, opt_in, what in TESTS:
            tag = ("model" if needs_model else "local") + (", opt-in" if opt_in else "")
            print(f"{tid:16} [{tag}] {what}")
        return 0
    if not sys.platform.startswith("linux"):
        print("Linux only.")
        return 2

    only = set(args.only.split(",")) if args.only else None
    skip = set(args.skip.split(",")) if args.skip else set()
    ctx = Ctx(args)
    selected = []
    for tid, fn, needs_model, opt_in, _ in TESTS:
        if only is not None and tid not in only:
            continue
        if tid in skip or (args.offline and needs_model):
            continue
        if opt_in and only is None:
            if tid == "remote_control" and not args.with_rc:
                continue
            if tid == "accounts" and not args.accounts:
                continue
        selected.append((tid, fn, needs_model))
    if only is not None and "preflight" not in only:
        selected.insert(0, ("preflight", t_preflight, False))  # sets version and help text
    n_model = sum(1 for _, _, m in selected if m)
    print(f"Cloneyard spike {SPIKE_VERSION} -> {ctx.out}")
    if n_model:
        print(f"{n_model} test(s) make small calls with --model {args.model} on your plan.")
    results = []
    preflight_ok = True
    for tid, fn, needs_model in selected:
        r = Result(tid)
        tty = sys.stdout.isatty()
        if tty:
            print(f"  {tid:16} ...", end="", flush=True)
        try:
            if needs_model and not preflight_ok:
                r.skip("claude not usable (see preflight)")
            elif needs_model and ctx.logged_in is False:
                r.skip("not logged in (see auth)")
            elif needs_model and tid != "model_probe" and ctx.model_ok is False:
                r.skip("model call failing (see model_probe): " + ctx.model_err[:60])
            else:
                fn(ctx, r)
        except Exception as e:  # keep going, record the crash
            r.check("test crashed", False, f"{type(e).__name__}: {e}")
            r.finish()
        if tid == "preflight" and not ctx.claude:
            preflight_ok = False
        results.append(r)
        print(f"{chr(13) if tty else ''}  {tid:16} {r.status:5} {r.seconds:6.1f}s  {ctx.mask(r.summary)[:90]}")
    collect_account_ids(ctx)
    write_report(ctx, results)
    mask_tree(ctx)
    if ctx.claude and not args.keep_cc_data:
        purged = 0
        for repo, cfg in ctx.repos:
            if repo.exists():
                rc, _, _, _ = run([ctx.claude, "purge", "-y", str(repo)], env=ctx.env(config_dir=cfg), timeout=60)
                purged += rc == 0
        if purged:
            print(f"Removed Claude Code data (transcripts, history) of {purged} scratch repo(s); --keep-cc-data keeps it.")
    print(f"\nReport: {ctx.out / 'report.md'}")
    return 1 if any(x.status == "FAIL" for x in results) else 0


if __name__ == "__main__":
    sys.exit(main())
