"""`rustai mcp` as an app runs it: a real process, spoken to over its pipes."""

import json
import os
import queue
import signal
import subprocess
import sys
import threading

import pytest

import rustai

CLI = [sys.executable, "-m", "rustai._cli"]


class Server:
    def __init__(self):
        self.proc = subprocess.Popen(CLI + ["mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                     stderr=subprocess.PIPE, text=True, encoding="utf-8")
        self.lines = queue.Queue()
        self.seen = []
        self.id = 0
        threading.Thread(target=self._read, daemon=True).start()
        self.info = self.request("initialize", {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "test", "version": "0"}})
        self.send({"method": "notifications/initialized"})

    def _read(self):
        for line in self.proc.stdout:
            self.seen.append(line)
            self.lines.put(line)

    def send(self, message):
        self.proc.stdin.write(json.dumps({"jsonrpc": "2.0", **message}) + "\n")
        self.proc.stdin.flush()

    def request(self, method, params=None):
        self.id += 1
        self.send({"id": self.id, "method": method, "params": params or {}})
        reply = json.loads(self.lines.get(timeout=10))
        assert reply["id"] == self.id
        return reply["result"]


@pytest.fixture
def server():
    server = Server()
    yield server
    server.proc.kill()
    server.proc.wait()


def run(*args):
    return subprocess.run(CLI + list(args), capture_output=True, text=True, encoding="utf-8",
                          timeout=10, stdin=subprocess.DEVNULL)


def test_handshake_lists_two_small_tools(server):
    assert server.info["serverInfo"] == {"name": "rustai", "version": rustai.__version__}
    tools = server.request("tools/list")["tools"]
    assert sorted(t["name"] for t in tools) == ["read", "research"]
    assert rustai.count_tokens(json.dumps(tools)) <= 600


def test_a_bad_call_is_a_tool_error_and_the_server_survives(server):
    bad = server.request("tools/call",
                         {"name": "read", "arguments": {"urls": ["http://127.0.0.1/"]}})
    assert bad["isError"] and "internal" in bad["content"][0]["text"]
    assert "structuredContent" not in bad
    empty = server.request("tools/call", {"name": "research"})
    assert empty["isError"] and "question" in empty["content"][0]["text"]
    assert len(server.request("tools/list")["tools"]) == 2
    assert all(json.loads(line)["jsonrpc"] == "2.0" for line in server.seen)


def test_closing_stdin_ends_it(server):
    server.proc.stdin.close()
    assert server.proc.wait(timeout=5) == 0
    assert server.proc.stderr.read() == ""


def test_leaving_in_the_middle_of_a_call_ends_it(server):
    server.send({"id": 99, "method": "tools/call",
                 "params": {"name": "research", "arguments": {"question": "tokio"}}})
    server.proc.stdin.close()
    server.proc.wait(timeout=10)


@pytest.mark.skipif(os.name == "nt", reason="SIGINT is not sent this way on Windows")
def test_ctrl_c_ends_it(server):
    server.proc.send_signal(signal.SIGINT)
    server.proc.wait(timeout=5)


def test_nobody_on_the_other_end_is_not_an_error():
    done = run("mcp")
    assert (done.returncode, done.stdout, done.stderr) == (0, "", "")


def test_help_shows_how_to_add_it_to_an_app():
    for args in [("--help",), ("mcp", "--help")]:
        done = run(*args)
        assert done.returncode == 0 and "mcpServers" in done.stdout


def test_version_and_bad_options():
    assert run("--version").stdout.split() == ["rustai", rustai.__version__]
    assert run("mcp", "--max-tokens", "abc").returncode == 2
    assert run().returncode == 2
