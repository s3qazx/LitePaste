"""在非交互桌面检查安装向导首屏并取消，不进行安装、升级或卸载。"""
import ctypes
import hashlib
import os
from pathlib import Path
import subprocess
import sys
import time
import uuid

from PIL import Image
import psutil
import pywintypes
import win32con as con
import win32event
import win32gui as gui
import win32process as proc
import win32service
import win32ui

from verify_bundle import is_release_dir


def launch(setup):
    project = Path(__file__).resolve().parents[1]
    if not is_release_dir(setup.parent) or not setup.name.endswith("-setup.exe"):
        raise ValueError("请选择 dist 中的本地安装包")
    sums = setup.with_name(setup.name.removesuffix("-setup.exe") + ".sha256")
    digest = hashlib.sha256(setup.read_bytes()).hexdigest()
    if f"{digest}  {setup.name}" not in sums.read_text(encoding="ascii").splitlines():
        raise ValueError("安装包哈希校验失败")
    tag = f"LPSetup-{uuid.uuid4().hex[:12]}"
    out = project / "target/validation" / tag
    if out.resolve() != out:
        raise ValueError("无效的验证目录")
    out.mkdir(parents=True)
    print(out, flush=True)
    desktop = win32service.CreateDesktop(tag, 0, con.GENERIC_ALL, None)
    info = proc.STARTUPINFO()
    info.lpDesktop = tag
    command = subprocess.list2cmdline([
        str(setup), "/LANG=chinesesimplified", "/SP-", "/NORESTART", "/NOICONS",
        f"/DIR={out / 'unused'}", f"/LOG={out / 'setup.log'}",
    ])
    process, thread, pid, _ = proc.CreateProcess(
        str(setup), command, None, None, False, 0,
        dict(os.environ, TEMP=str(out), TMP=str(out)), str(out), info)
    thread.Close()
    try:
        deadline = time.monotonic() + 25
        captured = False
        error = None
        while win32event.WaitForSingleObject(process, 100) != 0:
            if time.monotonic() > deadline:
                raise TimeoutError("安装向导未按时取消")
            try:
                handles = desktop.EnumDesktopWindows()
            except pywintypes.error as enum_error:
                if enum_error.winerror == 0:
                    continue
                raise
            owners = {pid, *(p.pid for p in psutil.Process(pid).children(recursive=True))}
            for hwnd in handles:
                if not gui.IsWindowVisible(hwnd) or proc.GetWindowThreadProcessId(hwnd)[1] not in owners:
                    continue
                kind = gui.GetClassName(hwnd)
                if kind == "TWizardForm" and not captured and "LitePaste" in gui.GetWindowText(hwnd):
                    time.sleep(0.5)
                    try:
                        snapshot(int(hwnd), out / "installer.png")
                    except Exception as exc:
                        error = exc
                    finally:
                        captured = True
                        gui.PostMessage(hwnd, con.WM_CLOSE, 0, 0)
                elif kind in ("#32770", "TNewMessageForm") and captured:
                    # 仅接受刚刚请求的取消安装确认，绝不向向导发送前进按钮事件。
                    labels = [gui.GetWindowText(hwnd)]
                    gui.EnumChildWindows(hwnd, lambda h, _: labels.append(gui.GetWindowText(h)), None)
                    if any("退出安装" in s or "exit setup" in s.lower()
                           or "cancel the installation" in s.lower() for s in labels):
                        gui.PostMessage(hwnd, con.WM_COMMAND, con.IDYES, 0)
        code = proc.GetExitCodeProcess(process)
        if error:
            raise error
        if not captured or code != 2 or (out / "unused").exists():
            raise RuntimeError(f"首屏或取消状态异常，退出码 {code}")
        print("Wizard shown and cancelled before installation. Exit 2.")
    finally:
        process.Close()
        desktop.CloseDesktop()


def snapshot(hwnd, path):
    x, y, right, bottom = gui.GetWindowRect(hwnd)
    size = right - x, bottom - y
    source = gui.GetWindowDC(hwnd)
    dc = win32ui.CreateDCFromHandle(source)
    memory = dc.CreateCompatibleDC()
    bitmap = win32ui.CreateBitmap()
    bitmap.CreateCompatibleBitmap(dc, *size)
    memory.SelectObject(bitmap)
    try:
        if not ctypes.windll.user32.PrintWindow(
                ctypes.c_void_p(hwnd), ctypes.c_void_p(int(memory.GetSafeHdc())), 2):
            raise RuntimeError("无法截取向导首屏")
        Image.frombytes("RGB", size, bitmap.GetBitmapBits(True), "raw", "BGRX").save(path)
    finally:
        memory.DeleteDC()
        dc.DeleteDC()
        gui.ReleaseDC(hwnd, source)
        gui.DeleteObject(bitmap.GetHandle())


if __name__ == "__main__":
    ctypes.windll.user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
    launch(Path(sys.argv[1]).resolve(strict=True))
