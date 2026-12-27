"""在独立 Windows 桌面运行当前验收脚本及其子进程。"""

import subprocess
import sys
import time
import uuid


def release_background_sessions(data, log):
    (data / "ui_state.json").unlink(missing_ok=True)
    deadline = time.monotonic() + 35
    while True:
        try:
            log.unlink(missing_ok=True)
            return
        except PermissionError as error:
            if error.winerror != 32 or time.monotonic() >= deadline:
                raise
            time.sleep(0.08)


def run_isolated():
    import win32api
    import win32con
    import win32event
    import win32process
    import win32service

    current = win32service.GetThreadDesktop(win32api.GetCurrentThreadId())
    if win32service.GetUserObjectInformation(current, win32con.UOI_NAME).startswith("yi-smoke-"):
        return
    name = "yi-smoke-" + uuid.uuid4().hex
    desktop = win32service.CreateDesktop(name, 0, win32con.GENERIC_ALL, None)
    try:
        startup = win32process.STARTUPINFO()
        startup.lpDesktop = name
        command = subprocess.list2cmdline([sys.executable, "-B", "-X", "utf8", *sys.argv])
        process, thread, _, _ = win32process.CreateProcess(
            None, command, None, None, True, 0, None, None, startup,
        )
        thread.Close()
        win32event.WaitForSingleObject(process, win32event.INFINITE)
        raise SystemExit(win32process.GetExitCodeProcess(process))
    finally:
        desktop.CloseDesktop()
