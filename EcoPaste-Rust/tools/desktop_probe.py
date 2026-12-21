"""只在隔离 Win32 桌面上运行仓库的 Release，使用演示库，绝不读写系统剪贴板。"""
import ctypes
import json
import msvcrt
import os
from pathlib import Path
import shutil
import sqlite3
import statistics
import time

from PIL import Image
import psutil
import pywintypes
import win32api
import win32con as con
import win32event
import win32gui as gui
import win32process as proc
import win32service
import win32ui

PROJECT = Path(__file__).resolve().parents[1]
TAG = f"LPProbe-{os.getpid()}"
OUT = PROJECT / "target" / "validation" / TAG
EXE = OUT / "litepaste.exe"
HOST = "LitePasteHost"
PANEL = "LitePaste"
OUT.mkdir(parents=True)
shutil.copy2(PROJECT / "target" / "production" / "release" / EXE.name, EXE)
(OUT / "portable.txt").touch()
desktop = win32service.CreateDesktop(TAG, 0, con.GENERIC_ALL, None)
report = {"path": OUT.name, "backend": os.getenv("ICED_BACKEND", "auto"),
          "wgpu": os.getenv("WGPU_BACKEND", "auto")}


def launch(args, output=None):
    info = proc.STARTUPINFO()
    info.lpDesktop = TAG
    if output:
        info.dwFlags = con.STARTF_USESTDHANDLES
        file_handle = msvcrt.get_osfhandle(output.fileno())
        os.set_handle_inheritable(file_handle, True)
        info.hStdOutput = info.hStdError = file_handle
        info.hStdInput = 0
    handle, thread, pid, _ = proc.CreateProcess(
        str(EXE), f'"{EXE}" {args}', None, None, bool(output), 0, None, str(OUT), info
    )
    thread.Close()
    return handle, pid


def windows():
    found = {}

    # 新建的隔离桌面在第一个 HWND 创建前会返回 FALSE 且 GetLastError() == 0。
    try:
        handles = desktop.EnumDesktopWindows()
    except pywintypes.error as error:
        if error.winerror == 0:
            return found
        raise
    for hwnd in handles:
        if gui.IsWindow(hwnd) and proc.GetWindowThreadProcessId(hwnd)[1] == pid:
            title = gui.GetWindowText(hwnd)
            if title:
                found[title] = int(hwnd)
    return found


def wait(title, state="shown", timeout=15):
    start = time.perf_counter()
    while time.perf_counter() - start < timeout:
        if win32event.WaitForSingleObject(handle, 0) == 0:
            raise RuntimeError(f"提前退出 {proc.GetExitCodeProcess(handle)}")
        hwnd = windows().get(title)
        if state == "gone" and not hwnd:
            return
        if hwnd and (state == "created" or (state in ("shown", "hidden")
                    and bool(gui.IsWindowVisible(hwnd)) == (state == "shown"))):
            return hwnd
        time.sleep(0.01 if timeout > 20 else 0.002)
    raise RuntimeError(f"{title} {state} 超时，当前窗口 {list(windows())}")


def send(hwnd, msg, value=0, extra=0):
    if proc.GetWindowThreadProcessId(hwnd)[1] != pid:
        raise RuntimeError("拒绝向非测试进程投递消息")
    gui.PostMessage(hwnd, msg, value, extra)


def shot(hwnd, name):
    if proc.GetWindowThreadProcessId(hwnd)[1] != pid:
        raise RuntimeError("只允许测试窗口截图")
    _, _, width, height = gui.GetClientRect(hwnd)
    src = gui.GetWindowDC(hwnd)
    dc = win32ui.CreateDCFromHandle(src)
    memory = dc.CreateCompatibleDC()
    bmp = win32ui.CreateBitmap()
    bmp.CreateCompatibleBitmap(dc, width, height)
    memory.SelectObject(bmp)
    try:
        ok = ctypes.windll.user32.PrintWindow(
            ctypes.c_void_p(hwnd), ctypes.c_void_p(int(memory.GetSafeHdc())), 3
        )
        image = Image.frombytes("RGB", (width, height), bmp.GetBitmapBits(True), "raw", "BGRX")
        image.save(OUT / f"{name}.png")
        report[name] = [width, height, ok, image.getextrema()]
    finally:
        memory.DeleteDC()
        dc.DeleteDC()
        gui.ReleaseDC(hwnd, src)
        gui.DeleteObject(bmp.GetHandle())


def end(timeout=5000):
    if win32event.WaitForSingleObject(handle, timeout) != 0:
        win32api.TerminateProcess(handle, 1)
        raise RuntimeError("正常退出超时")
    assert proc.GetExitCodeProcess(handle) == 0
    handle.Close()


def wake(host, existing=None):
    start = time.perf_counter()
    send(host, 0x8004)
    if existing:
        while not gui.IsWindowVisible(existing):
            if time.perf_counter() - start > 3:
                raise RuntimeError("热呼出超时")
            time.sleep(0)
        hwnd = existing
    else:
        hwnd = wait(PANEL)
    return hwnd, round((time.perf_counter() - start) * 1000, 3)


def run():
    global handle, pid
    print(OUT, flush=True)
    handle, pid = launch("--demo --light")
    panel = wait(PANEL)
    time.sleep(1.5)
    shot(panel, "popup")
    send(panel, con.WM_CLOSE)
    end()
    shutil.copytree(OUT / "EcoPaste-Rust-demo", OUT / "data")
    # 演示库图片引用为绝对路径，仅将测试副本的引用改到副本目录。
    with sqlite3.connect(OUT / "data" / "litepaste.db") as db:
        for field in ("content", "image_path", "thumb_path"):
            db.execute(f"UPDATE clips SET {field}=replace({field},?,?) WHERE kind='image'",
                       (str(OUT / "EcoPaste-Rust-demo"), str(OUT / "data")))
    db.close()
    handle, pid = launch(f"--safe-mode --instance-id {TAG} --dark")
    host = wait(HOST, "created")
    panel = wait(PANEL)
    time.sleep(1)
    shot(panel, "dark")
    style = gui.GetWindowLong(panel, con.GWL_EXSTYLE)
    report["noactivate"] = bool(style & 0x08000000)
    report["toolwindow"] = bool(style & con.WS_EX_TOOLWINDOW)
    report["topmost"] = bool(style & con.WS_EX_TOPMOST)
    # 只向被测窗口投递空格键消息，不向系统发送键盘输入。
    send(panel, con.WM_KEYDOWN, con.VK_SPACE, 0x00390001)
    send(panel, con.WM_KEYUP, con.VK_SPACE, 0xC0390001)
    preview = wait("LitePaste 预览")
    time.sleep(0.6)
    shot(preview, "preview")
    send(preview, con.WM_CLOSE)
    wait("LitePaste 预览", "gone")
    send(host, con.WM_COMMAND, 2002)
    prefs = wait("LitePaste 偏好设置")
    time.sleep(0.6)
    shot(prefs, "settings")
    send(prefs, con.WM_CLOSE)
    wait("LitePaste 偏好设置", "gone")
    send(panel, con.WM_CLOSE)
    wait(PANEL, "hidden")
    samples = []
    for _ in range(20):
        time.sleep(0.08)
        panel, ms = wake(host, panel)
        samples.append(ms)
        time.sleep(0.08)
        send(panel, con.WM_CLOSE)
        wait(PANEL, "hidden")
    report["hot_ms"] = samples
    report["hot_median_ms"] = statistics.median(samples)
    print(json.dumps(report), flush=True)
    p = psutil.Process(pid)
    report["retained_mib"] = round(p.memory_info().rss / 1048576, 2)
    start = time.perf_counter()
    wait(PANEL, "gone", 78)
    report["idle_seconds"] = round(time.perf_counter() - start, 3)
    assert report["idle_seconds"] >= 59 and not gui.IsWindow(panel)
    idle = []
    for _ in range(3):
        time.sleep(1)
        idle.append(round(p.memory_info().rss / 1048576, 2))
    report["idle_mib"] = idle
    panel, report["cold_ms"] = wake(host)
    time.sleep(0.5)
    shot(panel, "rebuilt")
    send(host, 0x02B1, 7)
    wait(PANEL, "gone")
    report["session_lock_cleared"] = True
    send(host, con.WM_COMMAND, 2006)
    end()
    report["clean_exit"] = True
    assert all(report[k] for k in ("toolwindow", "topmost", "noactivate"))
    benchmark = OUT / "scroll.json"
    with benchmark.open("wb") as output:
        handle, pid = launch("--demo --bench-scroll", output)
        panel = wait(PANEL)
        time.sleep(2)
        shot(panel, "scroll")
        end(20000)
    report["scroll_test"] = json.loads(benchmark.read_text(encoding="utf-8"))
    assert report["scroll_test"]["rows"] == 10000
    print(json.dumps(report), flush=True)


try:
    run()
finally:
    if "handle" in globals() and int(handle) and win32event.WaitForSingleObject(handle, 0) != 0:
        win32api.TerminateProcess(handle, 1)
    desktop.CloseDesktop()
    (OUT / "results.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
