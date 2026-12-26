"""在独立 Windows 桌面验收 GPUI 客户端与本地模拟 ACP。"""

import ctypes
import hashlib
import importlib
import json
import os
import time
import traceback
from contextlib import suppress
from pathlib import Path

import win32api
import win32con
import win32event
import win32gui
import win32ui
from PIL import Image, ImageChops

if __name__ == "__main__":
    from smoke_desktop import run_isolated

    run_isolated()

ui = importlib.import_module("desktop-smoke")
ui.EXE = Path(os.environ.get("YI_CODE_TEST_EXE", ui.ROOT / "target/release/yi-code-acp-smoke.exe")).resolve()
DEST = ui.TEMP / (ui.RUN.name + "-acp-evidence")
fixture = ui.RUN / "fixture"
report = {"checks": {}, "fixture": True}


def capture(name=None):
    handle = ui.window.handle
    frame = ui.window.rectangle()
    dc = win32gui.GetWindowDC(handle)
    source = win32ui.CreateDCFromHandle(dc)
    target = source.CreateCompatibleDC()
    bitmap = win32ui.CreateBitmap()
    bitmap.CreateCompatibleBitmap(source, frame.width(), frame.height())
    target.SelectObject(bitmap)
    try:
        ui.wait(lambda: ctypes.windll.user32.PrintWindow(handle, target.GetSafeHdc(), 2), seconds=2)
        image = Image.frombytes(
            "RGB",
            (frame.width(), frame.height()),
            bitmap.GetBitmapBits(True),
            "raw",
            "BGRX",
        )
        if name:
            image.save(DEST / (name + ".png"))
        return image
    finally:
        target.DeleteDC()
        source.DeleteDC()
        win32gui.ReleaseDC(handle, dc)
        win32gui.DeleteObject(bitmap.GetHandle())


def visible(text):
    def find():
        try:
            return next((v for v in ui.names() if text in v), None)
        except KeyError as error:
            if error.args != (None,):
                raise
            # A UIA element may disappear while the accessibility tree is being read.
            return None

    try:
        return ui.wait(find)
    except AssertionError as error:
        raise AssertionError(f"等待界面显示 {text!r} 超时") from error


def tasks():
    project = next(p for p in ui.library()["projects"] if p["dir"] == str(ui.REPO))
    return [dict(task, dir=workspace.get("worktree", project["dir"]))
            for workspace in project["workspaces"] for task in workspace["sessions"]]


def seed_tasks(names):
    ui.DATA.mkdir()
    worktrees = ui.DATA / "library" / "worktrees"
    worktrees.mkdir(parents=True)
    scratch = ui.DATA / "library" / "scratch"
    scratch.mkdir()
    workspaces = []
    for i, name in enumerate(names):
        slug = name.partition("-")[0] if name.startswith(("resume-", "none-", "auth-")) else "load"
        slug += f"-test-{i}"
        tree = worktrees / slug
        ui.run(ui.GIT, "-C", ui.REPO, "worktree", "add", "-b", f"yi/{slug}", tree)
        workspaces.append(dict(name=name, id=slug, worktree=str(tree), selected=0,
                               sessions=[dict(name=name, slug=slug, agent="AntigravityChat")]))
    projects = [dict(scratch=True, dir=str(scratch), selected=0,
                     workspaces=[dict(name="对话", id="scratch", sessions=[], selected=None)]),
                dict(dir=str(ui.REPO), workspaces=workspaces, selected=0)]
    ui.STATE.write_text(json.dumps(dict(projects=projects, selected=1)), encoding="utf-8")


def turn_finished():
    active = {"思考中", "正在回复…", "正在处理工具调用…", "等待审批", "等待回答", "正在取消…"}
    ui.control("聊天消息", "Edit").wait("exists enabled")
    ui.wait(lambda: not active.intersection(ui.names()))


def select(name):
    ui.click("工作区 · " + name)
    return next(t for t in tasks() if t["name"] == name)


def events(task):
    trace = fixture / (task["slug"] + ".jsonl")
    return (
        [json.loads(s) for s in trace.read_text(encoding="utf-8").splitlines()]
        if trace.exists()
        else []
    )


def requests(task):
    return [event["request"] for event in events(task) if "request" in event]


def calls(task, method):
    return [r for r in requests(task) if r.get("method") == method]


def connected(task):
    ui.control("聊天消息", "Edit").wait("exists enabled")
    assert not calls(task, "session/prompt")
    return ui.wait(lambda: next((t.get("acp", {}).get("id") for t in tasks() if t["slug"] == task["slug"]), None))


def send(text):
    ui.enter("聊天消息", text)
    mouse_click(ui.control("发送消息"))


def enqueue(text):
    ui.enter("聊天消息", text)
    mouse_click(ui.control("加入队列"))


def check_step_plan():
    send("更新任务步骤")
    visible("正在接入拖动排序。")
    turn_finished()
    card = ui.control("任务计划", "Group")
    card.wait("exists")
    visible("任务进度 · 1 / 3")
    visible("已完成 · 构建拖动排序引擎")
    visible("进行中 · 为侧栏、标签和队列接入拖动排序")
    visible("待处理 · 验证排序结果")
    assert card.rectangle().bottom <= ui.control("聊天消息", "Edit").rectangle().top
    win32gui.SendMessage(ui.hwnd, win32con.WM_MOUSEMOVE, 0, win32api.MAKELONG(80, 90))
    ui.window.child_window(control_type="ToolTip").wait_not("visible")
    capture("step-plan")
    mouse_click(ui.control("收起任务计划"))
    ui.control("展开任务计划").wait("exists")
    visible("为侧栏、标签和队列接入拖动排序")
    mouse_click(ui.control("隐藏任务卡片"))
    card.wait_not("exists")
    send("完成任务步骤")
    visible("全部 3 项任务已完成")
    turn_finished()
    ui.control("展开任务计划").wait("exists")
    mouse_click(ui.control("隐藏任务卡片"))
    card.wait_not("exists")


def check_question_cards(task):
    def answers():
        return [entry["answered"] for entry in events(task) if "answered" in entry]

    send("回答表单")
    visible("等待回答")
    ui.control("跳过").wait("exists enabled")
    assert not ui.control("提交答案").exists(timeout=0.2)
    assert not answers()

    ui.control("稳定版", "RadioButton").wrapper_object().iface_selection_item.Select()
    assert not ui.control("提交答案").exists(timeout=0.2)
    ui.click("下一题")
    ui.enter("并行任务数", "0")
    assert not ui.control("提交答案").exists(timeout=0.2)
    ui.click("下一题")
    ui.enter("备注", "仅测试")
    ui.click("下一题")
    ui.control("否", "RadioButton").wrapper_object().iface_selection_item.Select()
    assert not ui.control("提交答案").exists(timeout=0.2)
    ui.click("下一题")
    for name in ("Windows", "Linux"):
        toggle = ui.control(name, "CheckBox")
        toggle.wrapper_object().iface_toggle.Toggle()
        ui.wait(lambda: toggle.wrapper_object().iface_toggle.CurrentToggleState)

    ui.click("提交答案")
    visible("数值不能小于 1")
    assert not answers()

    ui.enter("并行任务数", "3")
    ui.click("提交答案")
    visible("表单已提交")
    turn_finished()
    assert answers() == [{"action": "accept", "content": {
        "channel": "stable", "jobs": 3, "note": "仅测试", "report": False,
        "targets": ["Windows", "Linux"],
    }}]

    send("跳过表单")
    ui.click("跳过")
    visible("表单已跳过")
    turn_finished()
    assert answers()[-1] == {"action": "decline"}

    send("取消表单")
    ui.control("跳过").wait("exists enabled")
    assert not ui.control("提交答案").exists(timeout=0.2)
    ui.click("取消本轮")
    ui.wait(lambda: len(answers()) == 3)
    assert answers()[-1] == {"action": "cancel"}
    turn_finished()
    assert not ui.control("跳过").exists(timeout=0.2)


def queued_action(index, action):
    mouse_click(ui.control(f"待发消息操作 · 第 {index} 条"))
    mouse_click(ui.control(action, "MenuItem"))


def prompt_texts(task):
    return [r["params"]["prompt"][0]["text"] for r in calls(task, "session/prompt")]


def saved_queue(task):
    queues = json.loads((ui.DATA / "library" / "queued-messages.json").read_text(encoding="utf-8"))
    return [message["text"] for message in queues.get(task["slug"], [])]


def check_chat_scroll():
    jump = ui.control("回到底部")
    unread = ui.control("有新消息", "Text")
    log = ui.window.child_window(title="聊天记录")

    def wheel(steps):
        pt = log.rectangle().mid_point()
        for _ in range(abs(steps)):
            win32gui.SendMessage(
                ui.window.handle, win32con.WM_MOUSEWHEEL,
                win32api.MAKELONG(0, 120 if steps > 0 else -120), win32api.MAKELONG(pt.x, pt.y),
            )

    gate = fixture / "hold-scroll"
    first_reply = fixture / "hold-first-reply"
    gate.touch()
    first_reply.touch()
    try:
        send("滚动验收")
        thinking = log.child_window(title="思考中", control_type="Text")
        thinking.wait("exists visible")
        assert log.child_window(title_re=r"^用时 \d+ 秒$", control_type="Text", found_index=0).exists()
        assert "正在生成…" not in ui.names()
        first_reply.unlink()
        visible("消息序号 44")
        thinking.wait_not("exists")
        streaming = log.child_window(title="正在回复…", control_type="Text")
        streaming.wait("exists visible")
        assert not jump.exists(timeout=0.2) and not unread.exists(timeout=0.2)
        wheel(4)
        jump.wait("exists enabled")
        assert not unread.exists(timeout=0.2)
    finally:
        first_reply.unlink(missing_ok=True)
        gate.unlink()
    unread.wait("exists visible")
    jump.wait("exists enabled")
    turn_finished()
    streaming.wait_not("exists")
    log.child_window(title_re=r"^完成于 \d{2}:\d{2}:\d{2}$", control_type="Text", found_index=0).wait("exists")
    ui.click("回到底部")
    jump.wait_not("exists")
    unread.wait_not("exists")
    wheel(2)
    jump.wait("exists enabled")
    assert not unread.exists(timeout=0.2)
    wheel(-8)
    jump.wait_not("exists")
    same_window_bounds("聊天消息", "Edit")


def mouse_click(control, *, right=False):
    control.wait("exists enabled")
    # 等待布局与无障碍树同步更新，再读取最新坐标。
    time.sleep(.25)
    center = control.rectangle().mid_point()
    handle = ui.hwnd
    pos = win32api.MAKELONG(*win32gui.ScreenToClient(handle, (center.x, center.y)))
    win32gui.SendMessage(handle, win32con.WM_MOUSEMOVE, 0, pos)
    if right:
        win32gui.SendMessage(handle, win32con.WM_RBUTTONDOWN, win32con.MK_RBUTTON, pos)
        win32gui.SendMessage(handle, win32con.WM_RBUTTONUP, 0, pos)
    else:
        win32gui.SendMessage(handle, win32con.WM_LBUTTONDOWN, win32con.MK_LBUTTON, pos)
        win32gui.SendMessage(handle, win32con.WM_LBUTTONUP, 0, pos)


def scroll_chat_to(item):
    log = ui.window.child_window(title="聊天记录")
    bounds = log.rectangle()
    handle = ui.window.handle
    # 走聊天记录的留白，避免滚轮被工具详情自己的滚动区接收。
    point = win32api.MAKELONG(bounds.left + 8, bounds.mid_point().y)
    for _ in range(40):
        if item.exists(timeout=.1):
            row = item.rectangle()
            if bounds.top <= row.top < row.bottom <= bounds.bottom:
                return item
        win32gui.SendMessage(
            handle, win32con.WM_MOUSEWHEEL, win32api.MAKELONG(0, 120), point,
        )
        time.sleep(.1)
    raise AssertionError(f"聊天记录中未滚动到 {item.criteria[-1]['title']}")


def check_message_footer_hover(log, message, footer, other_footer):
    handle = ui.window.handle
    frame = ui.window.rectangle()
    message = log.child_window(title=message, control_type="Document")
    bounds = message.rectangle()

    def move(point):
        position = win32gui.ScreenToClient(handle, (point.x, point.y))
        win32gui.SendMessage(handle, win32con.WM_MOUSEMOVE, 0, win32api.MAKELONG(*position))

    def crop(image, rect):
        return image.crop((rect.left - frame.left, rect.top - frame.top,
                           rect.right - frame.left, rect.bottom - frame.top))

    def changed(rect):
        return ImageChops.difference(crop(hidden, rect), crop(capture(), rect)).getbbox() is not None

    def wait_for_footer(point, shown):
        def matches():
            move(point)
            time.sleep(.1)
            return changed(footer_bounds) == shown

        ui.wait(matches, seconds=3)

    outside = ui.control("聊天消息", "Edit").rectangle().mid_point()
    move(outside)
    time.sleep(.2)
    hidden = capture()
    footer_bounds = footer.rectangle()
    other_bounds = other_footer.rectangle()
    try:
        wait_for_footer(bounds.mid_point(), True)
        assert not changed(other_bounds)
        copy = footer.child_window(title="复制消息", control_type="Button")
        wait_for_footer(copy.rectangle().mid_point(), True)
        wait_for_footer(outside, False)
    except AssertionError:
        hidden.save(DEST / "footer-before.png")
        raise
    assert message.rectangle() == bounds and footer.rectangle() == footer_bounds


def check_caption_selection(caption):
    handle = ui.window.handle
    frame = ui.window.rectangle()
    text = ui.control("流式后段 · 合成流式回复", "Document").rectangle()
    dpi = ctypes.windll.user32.GetDpiForWindow(handle)
    x = text.left + 4 * dpi // 96
    y = text.mid_point().y
    end = (x + 100 * dpi // 96, y)
    region = (text.left - frame.left, text.top - frame.top,
              end[0] - frame.left, text.bottom - frame.top)

    def drag(start):
        down = win32api.MAKELONG(*win32gui.ScreenToClient(handle, start))
        up = win32api.MAKELONG(*win32gui.ScreenToClient(handle, end))
        win32gui.SendMessage(handle, win32con.WM_MOUSEMOVE, 0, down)
        win32gui.SendMessage(handle, win32con.WM_LBUTTONDOWN, win32con.MK_LBUTTON, down)
        win32gui.SendMessage(handle, win32con.WM_MOUSEMOVE, win32con.MK_LBUTTON, up)
        win32gui.SendMessage(handle, win32con.WM_LBUTTONUP, 0, up)

    client = win32api.MAKELONG(*win32gui.ScreenToClient(handle, caption))
    win32gui.SendMessage(handle, win32con.WM_MOUSEMOVE, 0, client)
    assert win32gui.SendMessage(
        handle, win32con.WM_NCHITTEST, 0, win32api.MAKELONG(*caption)
    ) == win32con.HTCAPTION
    before = capture().crop(region)
    drag(caption)
    assert ImageChops.difference(before, capture().crop(region)).getbbox() is None
    drag((x, y))
    assert ImageChops.difference(before, capture().crop(region)).getbbox() is not None


def session_action(session, action):
    mouse_click(ui.control(session["name"], "TabItem"), right=True)
    mouse_click(ui.control(action, "MenuItem"))


def open_archives():
    ui.click("已归档（1）")


def select_model(current, choice):
    mouse_click(ui.control("选择模型 · " + current))
    mouse_click(ui.control(choice, "MenuItem"))


def check_general_and_steering(task):
    def open_general():
        mouse_click(ui.control("设置"))
        mouse_click(ui.control("通用"))

    def change_send_key(current, after):
        mouse_click(ui.control("发送消息的按键 · " + current))
        mouse_click(ui.control(after, "MenuItem"))

    def setting(name):
        return json.loads((ui.DATA / "settings.json").read_text(encoding="utf-8"))["general"][name]

    open_general()
    change_send_key("Enter", "Ctrl+Enter")
    mouse_click(ui.control("按 Escape 停止智能体"))
    mouse_click(ui.control("紧凑模式"))
    assert setting("send_key") == "control_enter" and setting("escape_stops_agent") and setting("compact_mode")
    mouse_click(ui.control("返回工作区"))

    ui.enter("聊天消息", "紧凑模式验收")
    field = ui.control("聊天消息", "Edit")
    mouse_click(field)
    before = len(calls(task, "session/prompt"))
    ui.grid_key(win32con.VK_RETURN, 0x1C)
    ui.wait(lambda: "\n" in field.get_value())
    assert len(calls(task, "session/prompt")) == before
    field.set_edit_text("紧凑模式验收")
    ui.modified_enter(win32con.VK_CONTROL)
    ui.wait(lambda: len(calls(task, "session/prompt")) == before + 1)
    assert calls(task, "session/prompt")[-1]["params"]["prompt"][0]["text"] == "紧凑模式验收"
    assert not any("合成进度 · 执行中" in value for value in ui.names())
    (fixture / "continue-compact").touch()
    visible("流式后段 · 紧凑模式验收")
    assert not any("合成进度 · 已完成" in value for value in ui.names())

    send("插话验收")
    visible("原回复正在进行")
    before = prompt_texts(task)
    ui.enter("聊天消息", "拒绝这条插话")
    mouse_click(field)
    ui.modified_enter(win32con.VK_CONTROL)
    visible("已排队 · 1 条")
    assert prompt_texts(task) == before
    queued_action(1, "插入当前轮")
    visible("插话未确认")
    ui.control("取消本轮").wait("exists enabled")
    enqueue("插话内容")
    queued_action(1, "插入当前轮")
    visible("模拟收到插话")
    enqueue("取消后仍待发送")
    ui.control("取消本轮").wait("exists enabled")
    ui.click("添加项目（Ctrl+O）")
    ui.control("项目目录", "Edit").wait("exists visible")
    ui.grid_key(win32con.VK_ESCAPE, 0x01)
    ui.control("项目目录", "Edit").wait_not("exists")
    assert not calls(task, "session/cancel")
    ui.grid_key(win32con.VK_ESCAPE, 0x01)
    turn_finished()
    assert calls(task, "session/cancel")
    visible("队列已暂停 · 1 条")
    assert "取消后仍待发送" not in prompt_texts(task)
    ui.click("继续发送")
    visible("流式后段 · 取消后仍待发送")
    turn_finished()
    open_general()
    change_send_key("Ctrl+Enter", "Enter")
    mouse_click(ui.control("紧凑模式"))
    mouse_click(ui.control("返回工作区"))


def check_background_queue(source, target):
    send("队列等待")
    ui.wait(lambda: prompt_texts(source)[-1:] == ["队列等待"])
    before = prompt_texts(source)
    enqueue("取回的消息")
    queued_action(1, "取回编辑")
    ui.wait(lambda: ui.control("聊天消息", "Edit").get_value() == "取回的消息")
    enqueue("移出的消息")
    queued_action(1, "移出队列")
    enqueue("第一条待发")
    enqueue("第二条待发")
    enqueue("最后加入并提前")
    queued_action(3, "移到队首")
    capture("message-queue")
    assert prompt_texts(source) == before
    select(target["name"])
    ui.control("待发消息", "Group").wait_not("exists")
    target_before = prompt_texts(target)
    (fixture / "continue-queue").touch()
    ui.wait(lambda: len(prompt_texts(source)) >= len(before) + 3)
    assert prompt_texts(source) == before + ["最后加入并提前", "第一条待发", "第二条待发"]
    assert prompt_texts(target) == target_before
    select(source["name"])
    visible("流式后段 · 第二条待发")
    turn_finished()
    ui.control("待发消息", "Group").wait_not("exists")


def outcome(task, expected):
    return any(
        r.get("result", {}).get("outcome") == expected
        and str(r.get("id")).startswith("permission-")
        for r in requests(task)
    )


def same_window_bounds(name, kind="Button"):
    rect = ui.control(name, kind).rectangle()
    frame = ui.window.rectangle()
    assert (
        frame.left <= rect.left < rect.right <= frame.right
        and frame.top <= rect.top < rect.bottom <= frame.bottom
    )


def same_chat_width(message, panel, kind):
    notice = ui.control(panel, kind).rectangle()
    body = scroll_chat_to(ui.control(message, "Document")).rectangle()
    assert (notice.left, notice.right) == (body.left, body.right), (body, notice)
    if ui.control("回到底部").exists(timeout=.2):
        ui.click("回到底部")


def reply_timing(message):
    reply = ui.control(message, "Document").wrapper_object()
    siblings = reply.parent().children()
    footer = siblings[siblings.index(reply) + 1]
    assert footer.window_text() == "消息操作"
    return [item.window_text() for item in footer.descendants(control_type="Text")]


def check_approval_queue_layout():
    approval = ui.control("会话审批", "Group")
    queue = ui.control("待发消息", "Group")
    composer = ui.control("聊天消息", "Edit")

    def separated():
        card, pending, input_box = approval.rectangle(), queue.rectangle(), composer.rectangle()
        assert (card.left, card.right) == (pending.left, pending.right), (card, pending)
        assert card.bottom < pending.top < pending.bottom < input_box.top, (card, pending, input_box)
        for name in ("拒绝一次", "允许一次", "持续拒绝", "持续允许"):
            button = approval.child_window(title=name, control_type="Button").rectangle()
            assert card.top <= button.top < button.bottom < card.bottom, (name, button, card)

    separated()
    handle = ui.window.handle
    left, top, right, bottom = win32gui.GetWindowRect(handle)
    dpi = ctypes.windll.user32.GetDpiForWindow(handle)
    flags = win32con.SWP_NOACTIVATE | win32con.SWP_NOZORDER | win32con.SWP_NOMOVE
    try:
        win32gui.SetWindowPos(handle, 0, 0, 0, 900 * dpi // 96, 560 * dpi // 96, flags)
        time.sleep(.3)
        separated()
        capture("approval-and-queue-narrow")
        scope = approval.child_window(title_re=r"^文件位置.*关窗审批\.txt$", control_type="Text")
        original_top = scope.rectangle().top
        card = approval.rectangle()
        # 矮窗口中卡片上沿可能被标签栏遮住，在可见的详情区域内滚动。
        center = card.mid_point()
        client = win32gui.ScreenToClient(handle, (center.x, center.y))
        win32gui.SendMessage(handle, win32con.WM_MOUSEMOVE, 0, win32api.MAKELONG(*client))
        point = win32api.MAKELONG(center.x, center.y)

        def details_scrolled():
            win32gui.SendMessage(handle, win32con.WM_MOUSEWHEEL, win32api.MAKELONG(0, -120), point)
            button_top = approval.child_window(title="允许一次", control_type="Button").rectangle().top
            bounds = scope.rectangle()
            return bounds.top < original_top and bounds.bottom <= button_top

        ui.wait(details_scrolled)
    finally:
        win32gui.SetWindowPos(handle, 0, 0, 0, right - left, bottom - top, flags)


def main():
    DEST.mkdir(parents=True, exist_ok=True)
    checks = report["checks"]
    try:
        fixture.mkdir()
        ui.ENV["YI_CODE_ACP_FIXTURE"] = str(fixture)
        report["exe"] = str(ui.EXE)
        report["sha256"] = hashlib.sha256(ui.EXE.read_bytes()).hexdigest()
        report["isolated_root"] = str(ui.RUN)
        ui.init_repo(ui.REPO)
        seed_tasks(["审批与工作树", "resume-并行任务", "none-不可恢复", "auth-登录引导"])
        ui.proc, ui.window = ui.open_app()
        first = next(t for t in tasks() if t["name"] == "审批与工作树")
        first_id = connected(first)
        select_model("模拟快速", "模拟深度")
        ui.control("选择模型 · 模拟深度").wait("exists enabled")
        select_model("模拟深度", "模拟受限")
        visible("切换模型失败（错误码 -32602）")
        ui.control("选择模型 · 模拟深度").wait("exists enabled")
        assert [r["params"]["value"] for r in calls(first, "session/set_config_option")] == ["deep", "denied"]
        assert not calls(first, "session/prompt")
        checks["initialization"] = calls(first, "initialize")[0]["params"]
        send("合成流式回复")
        visible("流式前段")
        assert any(e.get("prompt_model") == "deep" for e in events(first))
        visible("合成进度 · 执行中")
        assert not any("流式后段" in v for v in ui.names())
        log = ui.window.child_window(title="聊天记录")
        assert sum(item.window_text() == "消息操作" for item in log.descendants(control_type="Group")) == 1
        (fixture / "continue-stream").touch()
        visible("流式后段 · 合成流式回复")
        visible("合成进度 · 已完成")
        turn_finished()
        user_footer = log.child_window(title="消息操作", control_type="Group", found_index=0)
        reply_footer = log.child_window(title="消息操作", control_type="Group", found_index=1)
        user_footer.child_window(title_re=r"^发送于 \d{2}:\d{2}:\d{2}$", control_type="Text").wait("exists")
        assert not user_footer.child_window(title_re=r"^用时 ", control_type="Text").exists(timeout=0.2)
        reply_footer.child_window(title_re=r"^完成于 \d{2}:\d{2}:\d{2}$", control_type="Text").wait("exists")
        reply_footer.child_window(title_re=r"^用时 ", control_type="Text").wait("exists")
        assert sum(item.window_text() == "消息操作" for item in log.descendants(control_type="Group")) == 2
        reply = log.child_window(title="流式后段 · 合成流式回复", control_type="Document")
        assert reply_footer.rectangle().top >= reply.rectangle().bottom
        original_timing = reply_timing("流式后段 · 合成流式回复")
        assert any(text.startswith("用时 ") for text in original_timing)
        assert any(text.startswith("完成于 ") for text in original_timing)
        checks["message_metadata"] = True
        check_message_footer_hover(log, "合成流式回复", user_footer, reply_footer)
        check_message_footer_hover(log, "流式后段 · 合成流式回复", reply_footer, user_footer)
        checks["message_footer_hover"] = True
        checks["stream"] = True
        ui.window.set_focus()
        ui.control("聊天消息", "Edit").set_focus()
        capture("chat")
        # The toolbar shares a draggable Windows caption. Its buttons must still
        # receive client mouse events for clicks and hover tooltips.
        handle = ui.window.handle
        right_toggle = ui.window.child_window(title_re="^(展开|收起)右侧栏$", control_type="Button").rectangle().mid_point()
        client = win32gui.ScreenToClient(handle, (right_toggle.x, right_toggle.y))
        tooltip = ui.window.child_window(control_type="ToolTip")

        def toolbar_hovered():
            win32gui.SendMessage(handle, win32con.WM_MOUSEMOVE, 0, win32api.MAKELONG(*client))
            return tooltip.exists(timeout=0.1) and tooltip.is_visible()

        ui.wait(toolbar_hovered)
        assert win32gui.SendMessage(
            handle, win32con.WM_NCHITTEST, 0, win32api.MAKELONG(right_toggle.x, right_toggle.y)
        ) == win32con.HTCLIENT
        capture("toolbar-hover")
        win32gui.SendMessage(handle, win32con.WM_MOUSEMOVE, 0, win32api.MAKELONG(80, client[1]))
        tooltip.wait_not("visible")
        caption = win32gui.ClientToScreen(handle, (80, client[1]))

        def caption_hit():
            win32gui.SendMessage(handle, win32con.WM_MOUSEMOVE, 0, win32api.MAKELONG(80, client[1]))
            return win32gui.SendMessage(
                handle, win32con.WM_NCHITTEST, 0, win32api.MAKELONG(*caption)
            ) == win32con.HTCAPTION

        ui.wait(caption_hit)
        checks["caption_and_toolbar_hover"] = True
        check_caption_selection(caption)
        checks["caption_drag_does_not_select_chat"] = True
        send("检查配置渲染")
        turn_finished()
        visible("## 配置摘要")
        visible("思考 2 次 · 调用 2 个工具")
        read = "读取 config.toml · 已完成"
        edit = "更新超时设置 (-1 +1) · 已完成"
        ui.control("复制代码").wait("exists enabled")
        ui.control("显示全部思考").wait("exists enabled")
        ui.click("显示全部思考")
        ui.control("收起思考").wait("exists enabled")
        ui.click("收起思考")
        ui.control(read).wait("exists enabled")
        capture("markdown")
        mouse_click(scroll_chat_to(ui.control(edit)))
        visible('"timeout": 30')
        visible("-timeout = 10\n+timeout = 30")
        capture("tools")
        checks["markdown_and_tool_tree"] = True
        check_step_plan()
        checks["step_plan"] = True
        check_general_and_steering(first)
        checks["general_and_steering"] = True
        check_question_cards(first)
        checks["question_cards"] = True
        send("允许写入")
        visible("等待审批")
        visible("请求审批 · 写入合成文件")
        visible(str(Path(first["dir"]) / "允许写入.txt"))
        assert not any("错误会话" in v for v in ui.names())
        first_file = Path(first["dir"]) / "允许写入.txt"
        assert not first_file.exists()
        same_window_bounds("拒绝一次")
        same_window_bounds("允许一次")
        same_chat_width("模拟收到插话", "会话审批", "Group")
        ui.control("拒绝一次").set_focus()
        capture("approval")
        second = select("resume-并行任务")
        second_id = connected(second)
        ui.control("选择模型 · 模拟快速").wait("exists enabled")
        assert first_id != second_id
        send("拒绝写入")
        visible("等待审批")
        ui.click("拒绝一次")
        visible("模拟拒绝完成")
        assert (
            not first_file.exists()
            and not (Path(second["dir"]) / "拒绝写入.txt").exists()
        )
        assert not outcome(first, {"outcome": "selected", "optionId": "fixture-reject"})
        assert outcome(second, {"outcome": "selected", "optionId": "fixture-reject"})
        ui.enter("聊天消息", "仅属于第二个任务的草稿")
        ui.click("待处理 · " + first["name"])
        visible("等待审批")
        assert not any("模拟拒绝完成" in value for value in ui.names())
        ui.click("允许一次")
        visible("模拟写入完成")
        assert outcome(first, {"outcome": "selected", "optionId": "fixture-allow"})
        assert first_file.read_text(encoding="utf-8").strip() == "APPROVAL-ACP-GIT"
        checks["approval_isolation"] = {
            "allowed": first_id,
            "rejected": second_id,
            "wrong_session_cancelled": any(
                r.get("id") == "foreign"
                and r["result"]["outcome"] == {"outcome": "cancelled"}
                for r in requests(first)
            ),
        }
        assert checks["approval_isolation"]["wrong_session_cancelled"]
        ui.click("审查")
        ui.click("未跟踪 · 允许写入.txt")
        ui.wait_for_patch("允许写入.txt", "+APPROVAL-ACP-GIT")
        same_window_bounds("聊天消息", "Edit")
        capture("git-diff")
        handle = ui.window.handle
        left, top, right, bottom = win32gui.GetWindowRect(handle)
        dpi = ctypes.windll.user32.GetDpiForWindow(handle)
        flags = win32con.SWP_NOACTIVATE | win32con.SWP_NOZORDER | win32con.SWP_NOMOVE
        try:
            win32gui.SetWindowPos(handle, 0, 0, 0, 900 * dpi // 96, bottom - top, flags)
            same_window_bounds("聊天消息", "Edit")
            same_window_bounds("暂存文件")
        finally:
            win32gui.SetWindowPos(handle, 0, 0, 0, right - left, bottom - top, flags)
        checks["responsive_git_panel"] = True
        ui.click("收起右侧栏")
        ui.control("展开右侧栏").wait("visible")
        assert ui.run(ui.GIT, "-C", str(ui.REPO), "status", "--porcelain") == ""
        checks["git_diff"] = str(first_file)
        select(second["name"])
        assert ui.control("聊天消息", "Edit").get_value() == "仅属于第二个任务的草稿"
        send("取消审批")
        visible("等待审批")
        enqueue("审批期间排队")
        assert "审批期间排队" not in prompt_texts(second)
        ui.click("取消本轮")
        turn_finished()
        visible("队列已暂停 · 1 条")
        queued_action(1, "移出队列")
        assert "审批期间排队" not in prompt_texts(second)
        assert (
            outcome(second, {"outcome": "cancelled"})
            and not (Path(second["dir"]) / "取消审批.txt").exists()
        )
        checks["cancel"] = calls(second, "session/cancel")[0]["params"]
        send("模拟错误")
        error_label = visible("错误码 -32603")
        same_chat_width("模拟拒绝完成", error_label, "Text")
        checks["notice_width"] = True
        assert not any("模拟敏感" in v for v in ui.names())
        send("断线审批")
        ui.control("恢复原会话").wait("exists enabled")
        assert not ui.control("允许一次").exists(timeout=0.2)
        checks["error_disconnect"] = True
        ui.click("恢复原会话")
        ui.control("聊天消息", "Edit").wait("exists enabled")
        assert calls(second, "session/resume")[0]["params"]["sessionId"] == second_id
        assert not any("历史回放" in v for v in ui.names())
        checks["resume"] = calls(second, "session/resume")[0]["params"]
        check_background_queue(second, first)
        checks["queue_order_and_session_isolation"] = True
        check_chat_scroll()
        send("取消等待回复")
        log = ui.window.child_window(title="聊天记录")
        thinking = log.child_window(title="思考中", control_type="Text")
        thinking.wait("exists visible")
        prompt = log.child_window(title="取消等待回复", control_type="Document")
        assert thinking.rectangle().top >= prompt.rectangle().bottom
        ui.click("取消本轮")
        turn_finished()
        thinking.wait_not("exists")
        ui.control("选择模型 · 模拟深度").wait("exists enabled")
        checks["scroll"] = True
        select(first["name"])
        send("关窗审批")
        visible("等待审批")
        enqueue("关窗前排队甲")
        enqueue("关窗前排队乙")
        enqueue("关窗前移除的消息")
        check_approval_queue_layout()
        checks["approval_and_queue_layout"] = True
        queued_action(3, "移出队列")
        queued_action(2, "移到队首")
        pending = ["关窗前排队乙", "关窗前排队甲"]
        ui.wait(lambda: saved_queue(first) == pending)
        n_before = len(calls(first, "session/prompt"))
        first_pid = events(first)[0]["pid"]
        helper = next(e["child"] for e in events(first) if "child" in e)
        pids = (first_pid, helper)
        handles = [
            win32api.OpenProcess(win32con.SYNCHRONIZE, False, pid)
            for pid in pids
        ]
        try:
            for pid, handle in zip(pids, handles):
                assert win32event.WaitForSingleObject(handle, 0) == win32event.WAIT_TIMEOUT, pid
            ui.close_app()
            for pid, handle in zip(pids, handles):
                assert win32event.WaitForSingleObject(handle, 0) == win32event.WAIT_TIMEOUT, pid
            assert not (Path(first["dir"]) / "关窗审批.txt").exists()
            ui.proc, ui.window = ui.open_app()
            visible("等待审批")
            ui.control("允许一次").wait("exists enabled")
            assert len(calls(first, "session/prompt")) == n_before and not calls(first, "session/load")
            assert saved_queue(first) == pending
            ui.click("取消本轮")
            turn_finished()
            visible("队列已暂停 · 2 条")
            ui.close_app()
            for pid, handle in zip(pids, handles):
                assert win32event.WaitForSingleObject(handle, 5000) == win32con.WAIT_OBJECT_0, pid
        finally:
            for handle in handles:
                handle.Close()
        assert not (Path(first["dir"]) / "关窗审批.txt").exists()
        assert not (fixture / (first["slug"] + ".detached")).exists()
        checks["window_close"] = {
            "former_peer_pid": first_pid,
            "former_child_pid": helper,
            "pending_approval_reattached": True,
            "both_exited_after_cancel_and_close": True,
        }
        history = fixture / (first["slug"] + ".history")
        earlier_turns = "".join(json.dumps(f"长会话测试 {i + 1}") + "\n" for i in range(150))
        history.write_text(earlier_turns + history.read_text(encoding="utf-8"), encoding="utf-8")
        gate = fixture / "hold-load"
        gate.touch()
        other_loads = len(calls(second, "session/resume"))
        ui.proc, ui.window = ui.open_app()
        visible("正在恢复会话")
        visible("队列已暂停 · 2 条")
        assert not ui.control("继续发送").exists(timeout=0.2)
        assert json.loads((ui.DATA / "settings.json").read_text(encoding="utf-8"))["general"]["escape_stops_agent"]
        ui.wait(lambda: any(e.get("history_replayed") for e in events(first)))
        transcript = ui.window.child_window(title="聊天记录")
        latest = ui.control("历史回放 · 关窗审批", "Document")
        assert not latest.exists(timeout=0.2)
        assert not ui.control("恢复原会话").exists(timeout=0.2)
        capture("restore")
        frame = ui.window.rectangle()
        center = ui.window.child_window(title="聊天记录").rectangle().mid_point()
        x, y = center.x - frame.left, center.y - frame.top
        frames = []
        for _ in range(18):
            frames.append(capture().crop((x - 150, y - 75, x + 150, y + 75)))
            time.sleep(.075)
        frames[0].save(DEST / "restore.gif", save_all=True, append_images=frames[1:], duration=95, loop=0)
        gate.unlink()
        latest.wait("exists", retry_interval=0.02)
        assert latest.rectangle().bottom <= transcript.rectangle().bottom
        assert latest.rectangle().top >= transcript.rectangle().top
        assert not ui.control("回到底部").exists(timeout=0.2)
        checks["long_history_bottom_on_open"] = True
        scroll_chat_to(ui.control("复制代码")).wait("exists enabled")
        visible("## 配置摘要")
        scroll_chat_to(ui.control(read)).wait("exists enabled")
        mouse_click(scroll_chat_to(ui.control(edit)))
        visible("-timeout = 10\n+timeout = 30")
        checks["transcript_replay"] = True
        scroll_chat_to(ui.control("流式后段 · 合成流式回复", "Document"))
        assert reply_timing("流式后段 · 合成流式回复") == original_timing
        checks["reply_timing_survives_restart"] = True
        ui.click("回到底部")
        ui.control("选择模型 · 模拟深度").wait("exists enabled")
        checks["model_selection"] = "分组列表、成功与拒绝、任务隔离、恢复当前模型"
        assert not any("错误会话" in v for v in ui.names())
        params = calls(first, "session/load")[0]["params"]
        assert params["sessionId"] == first_id and Path(params["cwd"]) == Path(
            first["dir"]
        )
        assert (
            len(calls(first, "session/prompt")) == n_before
            and len(calls(first, "session/new")) == 1
            and len(calls(first, "session/load")) == 1
            and len(calls(second, "session/resume")) == other_loads
        )
        checks["load_without_resend"] = {"params": params, "prompt_count": n_before}
        assert saved_queue(first) == pending
        ui.click("继续发送")
        visible("流式后段 · " + pending[-1])
        turn_finished()
        assert prompt_texts(first)[n_before:] == pending
        assert not saved_queue(first)
        checks["queue_survives_restart"] = True
        session_action(first, "归档会话")
        open_archives()
        (fixture / (first["slug"] + ".disable")).touch()
        ui.click("重新打开 · " + first["name"])
        visible("未声明恢复能力")
        assert len(calls(first, "session/new")) == 1
        checks["missing_restore_capability"] = True
        unsupported = select("none-不可恢复")
        ui.control("聊天消息", "Edit").wait("exists enabled")
        assert not ui.control("选择模型 · 运行时默认模型").is_enabled()
        assert "acp" not in next(t for t in tasks() if t["slug"] == unsupported["slug"])
        checks["nonpersistent_session"] = True
        auth = select("auth-登录引导")
        visible("Antigravity 需要登录")
        ui.control("立即登录 Antigravity").wait("exists enabled")
        assert not calls(auth, "authenticate") and not calls(auth, "session/prompt")
        checks["auth_guidance"] = True
        session_action(auth, "删除会话")
        ui.click("取消")
        assert any(t["slug"] == auth["slug"] for t in tasks())
        session_action(auth, "归档会话")
        ui.wait(lambda: any(t["slug"] == auth["slug"] and t.get("archived") for t in tasks()))
        open_archives()
        ui.click("删除 · " + auth["name"])
        ui.click("确认删除")
        assert not any(t["slug"] == auth["slug"] for t in tasks()) and Path(auth["dir"]).is_dir()
        ui.click("关闭弹窗")
        ui.control("关闭弹窗").wait_not("exists")
        checks["delete_archived"] = True
        second_repo = ui.RUN / "另一个仓库"
        ui.init_repo(second_repo)
        ui.add_project(second_repo)
        ui.create_workspace(ui.REPO, "临时工作区")
        ui.click("新建会话（Ctrl+N）")
        ui.wait(lambda: ui.library()["projects"][ui.library()["selected"]]["dir"] == str(ui.REPO))
        ui.control("聊天消息", "Edit").wait("exists")
        assert not next(p["workspaces"] for p in ui.library()["projects"] if p["dir"] == str(second_repo))
        checks["new_workspace_then_session"] = True
        report["result"] = "passed"
    except Exception as error:
        report["result"] = "failed"
        report["error"] = repr(error)
        report["traceback"] = traceback.format_exc()
        if ui.proc:
            report["app_exit_code"] = ui.proc.poll()
            if report["app_exit_code"] is None:
                with suppress(Exception):
                    report["last_ui"] = ui.names()
        raise
    finally:
        try:
            if ui.proc and ui.proc.poll() is None:
                try:
                    ui.close_app()
                except Exception as error:
                    report["result"] = "failed"
                    report["close_error"] = repr(error)
                    if "error" not in report:
                        raise
        finally:
            try:
                ui.clean_run()
            finally:
                report["cleaned"] = not ui.RUN.exists()
                if not report["cleaned"]:
                    report["result"] = "failed"
                (DEST / "acp-smoke.json").write_text(
                    json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8"
                )


if __name__ == "__main__":
    print(f"验收报告与截图目录 {DEST}", flush=True)
    main()
    print("ACP 本地模拟桌面验收通过")
