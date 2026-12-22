"""只在隔离 Win32 桌面上运行仓库的 Release，使用演示库，绝不读写系统剪贴板。"""
import ctypes
import json
import msvcrt
import os
from pathlib import Path
import shutil
import sqlite3
import statistics
import sys
import time

from PIL import Image, ImageChops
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
ctypes.windll.user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
SOURCE = PROJECT / "target" / "x86_64-pc-windows-msvc" / "release" / "litepaste.exe"
TAG = f"LPProbe-{os.getpid()}-{time.time_ns() % 1000000:06}"
OUT = PROJECT / "target" / "validation" / TAG
EXE = OUT / "litepaste.exe"
HOST = "LitePasteHost"
PANEL = "LitePaste"
PREFS = "LitePaste 偏好设置"
PREVIEW = "LitePaste 预览"
if OUT.resolve() != OUT:
    raise ValueError("无效的桌面验证目录")
OUT.mkdir(parents=True)
shutil.copy2(SOURCE, EXE)
(OUT / "portable.txt").touch()
desktop = win32service.CreateDesktop(TAG, 0, con.GENERIC_ALL, None)
report = {"path": OUT.name, "backend": "default", "safe_mode": True}


def launch(args, output=None):
    info = proc.STARTUPINFO()
    info.lpDesktop = TAG
    if output:
        info.dwFlags = con.STARTF_USESTDHANDLES
        file_handle = msvcrt.get_osfhandle(output.fileno())
        os.set_handle_inheritable(file_handle, True)
        info.hStdOutput = info.hStdError = file_handle
        info.hStdInput = 0
    env = {key: value for key, value in os.environ.items()
           if key not in ("ICED_BACKEND", "WGPU_BACKEND")}
    handle, thread, pid, _ = proc.CreateProcess(
        str(EXE), f'"{EXE}" {args} --instance-id {TAG}', None, None, bool(output), 0,
        env, str(OUT), info)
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


def topmost(hwnd):
    return bool(gui.GetWindowLong(hwnd, con.GWL_EXSTYLE) & con.WS_EX_TOPMOST)


def above(panel, other):
    current = gui.GetWindow(panel, con.GW_HWNDPREV)
    while current:
        if current == other:
            return True
        current = gui.GetWindow(current, con.GW_HWNDPREV)
    return False


def send_key(panel, code):
    # 只向测试进程投递按键，绝不向系统或用户桌面注入输入。
    scan = win32api.MapVirtualKey(code, 0)
    if code in (con.VK_DOWN, con.VK_APPS):
        scan |= 0x100
    send(panel, con.WM_KEYDOWN, code, (scan << 16) | 1)
    send(panel, con.WM_KEYUP, code, (scan << 16) | 0xC0000001)
    time.sleep(0.16)


def demo_settings(**options):
    # 仅在演示进程正常退出后修改本次样本库。隔离桌面无物理 Ctrl 键，使用面板自定义键。
    with sqlite3.connect(OUT / "LitePaste-demo" / "litepaste.db") as db:
        db.executemany("INSERT OR REPLACE INTO settings(key,value) VALUES(?,?)", options.items())
    db.close()


def start_demo():
    global handle, pid
    handle, pid = launch("--demo --light")
    panel = wait(PANEL)
    time.sleep(1)
    return panel


def affinity(hwnd):
    value = ctypes.c_uint()
    if not ctypes.windll.user32.GetWindowDisplayAffinity(ctypes.c_void_p(hwnd), ctypes.byref(value)):
        raise ctypes.WinError()
    return value.value


def privacy():
    # 初始数据和更新都仅限本次已退出的演示实例。
    db_path = OUT / "LitePaste-demo" / "litepaste.db"
    with sqlite3.connect(db_path) as db:
        assert db.execute("UPDATE clips SET note='生产数据库密码' WHERE top_pinned=1").rowcount == 1
        assert db.execute("UPDATE clips SET note='私人照片' WHERE kind='image'").rowcount == 1
    db.close()

    def regions(name, scale):
        # 分别比较正文、备注标签和图片。关闭遮罩时，正文与清空备注后相同，标签仍应保留。
        with Image.open(OUT / f"{name}.png") as image:
            return tuple(image.crop(tuple(round(v * scale) for v in area)) for area in (
                (24, 129, 310, 150), (73, 152, 206, 175), (36, 233, 342, 345)))

    def body(name):
        panel = start_demo()
        scale = ctypes.windll.user32.GetDpiForWindow(ctypes.c_void_p(panel)) / 96
        shot(panel, name)
        crop = regions(name, scale)
        send(panel, con.WM_CLOSE)
        end()
        return crop

    masked = body("notes")
    panel = start_demo()
    send_key(panel, con.VK_SPACE)
    preview = wait(PREVIEW)
    time.sleep(0.5)
    shot(preview, "notes-preview")
    send(preview, con.WM_CLOSE)
    time.sleep(0.25)
    send(panel, con.WM_CLOSE)
    end()
    demo_settings(mask_with_note="0")
    original = body("notes-off")
    assert all(ImageChops.difference(a, b).getbbox() for a, b in zip(masked, original))
    demo_settings(mask_with_note="1")
    restored = body("notes-restarted")
    assert all(not ImageChops.difference(a, b).getbbox() for a, b in zip(masked, restored))
    with sqlite3.connect(db_path) as db:
        assert db.execute("UPDATE clips SET note='' WHERE note!=''").rowcount == 2
    db.close()
    unnoted = body("notes-cleared")
    assert [bool(ImageChops.difference(a, b).getbbox()) for a, b in zip(original, unnoted)] == [False, True, False]
    assert not ImageChops.difference(masked[1], unnoted[1]).getbbox()
    report["notes_persisted_and_cleared"] = True
    for enabled, expected in [(True, 0x11), (False, 0)]:
        demo_settings(prevent_capture=str(int(enabled)))
        panel = start_demo()
        send_key(panel, con.VK_F7)
        send_key(panel, con.VK_SPACE)
        preview = wait(PREVIEW)
        send_key(panel, con.VK_F8)
        prefs = wait(PREFS)
        time.sleep(0.5)
        values = [affinity(window) for window in (panel, preview, prefs)]
        report["capture_on" if enabled else "capture_off"] = values
        assert values == [expected] * 3, values
        for hwnd in (prefs, preview, panel):
            send(hwnd, con.WM_CLOSE)
            time.sleep(0.15)
        end()


def geometry(panel, other, name):
    a, b = gui.GetWindowRect(panel), gui.GetWindowRect(other)
    overlap = max(0, min(a[2], b[2]) - max(a[0], b[0])) * max(0, min(a[3], b[3]) - max(a[1], b[1]))
    report[name] = {"panel": a, "companion": b, "overlap_px": overlap,
                    "topmost": topmost(other), "above": above(panel, other)}
    assert topmost(other) and above(panel, other), report[name]
    work = win32api.GetMonitorInfo(win32api.MonitorFromWindow(panel, 2))["Work"]
    margin = round(12 * report["dpi"] / 96)
    if max(a[0] - work[0], work[2] - a[2]) >= b[2] - b[0] + 2 * margin:
        assert overlap == 0, report[name]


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
        raise RuntimeError("正常退出超时")
    assert proc.GetExitCodeProcess(handle) == 0
    handle.Close()


def measure(stage):
    samples = []
    for _ in range(3):
        time.sleep(0.25)
        data = psutil.Process(pid).memory_info()
        samples.append([data.private, data.rss])
    report[stage] = {name: round(statistics.median(seq) / 1048576, 2)
                     for name, seq in zip(("private_mib", "working_set_mib"), zip(*samples))}
    print(stage, report[stage], flush=True)


def exit_tray(host):
    children = psutil.Process(pid).children(recursive=True)
    workers = [win32api.OpenProcess(con.SYNCHRONIZE | 0x1000, False, child.pid)
               for child in children if child.exe() == str(EXE) and "--ocr-worker" in child.cmdline()]
    start = time.perf_counter()
    send(host, con.WM_COMMAND, 2006)
    end()
    _, alive = psutil.wait_procs(children, timeout=1.5)
    report["exit_ms"] = round((time.perf_counter() - start) * 1000, 2)
    report["worker_count"] = len(workers)
    report["worker_exit_codes"] = [proc.GetExitCodeProcess(p) for p in workers]
    for worker in workers:
        worker.Close()
    report["clean_exit"] = not alive and report["exit_ms"] < 1500 and not any(report["worker_exit_codes"])
    assert report["clean_exit"]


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
    if "--early-exit" in sys.argv:
        report["early_exit_ms"] = []
        for delay in (0., 0.5, 2.):
            handle, pid = launch("--hidden --safe-mode")
            host = wait(HOST, "created")
            time.sleep(delay)
            assert PANEL not in windows()
            exit_tray(host)
            report["early_exit_ms"].append(report["exit_ms"])
        print(report["early_exit_ms"])
        return
    handle, pid = launch("--demo --light")
    panel = wait(PANEL)
    time.sleep(1.5)
    measure("demo")
    shot(panel, "popup")
    send(panel, con.WM_CLOSE)
    end()
    demo_settings(sc_pin_window="F7", sc_open_shortcuts="F8", sc_ext_action="F6")
    if "--privacy" in sys.argv:
        privacy()
        return
    panel = start_demo()
    send_key(panel, con.VK_F8)
    prefs = wait(PREFS)
    wait(PANEL, "hidden")
    assert not topmost(prefs)
    report["demo_concealed"] = True
    send(prefs, con.WM_CLOSE)
    end()
    shutil.copytree(OUT / "LitePaste-demo", OUT / "data")
    # 演示库图片引用为绝对路径，仅将测试副本的引用改到副本目录。
    with sqlite3.connect(OUT / "data" / "litepaste.db") as db:
        # 固定测试面板靠左，保证显示器有空间时能验证侧边停靠。
        db.executemany("INSERT OR REPLACE INTO settings(key,value) VALUES(?,?)",
                       [("window_position", "remember"), ("last_x", "60"), ("last_y", "64"),
                        ("shortcut_badges", "hold_ctrl")])
        for field in ("content", "image_path", "thumb_path"):
            db.execute(f"UPDATE clips SET {field}=replace({field},?,?) WHERE kind='image'",
                       (str(OUT / "LitePaste-demo"), str(OUT / "data")))
    db.close()
    if "--ocr-exit" in sys.argv:
        from verify_bundle import is_release_dir, verify_assets, sha256
        digest = sha256(EXE)
        dist = PROJECT / "dist"
        release = next(path for folder in (dist, *dist.glob("r[0-9]*"))
                       if is_release_dir(folder.resolve())
                       for path in folder.glob("LitePaste-v*-windows-x64/BUILD-INFO.json")
                       if json.loads(path.read_text(encoding="utf-8"))["exe_sha256"] == digest)
        meta = json.loads(release.read_text(encoding="utf-8"))
        assert meta["exe_sha256"] == sha256(EXE)
        shutil.copytree(release.parent / "ocr", OUT / "ocr")
        verify_assets(OUT, meta["ocr_bundle"])
    # 独立桌面仍共享窗口站的剪贴板，用安全模式屏蔽启动时的采集。
    handle, pid = launch("--hidden --safe-mode --dark")
    host = wait(HOST, "created")
    time.sleep(1)
    assert PANEL not in windows()
    with sqlite3.connect(OUT / "data" / "litepaste.db") as db:
        assert db.execute("SELECT 1 FROM settings WHERE key='relay_file_images_repaired_v1'").fetchone() is None
    db.close()
    report["safe_mode_skips_repair"] = True
    measure("hidden")
    panel, report["first_ms"] = wake(host)
    time.sleep(1)
    report["dpi"] = ctypes.windll.user32.GetDpiForWindow(ctypes.c_void_p(panel))
    measure("panel")
    shot(panel, "dark")
    style = gui.GetWindowLong(panel, con.GWL_EXSTYLE)
    report["noactivate"] = bool(style & 0x08000000)
    report["toolwindow"] = bool(style & con.WS_EX_TOOLWINDOW)
    report["topmost"] = bool(style & con.WS_EX_TOPMOST)
    assert all(report[k] for k in ("toolwindow", "topmost", "noactivate"))
    if "--quick" in sys.argv:
        exit_tray(host)
        return
    if "--dialog" in sys.argv:
        send_key(panel, con.VK_F7)
        send_key(panel, con.VK_DOWN)
        send_key(panel, con.VK_SPACE)
        preview = wait(PREVIEW)
        time.sleep(0.5)
        send_key(preview, con.VK_F6)
        for _ in range(100):
            dialog = next((hwnd for hwnd in windows().values()
                           if gui.GetClassName(hwnd) == "#32770" and gui.IsWindowVisible(hwnd)), None)
            if dialog:
                break
            time.sleep(0.05)
        if not dialog:
            raise RuntimeError("未找到测试进程的图片另存为对话框")
        try:
            owner = gui.GetWindow(dialog, con.GW_OWNER)
            report["save_dialog"] = {
                "above_preview": above(preview, dialog),
                "topmost_owner": topmost(owner),
                "own_thread": proc.GetWindowThreadProcessId(owner) == proc.GetWindowThreadProcessId(dialog),
                "separate_owner": owner not in (panel, preview),
            }
            assert all(report["save_dialog"].values()), report["save_dialog"]
        finally:
            send(dialog, con.WM_CLOSE)
        time.sleep(0.5)
        assert not gui.IsWindow(dialog)
        exit_tray(host)
        return
    if "--ocr-exit" in sys.argv:
        send(panel, con.WM_KEYDOWN, con.VK_DOWN, 0x01500001)
        send(panel, con.WM_KEYUP, con.VK_DOWN, 0xC1500001)
        time.sleep(0.25)
        # 演示图无识别文本，菜单第五项为“识别文字”。确认蓝色高亮位置再派发回车。
        for key, scan in [(con.VK_APPS, 0x015D)] + [(con.VK_DOWN, 0x0150)] * 4:
            send(panel, con.WM_KEYDOWN, key, scan << 16 | 1)
            send(panel, con.WM_KEYUP, key, scan << 16 | 0xC0000001)
            time.sleep(0.14)
        shot(panel, "ocr-menu")
        scale = report["dpi"] / 96
        with Image.open(OUT / "ocr-menu.png") as image:
            x, y = round(140 * scale), round(146 * scale)
            r, g, b = image.getpixel((x, y))
            if not (b - r > 22 and r < 55 and g < 70):
                raise RuntimeError("未确认识别菜单高亮，停止派发")
            # 远离选中项的普通行必须仍为石墨底，防止每次局部重绘叠加阴影。
            base = image.getpixel((x, round(245 * scale)))
            if min(base) < 24:
                raise RuntimeError(f"菜单普通行异常变暗 {base}")
        send(panel, con.WM_KEYDOWN, con.VK_RETURN, 0x001C0001)
        send(panel, con.WM_KEYUP, con.VK_RETURN, 0xC01C0001)
        for _ in range(50):
            if psutil.Process(pid).children():
                break
            time.sleep(0.1)
        time.sleep(1)
        shot(panel, "ocr")
        exit_tray(host)
        print("worker_exit_codes", report["worker_exit_codes"], "exit_ms", report["exit_ms"])
        assert report["worker_exit_codes"] == [0]
        return
    # 模拟钩子已解析的 Ctrl 状态，验证桥接、重绘以及抬起后还原。
    def badge_region(name):
        scale = report["dpi"] / 96
        with Image.open(OUT / f"{name}.png") as image:
            return image.crop(tuple(round(v * scale) for v in (270, 130, 330, 155)))

    for down, name in [(1, "ctrl-down"), (0, "ctrl-up")]:
        send(host, 0x8009, down)
        time.sleep(0.35)
        shot(panel, name)
    baseline = badge_region("dark")
    assert ImageChops.difference(baseline, badge_region("ctrl-down")).getbbox()
    assert not ImageChops.difference(baseline, badge_region("ctrl-up")).getbbox()
    report["ctrl_badges"] = True
    # 只向被测窗口投递空格键消息，不向系统发送键盘输入。
    send(panel, con.WM_KEYDOWN, con.VK_SPACE, 0x00390001)
    send(panel, con.WM_KEYUP, con.VK_SPACE, 0xC0390001)
    preview = wait(PREVIEW)
    time.sleep(0.6)
    shot(preview, "preview")
    geometry(panel, preview, "preview_docking")
    send(host, con.WM_COMMAND, 2002)
    prefs = wait(PREFS)
    wait(PANEL, "hidden")
    wait(PREVIEW, "gone")
    time.sleep(0.6)
    assert not topmost(prefs)
    report["normal_settings"] = True
    shot(prefs, "settings")
    send(prefs, con.WM_CLOSE)
    wait(PREFS, "gone")
    panel, _ = wake(host, panel)
    time.sleep(0.5)
    send_key(panel, con.VK_F7)
    send_key(panel, con.VK_F8)
    prefs = wait(PREFS)
    assert gui.IsWindowVisible(panel)
    geometry(panel, prefs, "pinned_settings")
    send(panel, con.WM_CLOSE)
    wait(PANEL, "hidden")
    time.sleep(0.25)
    assert not topmost(prefs) and gui.IsWindowVisible(prefs)
    report["settings_demoted"] = True
    send(prefs, con.WM_CLOSE)
    wait(PREFS, "gone")
    panel, _ = wake(host, panel)
    time.sleep(0.35)
    send_key(panel, con.VK_F7)
    send(panel, con.WM_CLOSE)
    wait(PANEL, "hidden")
    if "--layers" in sys.argv:
        exit_tray(host)
        return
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
    exit_tray(host)
    assert report["demo"]["private_mib"] < 25
    assert report["hidden"]["private_mib"] < 10
    assert report["panel"]["private_mib"] < 25 and report["panel"]["working_set_mib"] < 38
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
        host = windows().get(HOST)
        if host:
            send(host, con.WM_COMMAND, 2006)
        else:
            for title, hwnd in windows().items():
                if title in (PREFS, PREVIEW, PANEL) and gui.IsWindow(hwnd):
                    send(hwnd, con.WM_CLOSE)
    desktop.CloseDesktop()
    (OUT / "results.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
