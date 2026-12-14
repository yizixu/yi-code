"""用隔离的工作区启动 Windows 桌面验收。"""
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import uuid

from pywinauto import Application
from pywinauto.uia_defines import NoPatternInterfaceError
import win32api
import win32con
import win32gui


ROOT = Path(__file__).resolve().parents[1]
EXE = Path(os.environ.get("YI_CODE_TEST_EXE", ROOT / "yi-code.exe")).resolve()
LOCAL = ROOT / ".local"
TEMP = Path(tempfile.gettempdir()).resolve()
RUN = TEMP / ("yi-code-smoke-" + uuid.uuid4().hex)
RUN.mkdir()
DATA = RUN / "开发 空间"
REPO = RUN / "示例 仓库"
STATE = DATA / "library" / "workspace.json"
ENV = dict(os.environ)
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
    control("刷新（F5）").wait("exists enabled", timeout=15)


def enter(name, value):
    field = control(name, "Edit")
    field.wait("exists enabled", timeout=12)
    field.set_edit_text(value)
    wait(lambda: field.get_value() == value)


def open_app():
    process = subprocess.Popen([EXE], env=ENV, cwd=ROOT)
    try:
        app = Application(backend="uia").connect(process=process.pid, timeout=10)
        window = app.window(title="yi-code · 本地开发工作台")
        window.wait("exists enabled", timeout=12)
        window = app.window(handle=window.handle)
        control_ready = window.child_window(title="刷新（F5）", control_type="Button")
        control_ready.wait("exists enabled", timeout=12)
        return process, window
    except Exception:
        if process.poll() is None:
            process.terminate()
            process.wait(timeout=8)
        raise


def close_app():
    win32gui.PostMessage(window.handle, win32con.WM_CLOSE, 0, 0)
    try:
        assert proc.wait(timeout=8) == 0
    except subprocess.TimeoutExpired:
        proc.terminate()
        proc.wait(timeout=8)
        raise


def clean_run():
    assert RUN.resolve().parent == TEMP

    def clear_readonly(func, name, exc_info):
        _, error, _ = exc_info
        if not isinstance(error, PermissionError):
            raise error
        Path(name).chmod(0o700)
        func(name)

    for attempt in range(6):
        try:
            shutil.rmtree(RUN, onerror=clear_readonly)
            return
        except PermissionError:
            if attempt == 5:
                raise
            time.sleep(1)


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
    win32gui.PostMessage(window.handle, win32con.WM_KEYDOWN, key, 1 | scan << 16)
    win32gui.PostMessage(window.handle, win32con.WM_KEYUP, key, 0xC0000001 | scan << 16)


def terminal_text(text):
    focus_grid()
    # Send UTF-16 commits to the target window, as Windows does after IME input.
    for unit in memoryview(text.encode("utf-16-le")).cast("H"):
        if unit == 10:
            window.type_keys("+{ENTER}", set_foreground=False)
        else:
            win32gui.SendMessage(window.handle, win32con.WM_CHAR, unit, 1)
            time.sleep(.003)
    grid_key(win32con.VK_END, 0x4f)
    grid_key(win32con.VK_RETURN, 0x1c)


def create_workspace(directory, name):
    click(f"在 {directory.name} 新建工作区")
    enter("工作区名称", name)
    click("创建工作区")
    control(f"工作区 · {name}").wait("exists enabled")


def names():
    text = []
    for item in window.descendants():
        name = item.window_text()
        text.append(name)
        if name.endswith(" 的变更内容") and item.element_info.control_type == "Document":
            text.append(item.iface_value.CurrentValue)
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


proc = window = None


if __name__ == "__main__":
    import importlib
    import sys

    sys.modules["desktop-smoke"] = sys.modules[__name__]
    importlib.import_module("side-terminal-smoke").main()
