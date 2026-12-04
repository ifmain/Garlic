"""Check the Rust client against a separate HTTP/2 implementation on loopback."""
import base64
import contextlib
import json
import os
from pathlib import Path
import socket
import socketserver
import ssl
import subprocess
import sys
import tempfile
import threading
import time

import h2.config
import h2.connection
import h2.events
from windows_module_reload import certificates, free_port, wait


class Endpoint(socketserver.BaseRequestHandler):
    def handle(self):
        try:
            self.handle_h2()
        except (ConnectionResetError, ssl.SSLEOFError, BrokenPipeError):
            pass

    def handle_h2(self):
        assert self.request.selected_alpn_protocol() == "h2"
        # Classic CONNECT carries only :method and :authority.
        config = h2.config.H2Configuration(client_side=False, header_encoding="ascii",
                                           validate_inbound_headers=False)
        conn = h2.connection.H2Connection(config=config)
        conn.initiate_connection()
        self.request.sendall(conn.data_to_send())
        echo = set()
        while chunk := self.request.recv(65536):
            for event in conn.receive_data(chunk):
                sid = getattr(event, "stream_id", None)
                if isinstance(event, h2.events.RequestReceived):
                    headers = dict(event.headers)
                    assert headers[":method"] == "CONNECT" and headers["user-agent"]
                    assert ":path" not in headers and ":scheme" not in headers
                    authorized = headers.get("proxy-authorization") == "Basic " + base64.b64encode(b"fixture:only").decode()
                    target = headers[":authority"]
                    if target == "disconnect.test:443":
                        return
                    if target == "silent.test:443":
                        # The peer, including its PING responder, disappears without closing the socket.
                        self.server.retire_silent_peer.wait(30)
                        return
                    if target == "_check":
                        status = "200"
                    elif not authorized or target == "reauth.test:443":
                        status = "407"
                    else:
                        status = "200" if target == "echo.test:443" else "403"
                    conn.send_headers(sid, [(":status",status)], end_stream=status!="200" or target=="_check")
                    if status=="200" and target!="_check":
                        echo.add(sid)
                elif isinstance(event, h2.events.DataReceived):
                    conn.acknowledge_received_data(event.flow_controlled_length, sid)
                    if sid in echo and event.data:
                        conn.send_data(sid, event.data)
                elif isinstance(event, h2.events.StreamEnded) and sid in echo:
                    conn.end_stream(sid)
                    echo.remove(sid)
            self.request.sendall(conn.data_to_send())


def verify(core, folder):
    certificates(folder)
    env = dict(os.environ, GARLIC_TRUSTTUNNEL_CA_CERT=str(folder/"ca.pem"))
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(folder/"cert.pem",folder/"key.pem")
    tls.set_alpn_protocols(["h2"])
    with socketserver.ThreadingTCPServer(("127.0.0.1",0),Endpoint) as endpoint:
        endpoint.daemon_threads = True
        endpoint.retire_silent_peer = threading.Event()
        endpoint.socket = tls.wrap_socket(endpoint.socket, server_side=True)
        threading.Thread(target=endpoint.serve_forever,daemon=True).start()
        url = f"https://127.0.0.1:{endpoint.server_address[1]}"
        command = [core, "trusttunnel"]
        def check(password, config=env):
            return subprocess.run(command+["check",url,"--credentials-stdin"],
                input=json.dumps({"username":"fixture","password":password}),text=True,
                capture_output=True,env=config,timeout=15)
        try:
            assert check("wrong").returncode == 0  # Health is public on the reference endpoint.
            good = check("only")
            assert good.returncode==0,good.stderr
            untrusted = env.copy()
            del untrusted["GARLIC_TRUSTTUNNEL_CA_CERT"]
            assert check("only",untrusted).returncode
            port = free_port()
            local = ("127.0.0.1",port)
            child = subprocess.Popen(command+["proxy",url,"--bind",f"127.0.0.1:{port}","--credentials-stdin"],
                                     env=env,stdin=subprocess.PIPE)
            try:
                child.stdin.write(b'{"username":"fixture","password":"only"}')
                child.stdin.close()
                def ready():
                    with socket.create_connection(local,.3): return True
                wait(ready)
                with contextlib.ExitStack() as stack:
                    for target,expected in [("denied.test:80",b"502"),("reauth.test:443",b"502"),("disconnect.test:443",b"502"),("echo.test:443",b"200"),("echo.test:443",b"200")]:
                        sock=stack.enter_context(socket.create_connection(local,3))
                        sock.settimeout(8)
                        sock.sendall(f"CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n".encode())
                        head=stack.enter_context(sock.makefile("rb",buffering=0))
                        assert expected in head.readline()
                        while head.readline() not in (b"",b"\r\n"): pass
                        if expected==b"200":
                            for _ in range(10):
                                chunk=os.urandom(16384)
                                sock.sendall(chunk)
                                buf=bytearray()
                                while len(buf)<len(chunk):
                                    part=sock.recv(len(chunk)-len(buf))
                                    assert part
                                    buf.extend(part)
                                assert bytes(buf)==chunk
                            sock.shutdown(socket.SHUT_WR)
                            assert sock.recv(1)==b""
                with socket.create_connection(local, 3) as sock:
                    sock.settimeout(12)
                    sock.sendall(b"CONNECT silent.test:443 HTTP/1.1\r\nHost: silent.test:443\r\n\r\n")
                    assert b"502" in sock.recv(128)
                until = time.monotonic() + 16
                while True:
                    with socket.create_connection(local, 3) as sock:
                        sock.settimeout(11)
                        sock.sendall(b"CONNECT echo.test:443 HTTP/1.1\r\nHost: echo.test:443\r\n\r\n")
                        if b"200" in sock.recv(128):
                            sock.sendall(b"restored")
                            assert sock.recv(8) == b"restored"
                            break
                    assert time.monotonic() < until, "client kept reusing a silent HTTP/2 session"
            finally:
                endpoint.retire_silent_peer.set()
                child.terminate()
                child.wait(timeout=10)
        finally:
            endpoint.shutdown()


if __name__=="__main__":
    with tempfile.TemporaryDirectory() as folder:
        verify(Path(sys.argv[1]).resolve(), Path(folder))
    print("PASS: h2 ALPN, CA verification, Basic auth, CONNECT success/refusal, echo, half-close, silent peer recovery")
