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
    x, y = win32gui.ScreenToClient(handle, (grid.left - round(16 * scale), grid.mid_point().y))
    edge = win32api.MAKELONG(x, y)
    end = win32api.MAKELONG(x + round(240 * scale), y)
    win32gui.SendMessage(handle, win32con.WM_LBUTTONDOWN, win32con.MK_LBUTTON, edge)
    win32gui.SendMessage(handle, win32con.WM_MOUSEMOVE, win32con.MK_LBUTTON, end)
    win32gui.SendMessage(handle, win32con.WM_LBUTTONUP, 0, end)
    ui.wait(lambda: ui.grid().rectangle().width() < grid.width() - 40 * scale)
    close = ui.control("关闭终端标签").rectangle()
    add = ui.control("添加面板").rectangle()
    assert close.right <= add.left < add.right <= ui.window.rectangle().right


def main():
    handles = []
    try:
        folder = ui.RUN / "普通 目录"
        folder.mkdir()
        ui.init_repo(ui.REPO)
        scratch = ui.DATA / "library" / "scratch"
        ui.proc, ui.window = ui.open_app()
        ui.click("展开右侧栏")
        ui.control("打开终端面板").wait("visible")
        assert not ui.control("打开审查面板").exists(timeout=.1)
        assert not ui.grid().exists(timeout=.1)
        ui.grid_key(ord("T"), 0x14)
        scratch_pid = shell(scratch)
        ui.grid_key(win32con.VK_F6, 0x40)
        for ch in "echo (20+22) > focus.txt":
            win32gui.SendMessage(ui.window.handle, win32con.WM_CHAR, ord(ch), 1)
        ui.grid_key(win32con.VK_RETURN, 0x1c)
        ui.wait(lambda: (scratch / "focus.txt").is_file())
        assert (scratch / "focus.txt").read_text(encoding="utf-16").strip() == "42"
        ui.add_project(folder)
        ui.create_workspace(folder, "普通工作区")
        ui.click("展开右侧栏")
        ui.click("打开终端面板")
        pid = shell(folder)
        ui.click("收起右侧栏")
        ui.click("展开右侧栏")
        assert_shell(folder, pid)
        ui.click("关闭终端标签")
        ui.control("打开终端面板").wait("visible")
        assert not ui.grid().exists(timeout=.1)
        ui.click("打开终端面板")
        assert_shell(folder, pid)

        ui.add_project(ui.REPO)
        ui.create_workspace(ui.REPO, "项目目录")
        ui.click("展开右侧栏")
        ui.click("打开审查面板")
        assert not ui.grid().exists(timeout=.1)
        ui.click("添加面板")
        ui.click("打开终端面板")
        repo_pid = shell(ui.REPO)
        assert len({scratch_pid, pid, repo_pid}) == 3
        ui.terminal_text("Set-Content -Encoding utf8 '终端验证.txt' '中文内容'")
        ui.terminal_text("Set-Content -Encoding utf8 '第二个文件.txt' '另一处修改'")
        ui.wait(lambda: all((ui.REPO / path).is_file()
                            for path in ("终端验证.txt", "第二个文件.txt")))
        ui.control("审查", "TabItem").select()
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
        ui.click("核对并提交")
        ui.enter("提交说明", "test: 已修改")
        (ui.REPO / "终端验证.txt").write_text("再次暂存", encoding="utf-8")
        ui.run(ui.GIT, "-C", ui.REPO, "add", "终端验证.txt")
        ui.click("确认提交")
        ui.click("重新核对")
        assert ui.control("提交说明", "Edit").get_value() == "test: 已修改"
        ui.click("取消")
        assert ui.control("审查提交说明", "Edit").get_value() == "test: 已修改"
        ui.control("终端", "TabItem").select()
        assert_shell(ui.REPO, repo_pid)
        narrow_sidebar()
        ui.click("添加面板")
        ui.grid_key(win32con.VK_ESCAPE, 0x01)
        assert_shell(ui.REPO, repo_pid)
        before = ui.STATE.read_bytes()
        for directory in (folder, ui.REPO):
            name = directory.name
            ui.click("项目 · " + name)
            ui.control("项目工作区 · " + name, "Group").wait_not("exists")
            ui.click("项目 · " + name)
            ui.control("项目工作区 · " + name, "Group").wait("exists")
        assert ui.STATE.read_bytes() == before
        ui.control("关闭审查标签").wait("exists")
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
        ui.click("打开终端面板")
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
        ui.click("添加面板")
        ui.click("打开审查面板")
        ui.enter("审查提交说明", "独立工作树草稿")
        ui.click("工作区 · 项目目录")
        ui.click("展开右侧栏")
        ui.click("打开审查面板")
        assert ui.control("审查提交说明", "Edit").get_value() == ""
        ui.enter("审查提交说明", "项目目录草稿")
        ui.click("添加面板")
        ui.click("打开终端面板")
        assert shell(ui.REPO) != tree_pid
        ui.click("工作区 · 独立工作区")
        assert ui.control("审查提交说明", "Edit").get_value() == "独立工作树草稿"
        ui.control("终端", "TabItem").select()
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
