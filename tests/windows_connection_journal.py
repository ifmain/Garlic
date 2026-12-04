"""Verify that an available local listener records an unavailable exit."""

import http.server
import json
import os
from pathlib import Path
import queue
import socket
import ssl
import subprocess
import sys
import tempfile
import threading

from windows_module_reload import certificates


AUTHORITY = {"owner_id": "ba368353-0b48-4f66-abc8-6113d64d8290", "epoch": 1}
TOKEN = "fixture-secret-that-must-not-be-logged"
DESTINATION = "site-that-must-not-be-logged.test:443"


class Fixture(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def reply(self, status, value):
        body = json.dumps(value).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        assert self.headers["Authorization"] == f"Bearer {TOKEN}"
        assert self.path == "/v1/auth/info"
        self.reply(200, {"authority": AUTHORITY, "device_leases": False, "exchange_versions": [3]})

    def do_POST(self):
        assert self.headers["Authorization"] == f"Bearer {TOKEN}"
        assert self.path == "/v1/infinity/streams"
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert body["connect_authority"] == DESTINATION
        self.reply(503, {"error": "open_unavailable"})


def verify(executable):
    with tempfile.TemporaryDirectory(prefix="garlic-journal-") as directory:
        folder = Path(directory)
        certificates(folder)
        tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        tls.load_cert_chain(folder / "cert.pem", folder / "key.pem")
        with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
            server.socket = tls.wrap_socket(server.socket, server_side=True)
            thread = threading.Thread(target=server.serve_forever)
            thread.start()
            origin = f"https://127.0.0.1:{server.server_port}"
            config = folder / "client.json"
            journal = folder / "connection-events.jsonl"
            config.write_text(json.dumps({"version": 1, "mode": "direct", "storage_urls": [origin], "control_urls": []}))
            (folder / "client.sessions.json").write_text(json.dumps({"version": 1, "entries": {origin: {
                "token": TOKEN, "expires_at": 4102444800, "authority": AUTHORITY,
                "principal": {"kind": "user", "user_id": "91916f25-4176-4e63-b629-dd2d30953e24",
                              "username": "fixture", "role": "client"},
            }}}))
            env = {key: value for key, value in os.environ.items() if not key.startswith("GARLIC_")}
            env.update(GARLIC_CLIENT_CONFIG=str(config), GARLIC_CA_CERT=str(folder / "ca.pem"),
                       GARLIC_DIAGNOSTICS_PATH=str(journal), GARLIC_DIAGNOSTICS_VERSION="fixture",
                       APPDATA=directory, LOCALAPPDATA=directory)
            try:
                with subprocess.Popen([executable, "garlic-desktop", "proxy", "auto"], cwd=folder, env=env,
                                      stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                      stderr=subprocess.PIPE, encoding="utf-8") as child:
                    try:
                        events = queue.Queue()
                        def drain():
                            for line in child.stdout:
                                if line.lstrip().startswith("{"):
                                    events.put(json.loads(line))
                            events.put(None)
                        threading.Thread(target=drain, daemon=True).start()
                        row = events.get(timeout=15)
                        assert row and row["state"] == "ready", "proxy failed to start"
                        host, port = row["proxy"].rsplit(":", 1)
                        with socket.create_connection((host, int(port)), timeout=5) as proxy:
                            proxy.sendall(f"CONNECT {DESTINATION} HTTP/1.1\r\nHost: {DESTINATION}\r\n\r\n".encode())
                            assert b"502" in proxy.recv(1024)
                        child.stdin.write("\n")
                        child.stdin.flush()
                        assert child.wait(timeout=10) == 0
                    finally:
                        if child.poll() is None:
                            child.terminate()
                            child.wait(timeout=5)
                lines = journal.read_text(encoding="utf-8")
                assert TOKEN not in lines and DESTINATION not in lines
                entries = [json.loads(line) for line in lines.splitlines()]
                assert len({row["run_id"] for row in entries}) == 1
                ready = next(index for index, row in enumerate(entries) if row["event"] == "proxy_ready")
                failed = next(index for index, row in enumerate(entries) if row["event"] == "flow_open_failed")
                assert ready < failed and entries[failed]["fields"]["code"] == "open_unavailable"
                assert entries[-1]["event"] == "proxy_stopped"
                assert all(isinstance(row["unix_ms"], int) and row["utc"].endswith("Z") for row in entries)
                print("PASS JSONL identifies a ready listener and a failed exit, with no credential or destination")
            finally:
                server.shutdown()
                thread.join()


if __name__ == "__main__":
    verify(Path(sys.argv[1]).resolve())
