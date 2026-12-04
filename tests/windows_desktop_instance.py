"""Verify tray activation and connection-mode persistence in a portable Windows build."""

import ctypes
from ctypes import wintypes
import http.client
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time


user32 = ctypes.WinDLL("user32", use_last_error=True)
enumerator = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
user32.EnumWindows.argtypes = (enumerator, wintypes.LPARAM)
user32.GetWindowThreadProcessId.argtypes = (wintypes.HWND, ctypes.POINTER(wintypes.DWORD))
user32.GetWindowTextW.argtypes = (wintypes.HWND, wintypes.LPWSTR, ctypes.c_int)
user32.IsWindowVisible.argtypes = (wintypes.HWND,)
user32.PostMessageW.argtypes = (wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM)


def main_window(pid):
    found = []

    @enumerator
    def collect(hwnd, _):
        owner = wintypes.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(owner))
        title = ctypes.create_unicode_buffer(256)
        if owner.value == pid and user32.GetWindowTextW(hwnd, title, len(title)) and title.value == "Garlic Beta":
            found.append(hwnd)
            return False
        return True

    user32.EnumWindows(collect, 0)
    return found[0] if found else None


def wait_for(check, description, timeout=16):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if value := check():
            return value
        time.sleep(0.05)
    raise AssertionError(description)


def start(executable, env, *args):
    return subprocess.Popen([executable, *args], env=env, cwd=executable.parent,
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            stderr=subprocess.DEVNULL, text=True, encoding="utf-8")


def check_manager(manager, env, expected, replace=None):
    with start(manager, env) as child:
        try:
            address, token = child.stdout.readline().strip().split()
            connection = http.client.HTTPConnection(address, timeout=4)
            query = ("GET", "/api/state", None)
            if replace is not None:
                query = ("POST", "/api/command", json.dumps({"action": "scope", "value": replace}))
            connection.request(*query, headers={"X-Garlic-Session": token})
            reply = connection.getresponse()
            data = json.load(reply)
            connection.close()
            assert reply.status == 200 and data["scope"] == expected
        finally:
            child.stdin.close()
            child.wait(timeout=5)


def verify(folder):
    gui, manager = (folder / file for file in ("Garlic.exe", "GarlicManager.exe"))
    with tempfile.TemporaryDirectory(prefix="garlic-instance-") as directory:
        root = Path(directory)
        local, roaming = root / "local", root / "roaming"
        local.mkdir()
        roaming.mkdir()
        env = {key: value for key, value in os.environ.items() if not key.startswith("GARLIC_")}
        env.update(LOCALAPPDATA=str(local), APPDATA=str(roaming), USERPROFILE=str(root),
                   GARLIC_CLIENT_CONFIG=str(roaming / "client.json"))
        check_manager(manager, env, "vpn")
        check_manager(manager, env, "proxy", replace="proxy")
        check_manager(manager, env, "proxy")
        print("PASS connection mode persisted through a manager restart", flush=True)

        with start(gui, env) as first:
            try:
                hwnd = wait_for(lambda: main_window(first.pid), "the first window did not appear")
                wait_for(lambda: user32.IsWindowVisible(hwnd), "the first window was hidden")
                assert user32.PostMessageW(hwnd, 0x0010, 0, 0)  # WM_CLOSE, which sends the app to the tray.
                wait_for(lambda: not user32.IsWindowVisible(hwnd), "close did not send the app to the tray")
                with start(gui, env) as second:
                    assert second.wait(timeout=12) == 0
                wait_for(lambda: user32.IsWindowVisible(hwnd), "launch did not restore the tray window")
                assert first.poll() is None and main_window(first.pid) == hwnd
                print("PASS second launch restored the original tray window and exited", flush=True)

                with start(gui, env, "--wait-for-instance") as successor:
                    try:
                        time.sleep(0.4)
                        assert successor.poll() is None and main_window(successor.pid) is None
                        first.terminate()
                        first.wait(timeout=5)
                        wait_for(lambda: main_window(successor.pid), "handoff did not start the replacement window")
                        print("PASS intentional restart waited for the original process", flush=True)
                    finally:
                        if successor.poll() is None:
                            successor.terminate()
                            successor.wait(timeout=5)
            finally:
                if first.poll() is None:
                    first.terminate()
                    first.wait(timeout=5)
        check_manager(manager, env, "proxy")


if __name__ == "__main__":
    verify(Path(sys.argv[1]).resolve())
