"""在隔离的工作区验证本地 PowerShell、侧栏和工作树。"""

import importlib
import json
from ctypes import windll
from pathlib import Path

import win32api
import win32con
import win32event
import win32gui

if __name__ == "__main__":
    from smoke_desktop import run_isolated

    run_isolated()

ui = importlib.import_module("desktop-smoke")


def terminal_output(text):
    return ui.wait(lambda: ui.grid().exists(timeout=.1) and text in ui.grid().window_text())


def shell(directory):
    terminal_output("PS ")
    identity = directory / "shell-pid.txt"
    identity.unlink(missing_ok=True)
    ui.terminal_text("Set-Content shell-pid.txt $PID")
    return ui.wait(lambda: identity.is_file() and int(identity.read_text().strip() or 0))


def assert_shell(directory, pid):
    assert shell(directory) == pid


def narrow_sidebar():
    handle = ui.window.handle
    scale = windll.user32.GetDpiForWindow(handle) / 96
    grid = ui.grid().rectangle()
    splitter = ui.window.child_window(title="调整右侧栏宽度").rectangle().mid_point()
    x, y = win32gui.ScreenToClient(handle, (splitter.x, splitter.y))
    edge = win32api.MAKELONG(x, y)
    end = win32api.MAKELONG(x + round(240 * scale), y)
    win32gui.SendMessage(handle, win32con.WM_MOUSEMOVE, 0, edge)
    win32gui.SendMessage(handle, win32con.WM_LBUTTONDOWN, win32con.MK_LBUTTON, edge)
    win32gui.SendMessage(handle, win32con.WM_MOUSEMOVE, win32con.MK_LBUTTON, end)
    win32gui.SendMessage(handle, win32con.WM_LBUTTONUP, 0, end)
    ui.wait(lambda: ui.grid().rectangle().width() < grid.width() - 40 * scale)
    add = ui.control("新建终端标签").rectangle()
    expand = ui.control("铺满应用宽度").rectangle()
    assert add.left < add.right <= expand.left < expand.right <= ui.window.rectangle().right


def main():
    handles = []
    try:
        folder = ui.RUN / "普通 目录"
        folder.mkdir()
        ui.init_repo(ui.REPO)
        scratch = ui.DATA / "library" / "scratch"
        ui.run(ui.GIT, "-C", ui.REPO, "config", "user.name", "Desktop Smoke")
        ui.run(ui.GIT, "-C", ui.REPO, "config", "user.email", "yi@example.invalid")
        ui.DATA.mkdir()
        (ui.DATA / "settings.json").write_text(json.dumps({
            "theme": "system", "accent": "violet", "font": "Microsoft YaHei UI", "size": 14,
            "general": {"keep_terminals_in_background": False, "desktop_notifications": False,
                        "notification_sound": False},
            "providers": {"codex": False, "antigravity": False, "opencode": False, "codebuddy": False, "pi": False},
            "updates": {"channel": "local"},
        }), encoding="utf-8")
        ui.proc, ui.window = ui.open_app()
        ui.click("展开右侧栏")
        ui.control("终端").wait("visible enabled")
        ui.control("审查").wait("visible")
        assert not ui.control("审查").is_enabled()
        assert not ui.grid().exists(timeout=.1)
        ui.grid_key(win32con.VK_F6, 0x40)
        scratch_pid = shell(scratch)
        ui.grid_key(win32con.VK_F6, 0x40)
        for ch in "Set-Content -Encoding ascii focus.txt (20+22)":
            win32gui.SendMessage(ui.window.handle, win32con.WM_CHAR, ord(ch), 1)
        ui.grid_key(win32con.VK_RETURN, 0x1c)
        ui.wait(lambda: (scratch / "focus.txt").is_file())
        assert (scratch / "focus.txt").read_text(encoding="ascii").strip() == "42"
        ui.add_project(folder)
        ui.create_workspace(folder, "普通工作区")
        ui.click("展开右侧栏")
        ui.click("终端")
        pid = shell(folder)
        ui.click("收起右侧栏")
        ui.click("展开右侧栏")
        assert_shell(folder, pid)
        ui.click("终端")
        ui.control("展开右侧栏").wait("visible")
        assert not ui.grid().exists(timeout=.1)
        ui.click("终端")
        assert_shell(folder, pid)

        ui.add_project(ui.REPO)
        ui.create_workspace(ui.REPO, "项目目录")
        ui.click("展开右侧栏")
        ui.click("审查")
        assert not ui.grid().exists(timeout=.1)
        ui.click("终端")
        repo_pid = shell(ui.REPO)
        assert len({scratch_pid, pid, repo_pid}) == 3
        ui.terminal_text("Set-Content -Encoding utf8 '终端验证.txt' '中文内容'")
        ui.terminal_text("Set-Content -Encoding utf8 '第二个文件.txt' '另一处修改'")
        ui.wait(lambda: all((ui.REPO / path).is_file()
                            for path in ("终端验证.txt", "第二个文件.txt")))
        ui.click("审查")
        ui.click("未跟踪 · 终端验证.txt")
        ui.wait_for_patch("终端验证.txt", "中文内容")
        ui.click("未跟踪 · 第二个文件.txt")
        ui.wait_for_patch("第二个文件.txt", "另一处修改")
        ui.click("放大预览")
        ui.wait_for_patch("第二个文件.txt", "另一处修改", modal=True)
        ui.click("下一个文件")
        ui.wait_for_patch("终端验证.txt", "中文内容", modal=True)
        ui.click("关闭放大预览")
        ui.wait_for_patch("终端验证.txt", "中文内容")
        ui.click("丢弃 · 第二个文件.txt")
        ui.click("确认丢弃")
        ui.control("确认丢弃").wait_not("exists")
        assert not (ui.REPO / "第二个文件.txt").exists()
        ui.click("暂存 · 终端验证.txt")
        ui.enter("审查提交说明", "test: 草稿")
        ui.enter("审查提交说明", "test: 已修改")
        path = ui.REPO / "终端验证.txt"
        head = ui.run(ui.GIT, "-C", ui.REPO, "rev-parse", "HEAD")
        staged = ui.run(ui.GIT, "-C", ui.REPO, "rev-parse", ":终端验证.txt")
        path.write_text("未暂存的修改", encoding="utf-8")
        ui.click("提交")
        ui.wait(lambda: ui.run(ui.GIT, "-C", ui.REPO, "rev-parse", "HEAD") != head)
        assert ui.run(ui.GIT, "-C", ui.REPO, "log", "-1", "--format=%s") == "test: 已修改"
        assert ui.run(ui.GIT, "-C", ui.REPO, "rev-parse", "HEAD:终端验证.txt") == staged
        assert path.read_text(encoding="utf-8") == "未暂存的修改"
        ui.wait(lambda: ui.control("审查提交说明", "Edit").get_value() == "")
        ui.click("撤销提交")
        ui.wait(lambda: ui.run(ui.GIT, "-C", ui.REPO, "rev-parse", "HEAD") == head)
        assert ui.run(ui.GIT, "-C", ui.REPO, "rev-parse", ":终端验证.txt") == staged
        assert path.read_text(encoding="utf-8") == "未暂存的修改"
        ui.wait(lambda: ui.control("审查提交说明", "Edit").get_value() == "test: 已修改")
        ui.click("终端")
        assert_shell(ui.REPO, repo_pid)
        narrow_sidebar()
        width = ui.grid().rectangle().width()
        ui.click("铺满应用宽度")
        ui.wait(lambda: ui.grid().rectangle().width() > width)
        ui.click("退出铺满")
        ui.wait(lambda: ui.grid().rectangle().width() == width)
        assert_shell(ui.REPO, repo_pid)
        before = ui.STATE.read_bytes()
        for directory in (folder, ui.REPO):
            name = directory.name
            ui.click("项目 · " + name)
            ui.control("项目工作区 · " + name, "Group").wait_not("exists")
            ui.click("项目 · " + name)
            ui.control("项目工作区 · " + name, "Group").wait("exists")
        assert ui.STATE.read_bytes() == before
        ui.control("审查").wait("visible enabled")
        assert_shell(ui.REPO, repo_pid)

        # The terminal's subprocess must exit with the workbench too.
        ui.terminal_text("$p = Start-Process powershell -WindowStyle Hidden -ArgumentList '-NoProfile','-Command','Start-Sleep 120' -PassThru; Set-Content child-pid.txt $p.Id")
        child_path = ui.REPO / "child-pid.txt"
        child_pid = ui.wait(lambda: child_path.is_file() and int(child_path.read_text().strip() or 0))
        for process in (scratch_pid, pid, repo_pid, child_pid):
            handles.append(win32api.OpenProcess(win32con.SYNCHRONIZE, False, process))
        ui.close_app()
        for handle in handles:
            assert win32event.WaitForSingleObject(handle, 5000) == win32con.WAIT_OBJECT_0

        # Saved chat entries share the worktree panel and shell during this window.
        tree = ui.RUN / "独立 工作树"
        ui.run(ui.GIT, "-C", ui.REPO, "worktree", "add", "-b", "yi/test-tree", tree)
        state = ui.library()
        repo = next(p for p in state["projects"] if p["dir"] == str(ui.REPO))
        repo["workspaces"][0]["sessions"] = [dict(name="仓库会话", slug="repo-chat", agent="AntigravityChat")]
        repo["workspaces"][0]["selected"] = 0
        repo["workspaces"].append(dict(name="独立工作区", id="test-tree", worktree=str(tree), selected=0, sessions=[
            dict(name="工作树会话甲", slug="peer-a", agent="AntigravityChat"),
            dict(name="工作树会话乙", slug="peer-b", agent="AntigravityChat"),
        ]))
        repo["selected"] = 1
        state["selected"] = state["projects"].index(repo)
        ui.STATE.write_text(json.dumps(state), encoding="utf-8")
        ui.proc, ui.window = ui.open_app()
        ui.click("展开右侧栏")
        ui.click("终端")
        tree_pid = shell(tree)
        assert tree_pid not in (scratch_pid, pid, repo_pid)
        ui.terminal_text("$shared = 'same-worktree'")
        ui.control("工作树会话乙", "TabItem").select()
        assert_shell(tree, tree_pid)
        ui.terminal_text("Set-Content shared.txt $shared")
        ui.wait(lambda: (tree / "shared.txt").is_file())
        assert (tree / "shared.txt").read_text().strip() == "same-worktree"
        ui.click("项目 · " + ui.REPO.name)
        ui.control("工作区 · 项目目录").wait_not("exists")
        assert_shell(tree, tree_pid)
        ui.click("项目 · " + ui.REPO.name)
        ui.click("审查")
        ui.enter("审查提交说明", "独立工作树草稿")
        ui.click("工作区 · 项目目录")
        ui.click("展开右侧栏")
        ui.click("审查")
        assert ui.control("审查提交说明", "Edit").get_value() == ""
        ui.enter("审查提交说明", "项目目录草稿")
        ui.click("终端")
        assert shell(ui.REPO) != tree_pid
        ui.click("工作区 · 独立工作区")
        assert ui.control("审查提交说明", "Edit").get_value() == "独立工作树草稿"
        ui.click("终端")
        assert_shell(tree, tree_pid)
        ui.terminal_text("exit")
        ui.click("重新打开")
        assert shell(tree) != tree_pid
        print("通过：项目展开收起、会话切换、键盘输入、中文路径、审查切换、终端缩放、同工作树共享、重新启动和退出时清理进程树。")
    finally:
        try:
            if ui.proc and ui.proc.poll() is None:
                ui.close_app()
        finally:
            for handle in handles:
                handle.Close()
            ui.clean_run()


if __name__ == "__main__":
    main()
