"""用隔离的工作区启动 Windows 桌面验收。"""
import ctypes
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import uuid

from pywinauto import Application
from pywinauto.uia_defines import NoPatternInterfaceError, get_elem_interface
import win32api
import win32con
import win32gui
import win32process

if __name__ == "__main__":
    from smoke_desktop import run_isolated

    run_isolated()

ROOT = Path(__file__).resolve().parents[1]
EXE = Path(os.environ.get("YI_CODE_TEST_EXE", ROOT / "target/release/yi-code.exe")).resolve()
TEMP = Path(tempfile.gettempdir()).resolve()
RUN = TEMP / ("yi-code-smoke-" + uuid.uuid4().hex)
RUN.mkdir()
DATA = RUN / "开发 空间"
REPO = RUN / "示例 仓库"
STATE = DATA / "library" / "workspace.json"
ENV = {name: value for name, value in os.environ.items() if not name.startswith("YI_CODE_")}
ENV.update(
    YI_CODE_DATA_DIR=str(DATA),
    GIT_CONFIG_GLOBAL=str(RUN / "gitconfig"),
    GIT_CONFIG_NOSYSTEM="1",
)
GIT = shutil.which("git.exe")


def run(exe, *args, data=None):
    return subprocess.run(
        [exe, *args], input=data, env=ENV, check=True, capture_output=True,
        encoding="utf-8", errors="replace", timeout=25,
        creationflags=subprocess.CREATE_NO_WINDOW,
    ).stdout.strip()


def wait(read, seconds=15):
    until = time.monotonic() + seconds
    while time.monotonic() < until:
        value = read()
        if value:
            return value
        time.sleep(.15)
    raise AssertionError(f"等待超时 {read}")


def library():
    return json.loads(STATE.read_text(encoding="utf-8")) if STATE.is_file() else {}


def control(name, kind="Button"):
    return window.child_window(title=name, control_type=kind)


def click(name, index=None):
    item = control(name) if index is None else window.child_window(title=name, control_type="Button", found_index=index)
    item.wait("exists enabled", timeout=12)
    def invoke():
        try:
            item.invoke()
            return True
        except NoPatternInterfaceError:
            return False  # 帧更新可能替换 UIA 节点，重新获取后再调用。
    wait(invoke)
    time.sleep(.2)
    window.child_window(title_re="^(展开|收起)右侧栏$", control_type="Button").wait("exists enabled", timeout=15)


def enter(name, value):
    field = control(name, "Edit")
    field.wait("exists enabled", timeout=12)
    field.set_edit_text(value)
    wait(lambda: field.get_value() == value)


def open_app():
    global hwnd
    DATA.mkdir(exist_ok=True)
    settings = DATA / "settings.json"
    if not settings.exists():
        settings.write_text(json.dumps(dict(
            theme="system", accent="violet", font="Microsoft YaHei UI", size=14,
            general=dict(desktop_notifications=False, notification_sound=False),
            providers=dict(codex=False, antigravity="YI_CODE_ACP_FIXTURE" in ENV,
                           opencode=False, codebuddy=False, pi=False),
            updates=dict(channel="local"),
        )), encoding="utf-8")
    process = subprocess.Popen([EXE], env=ENV, cwd=RUN)
    try:
        app = Application(backend="uia").connect(process=process.pid, timeout=10)
        window = app.window(title="yi-code · 本地开发工作台")
        window.wait("exists enabled", timeout=12)
        hwnd = window.handle
        window = app.window(handle=hwnd)
        control_ready = window.child_window(title_re="^(展开|收起)右侧栏$", control_type="Button")
        control_ready.wait("exists enabled", timeout=12)
        return process, window
    except Exception:
        if process.poll() is None:
            process.terminate()
            process.wait(timeout=8)
        raise


def close_app():
    try:
        if win32gui.IsWindow(hwnd):
            win32gui.PostMessage(hwnd, win32con.WM_CLOSE, 0, 0)
        code = proc.wait(timeout=8)
        assert code == 0, f"工作台退出码 {code}"
    finally:
        if proc.poll() is None:
            proc.terminate()
            proc.wait(timeout=8)


def clean_run():
    assert RUN.resolve().parent == TEMP

    def clear_readonly(func, name, exc_info):
        _, error, _ = exc_info
        if not isinstance(error, PermissionError):
            raise error
        Path(name).chmod(0o700)
        func(name)

    # 分离的 Worker 每 30 秒检查一次所属数据目录的交接记录。
    (DATA / "ui_state.json").unlink(missing_ok=True)
    deadline = time.monotonic() + 35
    while True:
        try:
            shutil.rmtree(RUN, onerror=clear_readonly)
            return
        except PermissionError as error:
            if error.winerror != 32 or time.monotonic() >= deadline:
                raise
            time.sleep(.25)


def add_project(path):
    click("添加项目（Ctrl+O）")
    enter("项目目录", str(path))
    click("添加项目")
    wait(lambda: any(p["dir"] == str(path) for p in library().get("projects", [])))


def grid():
    return window.child_window(auto_id="side-output")


def focus_grid():
    item = grid()
    item.wait("exists visible")
    wait(lambda: "\n" in item.window_text())
    center = item.rectangle().mid_point()
    pos = win32api.MAKELONG(*win32gui.ScreenToClient(window.handle, (center.x, center.y)))
    win32gui.SendMessage(window.handle, win32con.WM_LBUTTONDOWN, win32con.MK_LBUTTON, pos)
    win32gui.SendMessage(window.handle, win32con.WM_LBUTTONUP, 0, pos)
    time.sleep(.12)


def grid_key(key, scan=0):
    win32gui.PostMessage(hwnd, win32con.WM_KEYDOWN, key, 1 | scan << 16)
    win32gui.PostMessage(hwnd, win32con.WM_KEYUP, key, 0xC0000001 | scan << 16)


def modified_enter(modifier):
    thread, _ = win32process.GetWindowThreadProcessId(hwnd)
    current = win32api.GetCurrentThreadId()
    user32 = ctypes.WinDLL("user32", use_last_error=True)
    # GPUI 从窗口线程的输入队列读取修饰键状态。
    win32process.AttachThreadInput(current, thread, True)
    try:
        state = (ctypes.c_ubyte * 256)()
        if not user32.GetKeyboardState(state):
            raise ctypes.WinError(ctypes.get_last_error())
        original = state[modifier]
        state[modifier] |= 0x80
        if not user32.SetKeyboardState(state):
            raise ctypes.WinError(ctypes.get_last_error())
        try:
            # GPUI 在消息循环中处理按下事件。
            grid_key(win32con.VK_RETURN, 0x1C)
            time.sleep(.15)
        finally:
            state[modifier] = original
            user32.SetKeyboardState(state)
    finally:
        win32process.AttachThreadInput(current, thread, False)


def terminal_text(text):
    focus_grid()
    # Send UTF-16 commits to the target window, as Windows does after IME input.
    for unit in memoryview(text.encode("utf-16-le")).cast("H"):
        if unit == 10:
            modified_enter(win32con.VK_SHIFT)
        else:
            win32gui.SendMessage(window.handle, win32con.WM_CHAR, unit, 1)
            time.sleep(.003)
    grid_key(win32con.VK_END, 0x4f)
    grid_key(win32con.VK_RETURN, 0x1c)


def mouse_click(item, *, right=False):
    item.wait("exists enabled", timeout=12)
    time.sleep(.2)
    center = item.rectangle().mid_point()
    pos = win32api.MAKELONG(*win32gui.ScreenToClient(hwnd, (center.x, center.y)))
    win32gui.SendMessage(hwnd, win32con.WM_MOUSEMOVE, 0, pos)
    if right:
        win32gui.SendMessage(hwnd, win32con.WM_RBUTTONDOWN, win32con.MK_RBUTTON, pos)
        win32gui.SendMessage(hwnd, win32con.WM_RBUTTONUP, 0, pos)
    else:
        win32gui.SendMessage(hwnd, win32con.WM_LBUTTONDOWN, win32con.MK_LBUTTON, pos)
        win32gui.SendMessage(hwnd, win32con.WM_LBUTTONUP, 0, pos)
    time.sleep(.2)


def create_workspace(directory, name):
    mouse_click(control(f"项目 · {directory.name}"), right=True)
    mouse_click(control("新建工作区", "MenuItem"))
    enter("工作区名称", name)
    click("创建工作区")
    control(f"工作区 · {name}").wait("exists enabled")


def names():
    text = []
    for item in window.element_info.descendants():
        name = item.name
        text.append(name)
        if name.endswith(" 的变更内容") and item.control_type == "Document":
            text.append(get_elem_interface(item.element, "Value").CurrentValue)
    return text


def wait_for_patch(path, line, *, modal=False):
    patch = window.child_window(
        auto_id="diff-modal-patch" if modal else "patch",
        title=f"{path} 的变更内容",
        control_type="Document",
    )
    wait(lambda: patch.exists(timeout=.1) and line in patch.iface_value.CurrentValue)


def init_repo(path):
    path.mkdir()
    run(GIT, "-C", path, "init", "-b", "main")
    (path / "说明.txt").write_text("初始版本\n", encoding="utf-8")
    run(GIT, "-C", path, "add", "--", ".")
    run(GIT, "-C", path, "-c", "user.name=Desktop Smoke", "-c",
        "user.email=yi@example.invalid", "commit", "-m", "test: 初始化隔离仓库")


proc = window = hwnd = None


if __name__ == "__main__":
    import importlib
    import sys

    sys.modules["desktop-smoke"] = sys.modules[__name__]
    importlib.import_module("side-terminal-smoke").main()
