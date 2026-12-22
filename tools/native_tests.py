"""用独立的窗口站与桌面运行需要 Windows Shell、钩子、剪贴板的三个单元测试。"""
import os
from pathlib import Path
import subprocess
import sys
import uuid

import win32api
import win32con as con
import win32event
import win32process
import win32service as service
import pywintypes


def run(binary):
    project = Path(__file__).resolve().parents[1]
    if not binary.is_relative_to(project / "target") or not binary.name.startswith("litepaste_core-"):
        raise ValueError("请传入本工程 cargo test 生成的 litepaste_core 测试程序")
    name = "LPTest-" + uuid.uuid4().hex
    log = project / "target" / "validation" / (name + ".log")
    log.parent.mkdir(parents=True, exist_ok=True)
    original = service.GetProcessWindowStation()
    rights = (con.WINSTA_CREATEDESKTOP | con.WINSTA_ACCESSCLIPBOARD |
              con.WINSTA_ENUMDESKTOPS | con.WINSTA_READATTRIBUTES |
              con.WINSTA_ACCESSGLOBALATOMS)
    try:
        private = None if "--desktop-only" in sys.argv else service.CreateWindowStation(name, 0, rights, None)
    except pywintypes.error as error:
        if error.winerror != 5:
            raise
        private = None
        print("无权创建独立窗口站，跳过剪贴板写入，仅测隔离桌面的 Shell 和钩子。")
    try:
        if private:
            private.SetProcessWindowStation()
            try:
                desktop = service.CreateDesktop("Local", 0, con.GENERIC_ALL, None)
            finally:
                original.SetProcessWindowStation()
        else:
            desktop = service.CreateDesktop(name, 0, con.GENERIC_ALL, None)
        try:
            info = win32process.STARTUPINFO()
            info.lpDesktop = name + r"\Local" if private else name
            environment = dict(os.environ, LITEPASTE_TEST_STATION=name)
            args = [str(binary), "--ignored", "--test-threads=1", "--logfile", str(log)]
            if not private:
                args.extend(["--skip", "write_formats_captures_post_close_sequence"])
            process, thread, _, _ = win32process.CreateProcess(
                str(binary), subprocess.list2cmdline(args), None, None, False,
                con.CREATE_NO_WINDOW, environment, str(project), info
            )
            thread.Close()
            try:
                if win32event.WaitForSingleObject(process, 30000) != 0:
                    win32api.TerminateProcess(process, 1)
                    raise RuntimeError("测试超过 30 秒")
                result = log.read_text(encoding="utf-8")
                print(result)
                if win32process.GetExitCodeProcess(process) != 0 or result.count("ok ") != (3 if private else 2):
                    raise RuntimeError("桌面测试未全部通过")
            finally:
                process.Close()
        finally:
            desktop.CloseDesktop()
    finally:
        if private:
            private.CloseWindowStation()


if __name__ == "__main__":
    run(Path(sys.argv[1]).resolve(strict=True))
